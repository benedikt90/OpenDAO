//! Creature stats: property values from the base, the class and race, equipment and effects.
//!
//! A property's total combines its base, its attribute bonus and its modifiers, then clamps
//! to the property's range. The base is the value a blueprint or a script set, or a
//! value derived from the creature's class, race and equipment when none was set.

use std::cell::Cell;
use std::collections::BTreeMap;

use crate::det::HashMap;

thread_local! {
    /// Why the next health write happens (`DAO_HP_TRACE`): set by the caller just before `set_current`, and read
    /// (then reset to "other") by it.
    static HP_CAUSE: Cell<&'static str> = const { Cell::new("other") };
}

/// Set the cause of the next health write, for the `DAO_HP_TRACE` line it prints (for example "damage", "regeneration").
pub fn set_hp_cause(cause: &'static str) {
    HP_CAUSE.with(|c| c.set(cause));
}

/// Whether `DAO_HP_TRACE` names this object: a numeric id or a comma-separated list (`ObjectId(n)` prints n here).
fn hp_trace_matches(id: ObjectId) -> bool {
    std::env::var("DAO_HP_TRACE").ok().is_some_and(|v| {
        v.split(',')
            .any(|n| n.trim().parse::<u32>().ok() == Some(id.0))
    })
}
use aurora::gff3::Gff3;
use aurora::resman::ResMan;
use nwscript::ObjectId;

use super::combat::Action;
use super::effects::EffectSet;
use super::items::Inventory;
use super::tables::{
    ClassDef, PropertyDef, PropertyKind, ATTACK, ATTRIBUTES, CONSTITUTION, CUNNING, CURRENT_CLASS,
    DEFAULT_ATTRIBUTE, DEFENSE, DEXTERITY, HEALTH, LEVEL, MAGIC, MANA_STAMINA, STRENGTH, WILLPOWER,
};
use super::Rules;

/// The native writer temporarily switches to the unarmed mode while recording properties.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PassiveMode {
    Equipped,
    Saving,
}

/// The current value (internal callers only; scripts use [`PROPERTY_CURRENT`]).
pub const PROPERTY_VALUE: i32 = 0;
/// The clamped total including the linked attribute bonus and modifiers. For a pool this is its maximum.
/// The native script reader (0x66cf60) calls the property's vtable slot +0x0c for this selector.
pub const PROPERTY_TOTAL: i32 = 1;
/// The base value, before modifiers. The scripts set base values with `SetCreatureProperty(c, p, v, 2)`
/// (character creation sets the attributes to 10 this way).
pub const PROPERTY_BASE: i32 = 2;
/// The current value of a depletable property: `SetCreatureProperty(c, HEALTH, v, 3)`.
pub const PROPERTY_CURRENT: i32 = 3;
/// Internal pool-maximum selector. The script getter interprets selector 4 as the stored modifier.
pub const PROPERTY_MAX: i32 = 4;

/// An item a creature blueprint gives its creature: carried (`ItemList`) or equipped in a slot
/// (`Equip_ItemList`, whose struct id is the slot).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlueprintItem {
    /// The slot it is equipped in, None if it is only carried.
    pub slot: Option<u32>,
    /// UTI blueprint resref.
    pub resref: String,
    /// `StackSize`, at least 1.
    pub stack: i32,
    /// The weapon set the entry's `SetNumber` names (0 or 1), None when it names none. A weapon of set 1 is the
    /// other set's: it is stowed there, not worn in the active set (see `World::make_gear`).
    pub set_number: Option<i32>,
    /// The entry's `Droppable`: whether the item goes into the creature's body bag when it dies. The real saves' area
    /// creatures hold 124,427 worn items that are not droppable and 2,642 that are (`sys_treasure` makes one droppable
    /// by chance on DYING).
    pub droppable: bool,
    /// The entry's `Stealable` (the item's save flag 16231).
    pub stealable: bool,
}

/// A raw modifier assigned by a script or restored from field 16301. Keep the original assignment
/// intact even when a much larger equipment contribution is being cancelled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AssignedModifier {
    value: f32,
    derived_at_assignment: f32,
}

/// What one creature has: its base values, current pools, effects, inventory and actions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CreatureRules {
    /// The race id (`race_base`), from the blueprint's `Race`.
    pub race: i32,
    /// The blueprint's `Rank` (`creatureranks`; 100 is the player's party).
    pub rank: i32,
    /// The blueprint's `Package` (`packages_base` row), 0 for none. Its `StartingClass` is the creature's class
    /// ([`Rules::apply_package_class`]).
    pub package: i32,
    /// Base values set by the blueprint or by a script. A property without one is derived.
    pub bases: HashMap<i32, f32>,
    /// The items the blueprint gives, until they are made as item objects in `inventory` (the
    /// rules loader does that on first use, then empties this).
    pub gear: Vec<BlueprintItem>,
    /// Current values of depletable properties. Absent means the maximum.
    pub current: HashMap<i32, f32>,
    /// Explicit modifiers and the equipment, effects and passives contributing when each was set.
    pub modifier_offset: HashMap<i32, AssignedModifier>,
    pub effects: EffectSet,
    /// The first simulation update after restoring a timed effect sets the owner's clock origin.
    pub(crate) restored_effect_clock_pending: bool,
    pub inventory: Inventory,
    /// Ability ids the creature has (AddAbility and RemoveAbility).
    pub abilities: Vec<i32>,
    /// The ids the blueprint's `SpellList` (`SpellNumber`), `TalentList` (`TalentNumber`) and `SkillList` (`SkillID`)
    /// name, in that order (the engine's loader 0x71f1f0). `World::ensure_creature` grants them, then empties this.
    pub listed_abilities: Vec<i32>,
    /// The abilities `listed_abilities` gave (the blueprint's own): the save's stat sheet is not written for them alone.
    pub blueprint_abilities: Vec<i32>,
    /// The rank in each class (SetClassRank).
    pub class_ranks: BTreeMap<i32, i32>,
    /// Seconds an attack takes, from SetAttackDuration. None uses the default.
    pub attack_duration: Option<f32>,
    /// Seconds a ranged attack aims before its shot, from SetAimLoopDuration (the exe's attack record +0x60).
    pub aim_loop_duration: Option<f32>,
    /// The action being carried out, if any.
    pub action: Option<Action>,
    /// The combat state a script set (SetCombatState). Zero by default (unverified meaning).
    pub combat_state: i32,
    /// The weapons are drawn (CommandUnsheatheWeapons; the exe's weapon-set record bytes +8 and +9, read by 0x7c34c0,
    /// see `World::weapons_unsheathed`). A creature in combat counts as drawn without it.
    pub weapons_drawn: bool,
    /// The weapon-set record's byte +10, the object reader's `WeaponsDrawn` field (`0x6c06f0`): the creature was placed with
    /// its weapons out and the combat setter's leave (`0x6abbf0`) does not sheathe them. The draw routine `0x6a7f30`
    /// clears it, and nothing else writes it.
    pub kept_drawn: bool,
    /// The regeneration accumulator in milliseconds (the property holder's +0x58, exe 0x71b0e0).
    pub regen_ms: i64,
    /// The active weapon set (SwitchWeaponSet). None is set 1 (unverified default).
    pub weapon_set: Option<i32>,
}

/// Read a creature from a UTC blueprint. The `PropertyList` gives the base of each property it
/// names (`Index`, with `Base` when present). Properties without a base stay derived. The
/// `ItemList` and `Equip_ItemList` are kept as [`BlueprintItem`]s in `gear`, so that the armour
/// and item properties of worn gear count toward the creature's stats once they are made.
pub fn from_blueprint(gff: &Gff3) -> aurora::Result<CreatureRules> {
    let top = gff.top();
    let mut rules = CreatureRules {
        race: top.get_sint("Race")?.unwrap_or(0) as i32,
        rank: top.get_sint("Rank")?.unwrap_or(0) as i32,
        package: top.get_sint("Package")?.unwrap_or(0) as i32,
        ..Default::default()
    };
    if top.has_field("PropertyList") {
        for entry in top.list("PropertyList")?.iter() {
            let Some(index) = entry.get_sint("Index")? else {
                continue;
            };
            if let Some(base) = entry.get_sint("Base")? {
                rules.bases.insert(index as i32, base as f32);
            } else if let Some(base) = entry.get_double("Base")? {
                rules.bases.insert(index as i32, base as f32);
            }
        }
    }
    for (list, field) in [
        ("SpellList", "SpellNumber"),
        ("TalentList", "TalentNumber"),
        ("SkillList", "SkillID"),
    ] {
        if !top.has_field(list) {
            continue;
        }
        for entry in top.list(list)?.iter() {
            if let Some(id) = entry.get_sint(field)? {
                rules.listed_abilities.push(id as i32);
            }
        }
    }
    rules.gear = blueprint_gear(gff)?;
    Ok(rules)
}

/// The inventory used both on creature creation and by LoadItemsFromTemplate.
pub(crate) fn blueprint_gear(gff: &Gff3) -> aurora::Result<Vec<BlueprintItem>> {
    let top = gff.top();
    let mut gear = Vec::new();
    for (label, slotted) in [("ItemList", false), ("Equip_ItemList", true)] {
        if !top.has_field(label) {
            continue;
        }
        for entry in top.list(label)?.iter() {
            let resref = entry.get_string("TemplateResRef")?.unwrap_or_default();
            if resref.is_empty() {
                continue;
            }
            gear.push(BlueprintItem {
                slot: slotted.then(|| entry.id()),
                resref,
                stack: entry.get_sint("StackSize")?.unwrap_or(1).max(1) as i32,
                set_number: slotted
                    .then(|| entry.get_sint("SetNumber").ok().flatten())
                    .flatten()
                    .map(|set| set as i32),
                droppable: entry.get_bool("Droppable")?.unwrap_or(false),
                stealable: entry.get_bool("Stealable")?.unwrap_or(false),
            });
        }
    }
    Ok(gear)
}

/// Read the creature blueprint `resref`, or None if it is missing or unreadable.
pub fn load_blueprint(resources: &ResMan, resref: &str) -> Option<CreatureRules> {
    let ty = aurora::filetype::from_extension("utc")?;
    let data = resources.get(resref, ty).ok()?;
    let gff = Gff3::parse_expecting(&data, u32::from_be_bytes(*b"UTC ")).ok()?;
    from_blueprint(&gff).ok()
}

impl Rules {
    /// The class record of `creature`, from its current class property.
    fn class_of(&self, creature: Option<&CreatureRules>) -> Option<&ClassDef> {
        let id = creature?.bases.get(&CURRENT_CLASS)?;
        self.tables.class(*id as i32)
    }

    /// The level: the level base if set (at least 1), else 1.
    pub fn level_of(&self, creature: Option<&CreatureRules>) -> i32 {
        creature
            .and_then(|c| c.bases.get(&LEVEL))
            .map_or(1, |&level| (level as i32).max(1))
    }

    /// The base value a property has when no base was set. Derived from the class, race and
    /// equipped items, and zero for properties with no rule here.
    fn derived_base(&self, creature: Option<&CreatureRules>, prop: i32) -> f32 {
        let class = self.class_of(creature);
        let steps = (self.level_of(creature) - 1) as f32;
        if let Some(index) = ATTRIBUTES.iter().position(|&a| a == prop) {
            let race = creature
                .and_then(|c| self.tables.race(c.race))
                .map_or(0.0, |r| r.adjust[index]);
            let class_adjust = class.map_or(0.0, |k| k.adjust[index]);
            return DEFAULT_ATTRIBUTE + race + class_adjust;
        }
        match prop {
            HEALTH => class.map_or(0.0, |k| k.base_health + k.health_per_level * steps),
            MANA_STAMINA => class.map_or(0.0, |k| {
                k.base_mana_stamina + k.depletable_progression * steps
            }),
            ATTACK => class.map_or(0.0, |k| k.base_attack),
            // The saves hold the class row's BaseDefense at every level (Warrior 45, Rogue 50, Mage 40, pass 42):
            // DefensePerLevel does not add to it.
            DEFENSE => class.map_or(0.0, |k| k.base_defense),
            // The Armor of worn items is a modifier (see `modifier`), not part of the base, so a base set to 0 by a script
            // or a save does not hide it.
            _ => 0.0,
        }
    }

    /// The base of `prop` for `id`: the set base, or the derived one.
    pub fn base(&self, id: ObjectId, prop: i32) -> f32 {
        let creature = self.creatures.get(&id);
        creature
            .and_then(|c| c.bases.get(&prop).copied())
            .unwrap_or_else(|| self.derived_base(creature, prop))
    }

    /// The total modifier on `prop`: effects, equipped item properties and the offset a load set.
    pub fn modifier(&self, id: ObjectId, prop: i32) -> f32 {
        self.modifier_in_mode(id, prop, PassiveMode::Equipped)
    }

    pub(crate) fn modifier_for_save(&self, id: ObjectId, prop: i32) -> f32 {
        self.modifier_in_mode(id, prop, PassiveMode::Saving)
    }

    fn modifier_in_mode(&self, id: ObjectId, prop: i32, mode: PassiveMode) -> f32 {
        // Simple's +0x18 getter is constant zero; its total (0x79c6d0) has no modifier field.
        if self
            .tables
            .property(prop)
            .is_some_and(|def| def.kind == PropertyKind::Simple)
        {
            return 0.0;
        }
        let Some(creature) = self.creatures.get(&id) else {
            return 0.0;
        };
        let derived = self.derived_modifier(id, creature, prop, mode);
        creature
            .modifier_offset
            .get(&prop)
            .map_or(derived, |assigned| {
                let change = f64::from(derived) - f64::from(assigned.derived_at_assignment);
                (f64::from(assigned.value) + change) as f32
            })
    }

    fn derived_modifier(
        &self,
        id: ObjectId,
        creature: &CreatureRules,
        prop: i32,
        mode: PassiveMode,
    ) -> f32 {
        let from_effects: f32 = creature
            .effects
            .modifiers()
            .filter(|&(p, _)| p == prop)
            .map(|(_, amount)| amount)
            .sum();
        let from_items: f32 = creature
            .inventory
            .equipped
            .values()
            .filter_map(|item| self.items.get(item))
            .flat_map(|item| item.bonuses())
            .filter_map(|bonus| bonus.property_modifier())
            .filter(|&(p, _)| p == prop)
            .map(|(_, amount)| amount)
            .sum();
        // The worn items' stats that name this property in `itemstatdefines` (CreatureProp: Armor to 11, Defense to 10,
        // Spellpower to 13, MissileDeflection to 22, AbilityCostModifier to 41), each as GetItemStat gives it: scaled by
        // the material where `materialrules` has the column. A save holds them in the modifier (pass 170 for Armor:
        // the hero's saved Armor is his light armour's total; pass 384 for the others). The exe adds them per worn item
        // in `0x71b3c0`, with +1 when the items are worn (`0x756540`, the weapon set switch).
        let from_stats: f32 = creature
            .inventory
            .equipped
            .values()
            .filter_map(|item| self.items.get(item))
            .map(|item| {
                self.tables
                    .item_stat_properties
                    .iter()
                    .filter(|&(_, &p)| p == prop)
                    .map(|(&stat, _)| {
                        self.tables
                            .item_stat_value(item.base_item, item.material, stat)
                    })
                    .sum::<f32>()
            })
            .sum();
        from_effects + from_items + from_stats + self.passive_modifier(id, creature, prop, mode)
    }

    /// What the passive pairs of the abilities `creature` holds add to `prop` (exe `0x71ba40` walks the ability lists
    /// and calls `0x71b600` for each: the ability's `abi_base` `Passive_ID`, then that `passive_abilities` row's
    /// `Prop1..3` and `Modifier1..3` are added to the property's modifier). A row with `Conditional` 0 always counts.
    /// A weapon-dependent row uses the equipped mode even with the blades sheathed. The native
    /// writer at 0x71ba40 removes these rows around the call to 0x797000 and restores them after.
    fn passive_modifier(
        &self,
        id: ObjectId,
        creature: &CreatureRules,
        prop: i32,
        scope: PassiveMode,
    ) -> f32 {
        if self.tables.ability_passives.is_empty() {
            return 0.0;
        }
        let mut mode = None;
        let mut total = 0.0;
        for def in creature
            .abilities
            .iter()
            .filter_map(|&a| self.tables.ability_passive(a))
        {
            let amount: f32 = def
                .pairs
                .iter()
                .filter(|&&(p, _)| p == prop)
                .map(|&(_, amount)| amount)
                .sum();
            if amount == 0.0 {
                continue;
            }
            let counts = def.conditional == 0
                || scope == PassiveMode::Equipped && {
                    let mode = *mode.get_or_insert_with(|| self.weapon_mode(id));
                    matches!(mode, 1 | 2 | 4 | 8 | 0x10) && def.conditional & mode != 0
                };
            if counts {
                total += amount;
            }
        }
        total
    }

    /// Add `delta` to the modifier offset of `prop` for `id`. This is where a script's `UpdateCreatureProperty` lands
    /// on an attribute (the exe's writers 0x71a710 and 0x71a800 reach the property object's vtable, not its base): the
    /// base stays as it was, so a temporary change such as a stun's -1000 is undone by the opposite delta, and a save
    /// taken in between holds the base and the modifier apart (16300 and 16301).
    pub fn add_modifier(&mut self, id: ObjectId, prop: i32, delta: f32) {
        self.set_modifier(id, prop, self.modifier(id, prop) + delta);
    }

    /// The offsets [`Rules::restore_modifier`] left on `id`, by property.
    pub fn modifier_offsets(&self, id: ObjectId) -> Vec<(i32, f32)> {
        self.creatures
            .get(&id)
            .map(|c| {
                c.modifier_offset
                    .iter()
                    .map(|(&p, assigned)| (p, assigned.value - assigned.derived_at_assignment))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Set the modifier a load found on `prop` (16301): the offset is the saved modifier less the one the port derives
    /// from effects and items now. Call it after the effects and items are back, so nothing counts twice.
    pub fn restore_modifier(&mut self, id: ObjectId, prop: i32, saved: f32) {
        self.assign_modifier(id, prop, saved, PassiveMode::Saving);
    }

    /// Assign the raw modifier. Later changes to gear, effects and passives still contribute their deltas.
    pub fn set_modifier(&mut self, id: ObjectId, prop: i32, value: f32) {
        self.assign_modifier(id, prop, value, PassiveMode::Equipped);
    }

    fn assign_modifier(&mut self, id: ObjectId, prop: i32, value: f32, mode: PassiveMode) {
        if self
            .tables
            .property(prop)
            .is_some_and(|def| def.kind == PropertyKind::Simple)
        {
            return;
        }
        let derived_at_assignment = self
            .creatures
            .get(&id)
            .map_or(0.0, |c| self.derived_modifier(id, c, prop, mode));
        let assigned = &mut self.creatures.entry(id).or_default().modifier_offset;
        if value == derived_at_assignment {
            assigned.remove(&prop);
        } else {
            assigned.insert(
                prop,
                AssignedModifier {
                    value,
                    derived_at_assignment,
                },
            );
        }
    }

    /// The effective value for combat and the character sheet. Saves store the base and modifier separately.
    pub fn value(&self, id: ObjectId, prop: i32) -> f32 {
        match self.tables.property(prop) {
            Some(def) => self.property_total(id, def, 0),
            None => self.base(id, prop) + self.modifier(id, prop),
        }
    }

    fn property_total(&self, id: ObjectId, def: &PropertyDef, active_attributes: u8) -> f32 {
        let bonus = match def.kind {
            PropertyKind::Attribute | PropertyKind::Depletable | PropertyKind::Simple
                if def.engine_link != 0 =>
            {
                self.attribute_bonus(id, def, active_attributes)
            }
            _ => 0.0,
        };
        // The shared total getter (0x79c760) sums in x87 precision, then rounds the result to f32 before clamping.
        let total = f64::from(self.base(id, def.id))
            + f64::from(bonus)
            + f64::from(self.modifier(id, def.id));
        (total as f32).max(def.min).min(def.max)
    }

    /// Retail dispatches on the properties.gda EngineLink at 0xc0f604. Each operand reads its own clamped total.
    fn attribute_bonus(&self, id: ObjectId, def: &PropertyDef, mut active_attributes: u8) -> f32 {
        // An override can give a source attribute a link back to itself. The native guard at 0x79c5b0
        // suppresses the re-entered bonus only. Only the six attribute IDs can recur as operands.
        if (STRENGTH..=CONSTITUTION).contains(&def.id) {
            let bit = 1 << def.id;
            if active_attributes & bit != 0 {
                return 0.0;
            }
            active_attributes |= bit;
        }
        let delta = |attribute| {
            let total = self.tables.property(attribute).map_or(0.0, |source| {
                self.property_total(id, source, active_attributes)
            });
            f64::from(total) - f64::from(DEFAULT_ATTRIBUTE)
        };
        (match def.engine_link {
            1 => (delta(STRENGTH).max(0.0) + delta(DEXTERITY).max(0.0)) * 0.5,
            2 => delta(DEXTERITY).max(0.0),
            4 => delta(CUNNING).max(0.0) / 7.0,
            5 => delta(MAGIC).max(0.0),
            6 => delta(CONSTITUTION).max(0.0) * 5.0,
            7 => delta(WILLPOWER).max(0.0) * 5.0,
            8 => (delta(MAGIC) + delta(WILLPOWER) + delta(CUNNING)) * 0.5,
            9 => (delta(STRENGTH) + delta(CONSTITUTION) + delta(DEXTERITY)) * 0.5,
            _ => 0.0, // Includes link 3 (Armor).
        }) as f32
    }

    /// Whether an effect of type `kind` is on the creature.
    pub fn creature_has_effect(&self, id: ObjectId, kind: i32) -> bool {
        self.creatures
            .get(&id)
            .is_some_and(|c| c.effects.has_kind(kind))
    }

    /// The current value of a depletable property, below its maximum. Other properties give
    /// their value.
    pub fn current(&self, id: ObjectId, prop: i32) -> f32 {
        let max = self.value(id, prop);
        if !self.is_depletable(prop) {
            return max;
        }
        match self.creatures.get(&id).and_then(|c| c.current.get(&prop)) {
            Some(&stored) => stored.min(max).max(0.0),
            None => max,
        }
    }

    /// Whether `prop` is a depletable pool, from the properties table.
    pub fn is_depletable(&self, prop: i32) -> bool {
        self.tables
            .property(prop)
            .is_some_and(|def| def.kind == PropertyKind::Depletable)
    }

    /// Set the base of `prop` for `id`. It stays a set value until cleared.
    pub fn set_base(&mut self, id: ObjectId, prop: i32, value: f32) {
        self.creatures
            .entry(id)
            .or_default()
            .bases
            .insert(prop, value);
    }

    /// Set the current value of a depletable pool, clamped to 0 and its maximum. With `DAO_HP_TRACE=<object id>`
    /// each health change of that creature is printed once, with the cause the caller set (`set_hp_cause`).
    pub fn set_current(&mut self, id: ObjectId, prop: i32, value: f32) {
        let max = self.value(id, prop);
        let before = self.current(id, prop);
        let mut after = value.min(max).max(0.0);
        // CURSE_OF_MORTALITY (1046): "the target cannot heal or regenerate health" (379554, GUESSED reading of the
        // type, see `combat::EVASION`); a dead creature (health 0) can still be raised.
        if prop == HEALTH
            && after > before
            && before > 0.0
            && self.creature_has_effect(id, super::combat::CURSE_OF_MORTALITY)
        {
            after = before;
        }
        self.store_current(id, prop, before, after, max);
    }

    /// Getter +0x24 (0x54f7b0) reads the stored current without reclamping. Restore can
    /// supply a current above a temporary maximum. A subsequent pool write reclamps it.
    pub(crate) fn script_current(&self, id: ObjectId, prop: i32) -> f32 {
        self.creatures
            .get(&id)
            .and_then(|c| c.current.get(&prop).copied())
            .unwrap_or_else(|| self.value(id, prop))
    }

    /// Direct script property writes use the pool setter at 0x79c8d0. Base and modifier writes
    /// pass the current from before the maximum changed, so raising the maximum never heals.
    pub(crate) fn set_script_current(
        &mut self,
        id: ObjectId,
        prop: i32,
        before: f32,
        requested: f32,
        floor: f32,
    ) -> f32 {
        let max = self.value(id, prop);
        let after = requested.max(floor).min(max);
        self.store_current(id, prop, before, after, max);
        after
    }

    fn store_current(&mut self, id: ObjectId, prop: i32, before: f32, after: f32, max: f32) {
        self.creatures
            .entry(id)
            .or_default()
            .current
            .insert(prop, after);
        // 0x6afb90: a pool that goes from above 0 to 0 sends MANA_STAM_DEPLETED (64) to the creature; the world
        // sends it at its next tick (see `World::tick`).
        if prop == MANA_STAMINA && before > 0.0 && after <= 0.0 {
            self.depleted.push(id);
        }
        if prop == HEALTH {
            // The cause is the caller's, for this one write (see `set_hp_cause`).
            let cause = HP_CAUSE.with(|c| c.replace("other"));
            if hp_trace_matches(id) && (after - before).abs() > 1e-6 {
                let combat = self.creatures.get(&id).map_or(0, |c| c.combat_state);
                println!(
                    "[hp] {id:?} health {before:.2} -> {after:.2} of {max:.1} ({cause}) combat {combat}"
                );
            }
        }
    }

    /// Set the current value of a depletable pool from a save (16302), without clamping it to the maximum: a load
    /// gives the items and effects back after the stats, so the maximum is not final yet. [`Rules::current`] clamps
    /// it to the maximum when it is read. The exe loads it the same way, unclamped (0x79d230).
    pub fn restore_current(&mut self, id: ObjectId, prop: i32, value: f32) {
        self.creatures
            .entry(id)
            .or_default()
            .current
            .insert(prop, value.max(0.0));
    }

    /// The value a sub-property asks for: the value, the base or the maximum.
    pub fn sub_value(&self, id: ObjectId, prop: i32, sub: i32) -> f32 {
        match sub {
            PROPERTY_BASE => self.base(id, prop),
            PROPERTY_TOTAL | PROPERTY_MAX => self.value(id, prop),
            _ => self.current(id, prop),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::effects::{DurationType, EffectSpec, MODIFY_PROPERTY};
    use super::super::items::Item;
    use super::super::tables::testing::table;
    use super::super::tables::ARMOR;
    use super::super::tables::{ItemStatDef, PassiveDef, Tables};
    use super::*;

    fn tables() -> Tables {
        Tables::from_source(|name| {
            match name {
            "properties" => Some(table(
                "2DA V2.0\n\n  ID Stat Type Min Max\n\
                 1 Strength ATTRIBUTE 0 1000\n\
                 7 Health DEPLETABLE 1 9999\n\
                 9 Attack ATTRIBUTE 0 1000\n",
            )),
            "cla_data" => Some(table(
                "2DA V2.0\n\n  ID Label BaseHealth BUsesMana BaseManaStamina DepletableProgression \
                 BaseAttack BaseDefense DefensePerLevel HealthPerLevel DamagePerLevel StrAdjust \
                 DexAdjust WillAdjust MagAdjust IntAdjust ConAdjust\n\
                 1 Warrior 100 0 100 5 60 45 1 6 0.4 4 3 0 0 0 3\n",
            )),
            "race_base" => Some(table(
                "2DA V2.0\n\n  ID Label StrAdjust DexAdjust IntAdjust WillAdjust\n\
                 3 Human 1 1 1 0\n",
            )),
            _ => None,
        }
        })
    }

    fn rules() -> Rules {
        let mut rules = Rules::for_tests(tables());
        // The install's itemstatdefines names Armor's property (CreatureProp 11); the test tables have no such sheet.
        rules.tables.item_stat_properties.insert(1, ARMOR);
        rules.tables.item_stats.insert(
            7,
            ItemStatDef {
                id: 7,
                armor: 4.0,
                ..Default::default()
            },
        );
        rules
    }

    fn who() -> ObjectId {
        ObjectId(0x300)
    }

    #[test]
    fn a_warrior_at_level_one_derives_from_the_class() {
        let mut rules = rules();
        rules.creatures.insert(
            who(),
            CreatureRules {
                race: 3,
                bases: [(CURRENT_CLASS, 1.0)].into_iter().collect(),
                ..Default::default()
            },
        );
        assert_eq!(rules.value(who(), HEALTH), 100.0);
        assert_eq!(rules.value(who(), ATTACK), 60.0);
        assert_eq!(rules.value(who(), DEFENSE), 45.0);
        // Human 1 plus warrior 4 on Strength, default 10.
        assert_eq!(rules.value(who(), 1), 15.0);
    }

    #[test]
    fn health_scales_with_level_and_a_base_overrides_the_derivation() {
        let mut rules = rules();
        rules.set_base(who(), CURRENT_CLASS, 1.0);
        rules.set_base(who(), LEVEL, 3.0);
        assert_eq!(rules.value(who(), HEALTH), 112.0);
        rules.set_base(who(), HEALTH, 50.0);
        assert_eq!(rules.value(who(), HEALTH), 50.0);
    }

    #[test]
    fn effect_and_item_modifiers_add_to_the_base_within_range() {
        let mut rules = rules();
        rules.set_base(who(), CURRENT_CLASS, 1.0);
        let mut spec = EffectSpec::new(MODIFY_PROPERTY, DurationType::Permanent, 0.0, who());
        spec.integers.insert(0, 1);
        spec.floats.insert(0, 10.0);
        let t = &rules.tables;
        rules
            .creatures
            .entry(who())
            .or_default()
            .effects
            .apply(spec, t);
        // No race here: Strength is 10 + warrior 4, plus the effect's 10.
        assert_eq!(rules.value(who(), 1), 24.0);

        // An item gives +4 Attack while equipped.
        let armour = ObjectId(0x301);
        rules.items.insert(
            armour,
            Item {
                base_item: 7,
                properties: vec![super::super::items::ItemProperty {
                    effect: MODIFY_PROPERTY,
                    int0: ATTACK,
                    float0: 4.0,
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        let creature = rules.creatures.get_mut(&who()).unwrap();
        creature.inventory.carried.push(armour);
        creature.inventory.equip(armour, 2);
        assert_eq!(rules.value(who(), ATTACK), 64.0);
        // Armor comes from the item's stats.
        assert_eq!(rules.value(who(), ARMOR), 4.0);
    }

    /// A creature with no saved Armor base takes the sum of its worn items' Armor stat, which GetItemStat scales by the
    /// material (pass 170: Loghain's armour came out at the bare base items' value).
    #[test]
    fn derived_armor_scales_with_the_items_material() {
        let mut rules = rules();
        rules.tables.item_stat_labels.insert(1, "Armor".into());
        rules.tables.material_types.insert(5, 3);
        rules
            .tables
            .material_rules
            .insert(3, [("armor".to_string(), 1.4)].into_iter().collect());
        let armour = ObjectId(0x302);
        rules.items.insert(
            armour,
            Item {
                base_item: 7,
                material: 5,
                ..Default::default()
            },
        );
        let creature = rules.creatures.entry(who()).or_default();
        creature.inventory.carried.push(armour);
        creature.inventory.equip(armour, 2);
        assert_eq!(rules.value(who(), ARMOR), 4.0 * 1.4);
    }

    /// A creature whose Armor base is set to 0 (a script's SetCreatureProperty base 0, which the hero and Alistair carry)
    /// still wears the armour of its worn items: the items' Armor is a modifier, added to the base, not a stand-in for
    /// it. Before this, a set base hid the worn armour (the Redcliffe night's hero had 0 armour in combat).
    #[test]
    fn worn_armor_counts_when_the_armor_base_is_set_to_zero() {
        let mut rules = rules();
        rules.tables.item_stat_labels.insert(1, "Armor".into());
        let armour = ObjectId(0x303);
        rules.items.insert(
            armour,
            Item {
                base_item: 7,
                ..Default::default()
            },
        );
        let creature = rules.creatures.entry(who()).or_default();
        creature.inventory.carried.push(armour);
        creature.inventory.equip(armour, 2);
        rules.set_base(who(), ARMOR, 0.0);
        assert_eq!(rules.value(who(), ARMOR), 4.0);
    }

    #[test]
    fn a_worn_items_stat_counts_on_the_property_its_column_names() {
        let mut rules = rules();
        // A large round shield (base item 14): Defense 3.0 (stat 3, property 10) and MissileDeflection 2.25 (stat 8,
        // property 22). Its Attack is 0 and names no property (CreatureProp 0), so it adds nothing.
        rules.tables.item_stat_properties.insert(3, DEFENSE);
        rules.tables.item_stat_properties.insert(8, 22);
        rules.tables.item_stats.insert(
            14,
            ItemStatDef {
                id: 14,
                defense: 3.0,
                missile_deflection: 2.25,
                attack: 5.0,
                ..Default::default()
            },
        );
        let shield = ObjectId(0x304);
        rules.items.insert(
            shield,
            Item {
                base_item: 14,
                ..Default::default()
            },
        );
        let creature = rules.creatures.entry(who()).or_default();
        creature.inventory.carried.push(shield);
        creature.inventory.equip(shield, 1);
        assert_eq!(rules.modifier(who(), DEFENSE), 3.0);
        assert_eq!(rules.modifier(who(), 22), 2.25);
        assert_eq!(rules.modifier(who(), ATTACK), 0.0);
    }

    #[test]
    fn a_value_is_clamped_to_its_range() {
        let mut rules = rules();
        rules.set_base(who(), 1, 5000.0);
        assert_eq!(rules.value(who(), 1), 1000.0);
    }

    fn combat_bonus_rules() -> Rules {
        Rules::for_tests(Tables::from_source(|name| {
            (name == "properties").then(|| {
                table(
                    "ID Stat Type Min Max EngineLink
                 1 Strength ATTRIBUTE 0 1000 0
                 2 Dexterity ATTRIBUTE 0 1000 0
                 3 Willpower ATTRIBUTE 0 1000 0
                 4 Magic ATTRIBUTE 0 1000 0
                 5 Cunning ATTRIBUTE 0 1000 0
                 6 Constitution ATTRIBUTE 0 1000 0
                 9 Attack ATTRIBUTE 0 1000 1
                 10 Defense ATTRIBUTE 0 1000 2
                 11 Armor ATTRIBUTE 0 1000 3
                 13 SpellPower ATTRIBUTE 0 1000 5
                 32 Resistance_Mind ATTRIBUTE -100 100 8
                 33 Resistance_Physical ATTRIBUTE -100 100 9
                 53 AP_BONUS ATTRIBUTE -100 100 4",
                )
            })
        }))
    }

    #[test]
    fn combat_bonuses_use_effective_attributes_and_keep_signed_resistances() {
        use super::super::tables::{AP_BONUS, SPELL_POWER};
        let mut rules = combat_bonus_rules();
        let properties = [ATTACK, DEFENSE, ARMOR, SPELL_POWER, 32, 33, AP_BONUS];
        // Strength, Dexterity, Willpower, Magic, Cunning, Constitution.
        for (attributes, expected) in [
            ([10.0; 6], [0.0; 7]),
            (
                [16.0, 6.0, 8.0, 15.0, 13.5, 6.0],
                [3.0, 0.0, 0.0, 5.0, 3.25, -1.0, 0.5],
            ),
            (
                [6.0, 13.0, 8.0, 5.0, 9.0, 11.0],
                [1.5, 3.0, 0.0, 0.0, -4.0, 0.0, 0.0],
            ),
        ] {
            for (prop, value) in ATTRIBUTES.into_iter().zip(attributes) {
                rules.set_base(who(), prop, value);
            }
            assert_eq!(properties.map(|prop| rules.value(who(), prop)), expected);
        }
        // Source totals clamp first. Destination base and modifier are added before its clamp.
        rules.set_base(who(), DEXTERITY, 998.0);
        rules.add_modifier(who(), DEXTERITY, 5.0);
        rules.set_base(who(), DEFENSE, 13.0);
        rules.add_modifier(who(), DEFENSE, -5.0);
        assert_eq!(rules.value(who(), DEFENSE), 998.0);
        rules.add_modifier(who(), DEFENSE, 4.0);
        assert_eq!(rules.value(who(), DEFENSE), 1000.0);
    }

    #[test]
    fn a_simple_total_uses_its_link_and_has_no_modifier_field() {
        let mut rules = combat_bonus_rules();
        rules.tables.properties.get_mut(&ATTACK).unwrap().kind = PropertyKind::Simple;
        rules.set_base(who(), STRENGTH, 14.0);
        rules.set_base(who(), DEXTERITY, 10.0);
        rules.set_base(who(), ATTACK, 20.0);
        let mut effect = EffectSpec::new(MODIFY_PROPERTY, DurationType::Permanent, 0.0, who());
        effect.integers.insert(0, ATTACK);
        effect.floats.insert(0, 12.0);
        rules
            .creatures
            .get_mut(&who())
            .unwrap()
            .effects
            .restore(effect, 0.0);
        rules.set_modifier(who(), ATTACK, 5.0);
        assert_eq!(rules.modifier(who(), ATTACK), 0.0);
        assert_eq!(rules.value(who(), ATTACK), 22.0);
    }

    #[test]
    fn a_recursive_engine_link_only_suppresses_the_reentered_bonus() {
        let mut rules = combat_bonus_rules();
        rules
            .tables
            .properties
            .get_mut(&STRENGTH)
            .unwrap()
            .engine_link = 1;
        rules.set_base(who(), STRENGTH, 11.0);
        rules.add_modifier(who(), STRENGTH, 1.0);
        rules.set_base(who(), DEXTERITY, 14.0);
        // The nested read sees Strength 12. The outer read adds (2 + 4) / 2 to 12.
        assert_eq!(rules.value(who(), STRENGTH), 15.0);
        assert_eq!(rules.value(who(), ATTACK), 4.5);
    }

    #[test]
    fn depletables_start_full_and_stay_within_the_maximum() {
        let mut rules = rules();
        rules.set_base(who(), CURRENT_CLASS, 1.0);
        assert_eq!(rules.current(who(), HEALTH), 100.0);
        rules.set_current(who(), HEALTH, 40.0);
        assert_eq!(rules.current(who(), HEALTH), 40.0);
        rules.set_current(who(), HEALTH, 900.0);
        assert_eq!(rules.current(who(), HEALTH), 100.0);
        rules.set_current(who(), HEALTH, -5.0);
        assert_eq!(rules.current(who(), HEALTH), 0.0);
    }

    #[test]
    fn a_saved_current_is_kept_unclamped_and_read_within_the_maximum() {
        let mut rules = rules();
        rules.set_base(who(), CURRENT_CLASS, 1.0);
        // A load sets the saved current before the maximum is final: it reads at the maximum for now...
        rules.restore_current(who(), HEALTH, 150.0);
        assert_eq!(rules.current(who(), HEALTH), 100.0);
        // ...and the saved value comes back once the maximum is raised (an item or an effect given back later).
        rules.set_base(who(), HEALTH, 200.0);
        assert_eq!(rules.current(who(), HEALTH), 150.0);
        rules.restore_current(who(), HEALTH, -3.0);
        assert_eq!(rules.current(who(), HEALTH), 0.0);
    }

    #[test]
    fn a_depletables_maximum_is_base_plus_the_attribute_bonus_plus_the_modifier() {
        use super::super::tables::PropertyDef;
        let mut rules = rules();
        // The properties table's EngineLink: health 6 (Constitution), mana or stamina 7 (Willpower).
        let def = |id: i32, kind, engine_link| PropertyDef {
            id,
            label: String::new(),
            kind,
            min: 0.0,
            max: 9999.0,
            engine_link,
        };
        rules
            .tables
            .properties
            .insert(HEALTH, def(HEALTH, PropertyKind::Depletable, 6));
        rules
            .tables
            .properties
            .insert(MANA_STAMINA, def(MANA_STAMINA, PropertyKind::Depletable, 7));
        rules
            .tables
            .properties
            .insert(CONSTITUTION, def(CONSTITUTION, PropertyKind::Attribute, 0));
        rules
            .tables
            .properties
            .insert(WILLPOWER, def(WILLPOWER, PropertyKind::Attribute, 0));
        rules.set_base(who(), HEALTH, 190.0);
        rules.set_base(who(), MANA_STAMINA, 170.0);
        rules.set_base(who(), CONSTITUTION, 20.0);
        rules.set_base(who(), WILLPOWER, 23.0);
        // Constitution 20 adds (20 - 10) * 5 = 50; Willpower 23 adds (23 - 10) * 5 = 65.
        assert_eq!(rules.value(who(), HEALTH), 240.0);
        assert_eq!(rules.value(who(), MANA_STAMINA), 235.0);
        // The save's modifier (25) is added once, however often a load sets it.
        rules.restore_modifier(who(), MANA_STAMINA, 25.0);
        rules.restore_modifier(who(), MANA_STAMINA, 25.0);
        assert_eq!(rules.value(who(), MANA_STAMINA), 260.0);
        // Below 10 an attribute gives nothing, and the current value stays within the maximum.
        rules.set_base(who(), WILLPOWER, 8.0);
        assert_eq!(rules.value(who(), MANA_STAMINA), 195.0);
        rules.set_current(who(), HEALTH, 999.0);
        assert_eq!(rules.current(who(), HEALTH), 240.0);
        // A property with no EngineLink (0) has no bonus: its maximum is the base.
        rules.set_base(who(), 9, 40.0);
        assert_eq!(rules.value(who(), 9), 40.0);
    }

    #[test]
    fn a_blueprint_gives_its_race_and_the_bases_it_names() {
        let utc = u32::from_be_bytes(*b"UTC ");
        let mut writer = aurora::gff3::Gff3Writer::new(utc, u32::from_be_bytes(*b"V3.2"));
        let top = writer.top();
        top.add_sint32("Race", 3);
        let list = top.add_list("PropertyList");
        let class = list.add_struct(0);
        class.add_sint32("Index", CURRENT_CLASS);
        class.add_sint32("Base", 1);
        // An entry with no Base names a property without setting it.
        list.add_struct(0).add_sint32("Index", LEVEL);
        let bytes = writer.to_bytes();

        let gff = Gff3::parse_expecting(&bytes, utc).unwrap();
        let rules = from_blueprint(&gff).unwrap();
        assert_eq!(rules.race, 3);
        assert_eq!(rules.bases.get(&CURRENT_CLASS), Some(&1.0));
        assert!(!rules.bases.contains_key(&LEVEL));
    }

    /// The passive tables the exe reads (`passive_abilities` and the `Passive_ID` of `abi_base`): ability 150005 is
    /// TRAIT_HIGH_MORALE (passive 1005: Armor +2, Defense +5, Strength +3), 5201 a dual-weapon talent whose passive
    /// counts in the dual-weapon mode only (Conditional 8), 90 a talent with a two-handed-only passive (Conditional 4).
    fn passive_rules() -> Rules {
        use super::super::items::BaseItemDef;
        let mut rules = rules();
        rules.tables.passives = [
            (
                1005,
                PassiveDef {
                    pairs: vec![(ARMOR, 2.0), (DEFENSE, 5.0), (1, 3.0)],
                    conditional: 0,
                },
            ),
            (
                5200,
                PassiveDef {
                    pairs: vec![(ATTACK, 5.0), (DEFENSE, 5.0)],
                    conditional: 8,
                },
            ),
            (
                6000,
                PassiveDef {
                    pairs: vec![(ATTACK, 7.0)],
                    conditional: 4,
                },
            ),
        ]
        .into_iter()
        .collect();
        rules.tables.ability_passives = [(150005, 1005), (5201, 5200), (90, 6000)]
            .into_iter()
            .collect();
        let base = |id, item_type, equippable_slots| BaseItemDef {
            id,
            item_type,
            equippable_slots,
            ..Default::default()
        };
        // A longsword (melee, main or off hand), a greatsword (melee, main hand only), a shield and a bow.
        for def in [base(2, 2, 3), base(5, 2, 1), base(6, 3, 2), base(19, 6, 1)] {
            rules.tables.base_items.insert(def.id, def);
        }
        rules
    }

    fn wield(rules: &mut Rules, items: &[(u32, i32, u32)]) {
        let creature = rules.creatures.entry(who()).or_default();
        for &(object, base_item, slot) in items {
            let object = ObjectId(object);
            rules.items.insert(
                object,
                Item {
                    base_item,
                    ..Default::default()
                },
            );
            creature.inventory.carried.push(object);
            creature.inventory.equip(object, slot);
        }
    }

    fn give(rules: &mut Rules, ability: i32) {
        rules
            .creatures
            .entry(who())
            .or_default()
            .abilities
            .push(ability);
    }

    /// The exe's stat refresh (0x71ba40) applies a held ability's `Passive_ID` pairs to the modifiers: TRAIT_HIGH_MORALE
    /// gives Defense +5, Armor +2 and Strength +3, and RemoveAbility (0x71ef00 -> 0x71b600 with sign -1) takes them back.
    #[test]
    fn a_held_trait_adds_its_passive_pairs_and_removing_it_restores_them() {
        let mut rules = passive_rules();
        rules.set_base(who(), CURRENT_CLASS, 1.0);
        let (defense, armor, strength) = (
            rules.value(who(), DEFENSE),
            rules.value(who(), ARMOR),
            rules.value(who(), 1),
        );
        give(&mut rules, 150005);
        assert_eq!(rules.value(who(), DEFENSE), defense + 5.0);
        assert_eq!(rules.value(who(), ARMOR), armor + 2.0);
        assert_eq!(rules.value(who(), 1), strength + 3.0);
        assert_eq!(rules.modifier(who(), DEFENSE), 5.0);
        rules.creatures.get_mut(&who()).unwrap().abilities.clear();
        assert_eq!(rules.value(who(), DEFENSE), defense);
        assert_eq!(rules.value(who(), ARMOR), armor);
        assert_eq!(rules.value(who(), 1), strength);
    }

    /// A save holds the modifier with the passives in it, so a load that grants the abilities first and then restores
    /// the modifier does not count them twice.
    #[test]
    fn a_restored_modifier_does_not_count_the_passives_twice() {
        let mut rules = passive_rules();
        give(&mut rules, 150005);
        rules.restore_modifier(who(), DEFENSE, 5.0);
        assert_eq!(rules.modifier(who(), DEFENSE), 5.0);
        rules.restore_modifier(who(), DEFENSE, 7.0);
        assert_eq!(rules.modifier(who(), DEFENSE), 7.0);
    }

    #[test]
    fn an_assigned_modifier_keeps_its_float_and_tracks_later_passive_changes() {
        let mut rules = passive_rules();
        give(&mut rules, 150005);
        let passive = rules.modifier(who(), DEFENSE);
        assert!(passive > 0.0);
        rules.set_modifier(who(), DEFENSE, f32::MIN_POSITIVE);
        assert_eq!(rules.modifier(who(), DEFENSE), f32::MIN_POSITIVE);
        rules.creatures.get_mut(&who()).unwrap().abilities.clear();
        assert_eq!(rules.modifier(who(), DEFENSE), f32::MIN_POSITIVE - passive);
    }

    /// `Conditional` is a mask of weapon modes (0x71b600 switches on the mode 0x71a0c0 gives): a dual-weapon passive
    /// counts with two melee weapons only, a two-handed one with a main-hand-only melee weapon alone.
    /// A pool that runs out marks the creature once for MANA_STAM_DEPLETED (0x6afb90 sends it when the old value is
    /// above 0 and the new one is not); a pool already at 0 does not mark it again.
    #[test]
    fn running_out_of_mana_marks_the_creature_once() {
        let mut rules = rules();
        rules.tables.properties.insert(
            MANA_STAMINA,
            super::super::tables::PropertyDef {
                id: MANA_STAMINA,
                label: String::new(),
                kind: PropertyKind::Depletable,
                min: 0.0,
                max: 9999.0,
                engine_link: 7,
            },
        );
        rules.set_base(who(), MANA_STAMINA, 50.0);
        rules.set_current(who(), MANA_STAMINA, 10.0);
        assert!(rules.depleted.is_empty());
        rules.set_current(who(), MANA_STAMINA, -5.0);
        rules.set_current(who(), MANA_STAMINA, 0.0);
        assert_eq!(rules.depleted, vec![who()]);
    }

    #[test]
    fn a_conditional_passive_counts_only_in_its_weapon_mode() {
        let mut rules = passive_rules();
        give(&mut rules, 5201);
        give(&mut rules, 90);
        rules.creatures.get_mut(&who()).unwrap().combat_state = 1;
        // Bare handed (mode 0xff): neither counts.
        assert_eq!(rules.weapon_mode(who()), 0xff);
        assert_eq!(rules.modifier(who(), ATTACK), 0.0);
        // One longsword (mode 1): neither.
        wield(&mut rules, &[(0x401, 2, 0)]);
        assert_eq!(rules.weapon_mode(who()), 1);
        assert_eq!(rules.modifier(who(), ATTACK), 0.0);
        // Two longswords (mode 8): the dual-weapon passive, with its second pair, not the two-handed one.
        wield(&mut rules, &[(0x402, 2, 1)]);
        assert_eq!(rules.weapon_mode(who()), 8);
        assert_eq!(rules.modifier(who(), ATTACK), 5.0);
        assert_eq!(rules.modifier(who(), DEFENSE), 5.0);
        // Back to one sword and a shield (mode 2): neither.
        rules
            .creatures
            .get_mut(&who())
            .unwrap()
            .inventory
            .unequip(1);
        wield(&mut rules, &[(0x403, 6, 1)]);
        assert_eq!(rules.weapon_mode(who()), 2);
        assert_eq!(rules.modifier(who(), ATTACK), 0.0);
    }

    #[test]
    fn a_two_handed_passive_applies_while_sheathed_and_is_omitted_from_saved_stats() {
        let mut rules = passive_rules();
        give(&mut rules, 90);
        wield(&mut rules, &[(0x411, 5, 0)]);
        assert_eq!(rules.weapon_mode(who()), 4);
        // The weapon mode is independent of combat and of the save writer.
        assert_eq!(rules.modifier(who(), ATTACK), 7.0);
        assert_eq!(rules.modifier_for_save(who(), ATTACK), 0.0);
        rules.creatures.get_mut(&who()).unwrap().combat_state = 1;
        assert_eq!(rules.modifier(who(), ATTACK), 7.0);
        assert_eq!(rules.modifier(who(), DEFENSE), 0.0);
        let mut rules = passive_rules();
        wield(&mut rules, &[(0x421, 19, 0)]);
        assert_eq!(rules.weapon_mode(who()), 0x10);
    }

    /// Pass 608: the conditional rows follow the draw state, not only the combat state. A two-handed weapon outside
    /// combat gives its row once the weapons are drawn (CommandUnsheatheWeapons) and loses it when they are put away.
    #[test]
    fn assigning_a_live_modifier_while_a_weapon_passive_is_active_preserves_its_saved_part() {
        let mut rules = passive_rules();
        give(&mut rules, 90);
        wield(&mut rules, &[(0x411, 5, 0)]);
        assert_eq!(rules.modifier(who(), ATTACK), 7.0);
        rules.set_modifier(who(), ATTACK, 11.0);
        let saved = rules.modifier_for_save(who(), ATTACK);
        assert_eq!(saved, 4.0);
        rules.restore_modifier(who(), ATTACK, saved);
        assert_eq!(rules.modifier(who(), ATTACK), 11.0);
        rules
            .creatures
            .get_mut(&who())
            .unwrap()
            .inventory
            .unequip(0);
        assert_eq!(rules.modifier(who(), ATTACK), 4.0);
    }
}
