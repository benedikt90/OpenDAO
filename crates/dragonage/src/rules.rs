//! The Dragon Age rules layer: stats from the rules tables, effects, items and combat.
//!
//! Nothing here exists in the C++ tree, so the design comes from the tables. Each part is a
//! submodule:
//!
//! - [`tables`]: the rules GDAs (properties, effects, classes, races, items, XP), read once.
//! - [`stats`]: a creature's base values, pools, effects and inventory, and how its property
//!   values are worked out.
//! - [`effects`]: active effects, with stacking, expiry and property modifiers.
//! - [`items`]: items, their decoded properties and the base-item equip slots. Inventories are in
//!   [`crate::inventory`].
//! - [`combat`]: the attack roll, mitigation, the attack action, damage and death.
//!
//! The rules state lives on the [`World`] (`World::rules`), keyed by object. Creature records are
//! loaded from their blueprint on first use, and a removed object's records are dropped.

pub mod combat;
pub mod crafting;
pub mod effects;
pub mod items;
#[cfg(test)]
mod passives_real;
pub mod scripted;
pub mod stats;
pub mod tables;

use crate::det::HashMap;
use aurora::resman::ResMan;
use nwscript::ObjectId;

use crate::world::{object_type, World};
use combat::Rng;
pub use combat::{Action, Hit};
use effects::{Applied, EffectSpec};
pub use stats::{
    CreatureRules, PROPERTY_BASE, PROPERTY_CURRENT, PROPERTY_MAX, PROPERTY_TOTAL, PROPERTY_VALUE,
};
pub use tables::Tables;

use crate::chargen::{POOL_ATTRIBUTES, POOL_SKILLS, POOL_SPECIALIZATION, POOL_TALENTS};

/// The points one level gives, as the reward code of the scripts (`addxp.ncs`, the body of
/// `sys_reward_h.RewardXPParty`) grants them when the level becomes due.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LevelPoints {
    /// Attribute points: 3 at every level.
    pub attributes: i32,
    /// A talent point when the level is a multiple of the class's `LevelsPerAbility`.
    pub talents: i32,
    /// A skill point when the level is a multiple of the class's `LevelsPerSkill`.
    pub skills: i32,
}

/// The points for reaching `level` with the `cla_data` row `class` (none for a creature without a
/// class row). A class with 0 in `LevelsPerAbility` or `LevelsPerSkill` gets none of that kind.
pub fn level_points(class: Option<&tables::ClassDef>, level: i32) -> LevelPoints {
    let every = |n: i32| n > 0 && level % n == 0;
    LevelPoints {
        attributes: 3,
        talents: class.is_some_and(|c| every(c.levels_per_ability)) as i32,
        skills: class.is_some_and(|c| every(c.levels_per_skill)) as i32,
    }
}

/// The rules state of a world.
pub struct Rules {
    pub(crate) tables: Tables,
    pub(crate) creatures: HashMap<ObjectId, CreatureRules>,
    pub(crate) items: HashMap<ObjectId, items::Item>,
    /// The inventories of objects that are not creatures (placeables and stores), made on first use.
    pub(crate) containers: HashMap<ObjectId, crate::inventory::Inventory>,
    /// The party backpack: the items no creature holds. See [`World::in_backpack`].
    pub(crate) backpack: crate::inventory::Inventory,
    /// The party's items acquired since the inventory last showed them, in the order they were acquired (the movie's
    /// `NewlyAcquired`; the save's `SAVEGAME_PARTY_NEW_ITEM_LIST`). See [`World::is_new_item`].
    pub(crate) new_items: Vec<ObjectId>,
    /// The last effect handle given out, over the whole game: each new effect takes the next one, on any creature (the
    /// real saves number their effect handles (16613) this way, 24 up, not per creature). A load raises it to the saved
    /// handles (`save_effects::restore_effects`).
    pub(crate) next_effect_handle: u64,
    /// The stores made by [`World::open_store`], by their store objects.
    pub(crate) stores: HashMap<ObjectId, crate::store::StoreDef>,
    pub(crate) store_visit: crate::store::StoreVisit,
    pub(crate) rng: Rng,
    /// The draws of the clip pick of an unscripted swing (`World::swing_state`): a stream of its own, as the engine's
    /// pick uses the C `rand()`, not the script's `RandomFloat`, so it moves none of the combat rolls.
    pub(crate) swing_rng: Rng,
    /// The last pick of each attacker (the index in its candidate list and the key), which the next pick of the same key
    /// avoids (exe `0xa3afe0`).
    pub(crate) swing_picks: HashMap<ObjectId, (usize, (i32, i32))>,
    /// The state of the combat the install's scripts run. See [`scripted`].
    pub scripted: scripted::State,
    /// The creatures whose mana or stamina ran out since the last tick (see [`Rules::set_current`]).
    pub(crate) depleted: Vec<ObjectId>,
}

impl Rules {
    /// Rules state with the tables read from `resources`. Missing tables leave it empty.
    pub fn new(resources: &ResMan) -> Rules {
        Rules::with_tables(Tables::load(resources))
    }

    fn with_tables(tables: Tables) -> Rules {
        Rules {
            tables,
            creatures: HashMap::default(),
            items: HashMap::default(),
            containers: HashMap::default(),
            backpack: Default::default(),
            new_items: Vec::new(),
            next_effect_handle: 0,
            stores: HashMap::default(),
            store_visit: Default::default(),
            rng: Rng::seeded(combat::DEFAULT_SEED),
            swing_rng: Rng::seeded(combat::DEFAULT_SEED ^ 0x0051_5749_4E47),
            swing_picks: HashMap::default(),
            scripted: Default::default(),
            depleted: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tests(tables: Tables) -> Rules {
        Rules::with_tables(tables)
    }

    /// The rules tables.
    pub fn tables(&self) -> &Tables {
        &self.tables
    }

    /// Replace the portrait background frames (`portraits.gda` `PortraitTint` by tag), for the tests.
    #[cfg(test)]
    pub(crate) fn set_portrait_tints_for_tests(&mut self, tints: &[(&str, i32)]) {
        self.tables.portrait_tints = tints
            .iter()
            .map(|&(tag, tint)| (tag.to_string(), tint))
            .collect();
    }

    /// Restart the combat RNG from `seed`. The same seed and the same calls give the same rolls.
    pub fn seed(&mut self, seed: u64) {
        self.rng = Rng::seeded(seed);
    }

    /// Drop the records kept for an object that has been removed from the world.
    pub(crate) fn forget(&mut self, id: ObjectId) {
        self.creatures.remove(&id);
        self.items.remove(&id);
        self.containers.remove(&id);
        self.stores.remove(&id);
        self.store_visit.forget(id);
        self.scripted.results.remove(&id);
        self.scripted.command_results.remove(&id);
        self.scripted.scripted_swings.remove(&id);
    }
}

impl World {
    /// Give the player character `id` the stats of class `class` (a `cla_data` row: 1 warrior,
    /// 2 mage, 3 rogue) at `level`. Character creation does this in the game; the port has no
    /// character creation in the play view yet.
    pub fn set_player_class(&mut self, id: ObjectId, class: i32, level: i32) {
        use tables::{CURRENT_CLASS, LEVEL};
        if self.ensure_creature(id) {
            self.rules.set_base(id, CURRENT_CLASS, class as f32);
            self.rules.set_base(id, LEVEL, level as f32);
        }
    }

    /// Make sure `id` has a creature record, loading its blueprint on first use. Returns false if
    /// the object is missing or not a creature.
    pub(crate) fn ensure_creature(&mut self, id: ObjectId) -> bool {
        self.ensure_creature_with_equipment(id, &[])
    }

    /// Apply a placed creature's authored equipment list when it overrides the blueprint.
    pub(crate) fn ensure_creature_with_equipment(
        &mut self,
        id: ObjectId,
        equipment: &[crate::creature::EquippedItem],
    ) -> bool {
        if self.rules.creatures.contains_key(&id) {
            return true;
        }
        let Some(object) = self.object(id) else {
            return false;
        };
        if object.object_type & object_type::CREATURE == 0 {
            return false;
        }
        let resref = object.resref.clone();
        let mut loaded = if resref.is_empty() {
            CreatureRules::default()
        } else {
            stats::load_blueprint(&self.resources, &resref).unwrap_or_default()
        };
        if !equipment.is_empty() {
            loaded.gear.retain(|item| item.slot.is_none());
            loaded.gear.extend(equipment.iter().map(|item| stats::BlueprintItem {
                slot: Some(item.slot),
                resref: item.template_resref.clone(),
                stack: 1,
                set_number: i32::try_from(item.set_number).ok(),
                droppable: item.droppable,
                stealable: item.stealable,
            }));
        }
        self.rules.creatures.insert(id, loaded);
        self.apply_package_class(id);
        self.make_gear(id);
        self.grant_listed_abilities(id);
        true
    }

    /// The abilities the blueprint lists are the creature's from the start: the engine's UTC loader (0x71f1f0 calls
    /// 0x71ecd0 for `SpellList`, `TalentList` and `SkillList`, each id through 0x71eac0 with -1) adds each id that
    /// has a row in the abilities sheet (`AbilityType` not 0) and that the creature does not have yet. The monsters
    /// hold their talents this way (the ogre's 90036 to 90066, the spider's, the golem's) and the casters their
    /// spell lists; the spawn script's `AddAbility` calls come after.
    fn grant_listed_abilities(&mut self, id: ObjectId) {
        let listed = match self.rules.creatures.get_mut(&id) {
            Some(creature) => std::mem::take(&mut creature.listed_abilities),
            None => return,
        };
        for ability in listed {
            let known = matches!(
                crate::script::funcs_m2da::ability_lookup(self, ability),
                crate::script::funcs_m2da::AbilityLookup::Type(kind) if kind != 0
            );
            if known {
                self.grant_ability(id, ability);
                if let Some(creature) = self.rules.creatures.get_mut(&id) {
                    creature.blueprint_abilities.push(ability);
                }
            }
        }
    }

    /// A creature's class is its package's `StartingClass` (`packages_base`, M2DA 163), not the blueprint's
    /// `CurrentClass` base. The 21 real saves hold it for every non-hero creature they store: 17,947 of 17,992
    /// records (the other 45 are the hero), against 12,574 for the blueprint's base. The Redcliffe undead has
    /// base 1 (Warrior) and package 2 (Monster - Tank, StartingClass 19), and the saves hold class 19 (Attack 60
    /// and Defense 40 from the class row, Health 125 + 5 per level); the genlock has base 1 and package 30
    /// (StartingClass 3, Rogue). `creature_core` resolves the class at spawn (0xDF32): with no class set it takes
    /// the package's, so the original starts a creature with class 0 and the script writes 19 (the property read
    /// `GetCreatureProperty(c, 27)` is 0 there). The port keeps the blueprint's base for a creature whose package
    /// names no class, and for the hero, whom the character creation sets.
    ///
    /// The hero is skipped (pass 418, the coordinator's question): every origin blueprint (`default_*.utc`) has package 1,
    /// whose `StartingClass` is 1 (Warrior), so a record of a Rogue or Mage hero made from its blueprint again
    /// (`set_creature_blueprint` drops the record) came back as a Warrior; before this the order of the calls
    /// (`set_player_class` right after the record is made) hid it.
    fn apply_package_class(&mut self, id: ObjectId) {
        if self.is_player_character(id) {
            return;
        }
        let Some(creature) = self.rules.creatures.get(&id) else {
            return;
        };
        if creature.package <= 0 {
            return;
        }
        let Some(&class) = self.rules.tables().package_classes.get(&creature.package) else {
            return;
        };
        self.rules.set_base(id, tables::CURRENT_CLASS, class as f32);
    }

    /// A companion's package names the ability it switches to at a level (`packages_base` `Switch1_Level`, `Switch1_Class`:
    /// Wynne's package 80 is level 5, 4025 Spirit Healer; Alistair 4021, Leliana 4015, Zevran 4014, Oghren 4016, Morrigan
    /// 4018 from level 0). No script gives it: the companion plot scripts only unlock the achievement, and none holds a
    /// 4014..4025 constant (pass 655, `ncs-dis`), while every joined companion of the 21 real saves holds it (Alistair from
    /// his level 5). So the port adds it where the companion joins and where its level rises. The exe's own step is not
    /// located (the column names are not in `DAOrigins.exe` as strings or hash constants); the timing is a guess.
    pub(crate) fn apply_package_switch(&mut self, id: ObjectId) {
        if self.is_player_character(id) || !self.ensure_creature(id) {
            return;
        }
        let package = self.rules.creatures.get(&id).map_or(0, |c| c.package);
        let Some(&(level, ability)) = self.rules.tables().package_switches.get(&package) else {
            return;
        };
        if self.rules.base(id, tables::LEVEL) as i32 >= level {
            self.grant_ability(id, ability);
        }
    }

    /// Make the items the blueprint of creature `id` gives it, carried or worn, as item objects in
    /// its inventory. An `Equip_ItemList` weapon whose `SetNumber` is 1 is the other weapon set's: it is stowed
    /// there (`stow_in_other_set`), as a save holds it (the Ran520 army elves' longsword, the Landsmeet's crossbows).
    /// Any other item the slot does not take stays carried, and so does a later entry for a slot that already holds
    /// a worn item: the first `Equip_ItemList` entry of a slot is worn (the Human Noble's longsword is worn).
    /// A stackable `ItemList` entry joins the stack the creature already carries ([`World::join_carried_stack`]).
    /// The main hand is equipped first, so a two-handed weapon there leaves the off hand empty whichever of the two the
    /// blueprint lists first (pass 472: the soldier's shield is carried beside his greatsword in the save).
    fn make_gear(&mut self, id: ObjectId) {
        let gear = match self.rules.creatures.get_mut(&id) {
            Some(creature) => std::mem::take(&mut creature.gear),
            None => return,
        };
        self.give_blueprint_gear(id, gear);
    }

    pub(crate) fn give_blueprint_gear(&mut self, id: ObjectId, gear: Vec<stats::BlueprintItem>) {
        let mut worn = Vec::new();
        for entry in gear {
            if entry.slot.is_none() && self.join_carried_stack(id, &entry.resref, entry.stack) {
                continue;
            }
            let Some(item) = self.create_item(id, &entry.resref, "", entry.stack) else {
                continue;
            };
            self.game
                .set_int(item, "ItemDroppable", i32::from(entry.droppable));
            if entry.stealable {
                self.game.set_int(item, "ItemStealable", 1);
            }
            let Some(slot) = entry.slot else {
                continue;
            };
            if entry.set_number == Some(1) && items::slot::WEAPON_SET.contains(&slot) {
                self.stow_in_other_set(id, item, slot);
                continue;
            }
            worn.push((slot, item));
        }
        // A stable sort: the main hand's entries first, the rest in the blueprint's order.
        worn.sort_by_key(|&(slot, _)| slot != items::slot::MAIN_HAND);
        for (slot, item) in worn {
            let taken = self
                .inventory_of(id)
                .is_some_and(|inventory| inventory.equipped.contains_key(&slot));
            let shield_beside_two_hander =
                slot == items::slot::OFF_HAND && self.wields_two_handed(id);
            if !taken && !shield_beside_two_hander {
                self.equip_carried_item(id, item, slot);
            }
        }
        // Supply the authored projectile in each ranged set after all explicitly
        // equipped ammunition has had the opportunity to claim its slot.
        self.restore_default_ammunition(id);
    }

    /// Add a carried blueprint entry of `resref` to a stack the creature already carries, when its base item stacks and
    /// the whole entry fits under the base item's maximum (the loader adds an item as `AddItem` does, into the stack).
    /// False when no stack takes it, and then the caller makes the item.
    fn join_carried_stack(&mut self, owner: ObjectId, resref: &str, stack: i32) -> bool {
        let Some(carried) = self
            .inventory_of(owner)
            .map(|inventory| inventory.carried.clone())
        else {
            return false;
        };
        for item in carried {
            let Some(record) = self.rules.items.get(&item) else {
                continue;
            };
            if !record.resref.eq_ignore_ascii_case(resref) {
                continue;
            }
            let max = self
                .rules
                .tables()
                .base_item(record.base_item)
                .map_or(1, |def| def.max_stack);
            let Some(current) = self.item_stack_of(item) else {
                continue;
            };
            if max > 1 && current + stack <= max {
                self.set_item_stack(item, current + stack);
                return true;
            }
        }
        false
    }

    /// Whether creature `owner` holds a main-hand item that fits the main hand only (a two-handed weapon).
    fn wields_two_handed(&self, owner: ObjectId) -> bool {
        self.inventory_of(owner)
            .and_then(|inventory| inventory.equipped.get(&items::slot::MAIN_HAND))
            .and_then(|item| self.rules.items.get(item))
            .and_then(|record| self.rules.tables().base_item(record.base_item))
            .is_some_and(|def| def.fits(items::slot::MAIN_HAND) && !def.fits(items::slot::OFF_HAND))
    }

    /// Give creature `id` `xp` experience points in total (its `Experience` base). This is the debug
    /// `play xp` op: the scripts' reward code writes the same property and runs the rest itself.
    /// Writing XP does not change `Level`: the level-up is pending first (see [`World::level_up_due`]).
    pub fn set_experience(&mut self, id: ObjectId, xp: f32) {
        if self.ensure_creature(id) {
            self.rules.set_base(id, tables::EXPERIENCE, xp.max(0.0));
            self.start_level_up_if_due(id);
        }
    }

    /// Whether creature `id` has the experience for its next level. The engine's check
    /// (`Chargen_CheckCanLevelUp` in `addxp.ncs`) compares `Experience` with the threshold of the
    /// current `Level` plus one, and refuses at the level cap (`GetMaxLevel`). The `Level` it reads is
    /// the old one: `Level` only rises when the level-up is finished ([`World::finish_level_up`]).
    pub fn level_up_due(&mut self, id: ObjectId) -> bool {
        if !self.ensure_creature(id) {
            return false;
        }
        let level = self.rules.base(id, tables::LEVEL) as i32;
        let xp = self.rules.base(id, tables::EXPERIENCE);
        let tables = self.rules.tables();
        level < tables.level_cap()
            && tables
                .xp_for_level_at(level + 1)
                .is_some_and(|need| xp >= need as f32)
    }

    /// When the next level is due, grant its points (once, while CanLevelUp is clear) and set
    /// CanLevelUp, as the scripts' reward code does (`SetCanLevelUp` after the grant).
    fn start_level_up_if_due(&mut self, id: ObjectId) {
        if !self.level_up_due(id) || self.game.int(id, "CanLevelUp") != 0 {
            return;
        }
        let next = self.rules.base(id, tables::LEVEL) as i32 + 1;
        self.grant_level_points(id, next);
        self.game.set_int(id, "CanLevelUp", 1);
        // ponytail: raised here, where the level becomes due; the exe's alert call is not traced
        self.push_party_alert(crate::alerts::ALERT_LEVEL_UP, 0, id);
        self.ui_message(id, 10);
        // PLAYER_LEVEL_UP (24) to `sys_chargen` with the creature as event object 0 (pass 751): the script's case opens the
        // level-up screen with `StartCharGen` in the explore mode, which the port leaves to its own screen (the request is
        // only logged). GUESSED moment: where the level becomes due, for the hero; the exe's sender was not traced.
        if self.hero() == Some(id) {
            let mut event =
                crate::events::Event::new(crate::events::EventType::PLAYER_LEVEL_UP, id, id);
            event.set_object(0, id);
            self.signal_event(event, Some("sys_chargen".to_string()));
        }
    }

    /// Grant the points of reaching `level` to creature `id`: attribute points (pool 34), talent points
    /// (36) and skill points (35) from its class, and the specialization point (38) for a hero. The
    /// rule is the reward code's (`addxp.ncs`, offsets 0x1675..0x186E); see [`level_points`].
    fn grant_level_points(&mut self, id: ObjectId, level: i32) {
        let class_id = self.rules.base(id, tables::CURRENT_CLASS) as i32;
        let class = self.rules.tables().class(class_id).cloned();
        let points = level_points(class.as_ref(), level);
        let add = |rules: &mut Rules, pool: i32, amount: i32| {
            if amount != 0 {
                let base = rules.base(id, pool);
                rules.set_base(id, pool, base + amount as f32);
            }
        };
        add(&mut self.rules, POOL_ATTRIBUTES, points.attributes);
        add(&mut self.rules, POOL_TALENTS, points.talents);
        add(&mut self.rules, POOL_SKILLS, points.skills);
        let spec = self.rules.tables().spec_points_at(level);
        if spec > 0 && self.hero() == Some(id) {
            let pool = self.rules.base(id, POOL_SPECIALIZATION);
            if (spec == 1 && pool == 0.0) || (spec == 2 && pool < 2.0) {
                add(&mut self.rules, POOL_SPECIALIZATION, 1);
            }
        }
    }

    /// Finish the level-up of creature `id` (the screen's `GUILevelUp.CharGenEnd`): while it is pending,
    /// its `Level` rises by one (health and the other per-level values follow it), and the next
    /// level-up starts if its experience already reaches that threshold. Clears CanLevelUp otherwise.
    /// The writer of `Level` is not identified in the engine (Q2 in the progression gap document); no
    /// script writes it, so it is the port's model of the engine's step.
    pub fn finish_level_up(&mut self, id: ObjectId) {
        if !self.ensure_creature(id) || self.game.int(id, "CanLevelUp") == 0 {
            return;
        }
        self.raise_level(id);
        if self.hero() == Some(id) {
            self.add_level_up_snapshot(id);
        }
        self.apply_package_switch(id);
        self.size_tactics_for_level(id);
        self.game.set_int(id, "CanLevelUp", 0);
        self.start_level_up_if_due(id);
    }

    /// Raise `Level` of `id` by one (not past the cap). A health or mana and stamina base that is SET (a blueprint's, or the
    /// one a save restored) grows by the class row's `HealthPerLevel` and `DepletableProgression` with it: a derived base
    /// grows by itself with the level (`Rules::derived_base`), but a set one stayed flat, so a companion or a loaded hero
    /// gained no health at a level-up (pass 690 sweep). The 21 real saves hold `base_health + HealthPerLevel * (level - 1)` at
    /// every level for every creature of the three classes (test `class_stats_real`), the value this keeps.
    fn raise_level(&mut self, id: ObjectId) {
        let level = self.rules.base(id, tables::LEVEL) as i32;
        if level >= self.rules.tables().level_cap() {
            return;
        }
        self.rules.set_base(id, tables::LEVEL, (level + 1) as f32);
        let class_id = self.rules.base(id, tables::CURRENT_CLASS) as i32;
        let Some(class) = self.rules.tables().class(class_id).cloned() else {
            return;
        };
        for (prop, step) in [
            (tables::HEALTH, class.health_per_level),
            (tables::MANA_STAMINA, class.depletable_progression),
        ] {
            let set = self
                .rules
                .creatures
                .get(&id)
                .and_then(|c| c.bases.get(&prop).copied());
            if let Some(base) = set {
                self.rules.set_base(id, prop, base + step);
            }
        }
    }

    /// The end of a level-up for `id`: `sys_chargen` event 59 in its level-up mode (integer 0 = 1, no quick start) sizes
    /// the creature's tactics list to the `exptable` Tactics column for its level plus 1, 2, 4 or 6 rows for the highest
    /// Combat Tactics rank it holds (`SetNumTactics`, 0x6BBC; the same rows as the 21 real saves hold, test
    /// `tactics_rows_follow_the_level_and_the_combat_tactics_rank`). That the engine sends event 59 at the screen's
    /// CharGenEnd is read from the script (its creation branch says "Setting default player character"), not seen in the
    /// exe. The event's own SetCanLevelUp is held off like the autolevel's.
    pub(crate) fn size_tactics_for_level(&mut self, id: ObjectId) {
        let busy = self.game.int(id, "AUTOLEVEL_BUSY");
        self.game.set_int(id, "AUTOLEVEL_BUSY", 1);
        self.chargen_event(id, crate::events::EventType::CHARGEN_END, &[1, 0]);
        self.game.set_int(id, "AUTOLEVEL_BUSY", busy);
    }

    /// The autolevel of companion `id` when its level is due (its `SetAutoLevelUp` is on and the reward code set
    /// CanLevelUp): event 56 of `sys_chargen` spends its points, then its Level rises by one. The engine's sender of
    /// event 56 is not in the scripts (none of the shipped scripts creates it), so the port runs it where the
    /// level becomes due (gaps/progression-and-quests.md G6; unverified against the engine). Guarded against
    /// re-entry, because event 56 sets CanLevelUp itself. Returns whether the level rose.
    pub fn autolevel_companion(&mut self, id: ObjectId) -> bool {
        if !self.level_up_due(id) || self.game.int(id, "AUTOLEVEL_BUSY") != 0 {
            return false;
        }
        self.game.set_int(id, "AUTOLEVEL_BUSY", 1);
        // The level's points are granted first (as for the hero), then event 56 spends them
        let level = self.rules.base(id, tables::LEVEL) as i32;
        self.grant_level_points(id, level + 1);
        self.spend_initial_points(id);
        self.chargen_event(id, crate::events::EventType::AUTOLEVEL, &[]);
        self.game.set_int(id, "AUTOLEVEL_BUSY", 0);
        self.raise_level(id);
        self.apply_package_switch(id);
        self.size_tactics_for_level(id);
        self.game.set_int(id, "CanLevelUp", 0);
        true
    }

    /// The effective value of property `prop` on `id`. Zero for a missing object.
    pub fn creature_property(&mut self, id: ObjectId, prop: i32, sub: i32) -> f32 {
        if !self.ensure_creature(id) {
            return 0.0;
        }
        self.rules.sub_value(id, prop, sub)
    }

    /// What a load added to each of `id`'s property modifiers so that the totals match the save's (16301): the part of
    /// the saved modifiers that the port's effects and items do not derive ([`Rules::restore_modifier`]). Empty when
    /// the port derives all of them. Sorted by property. An audit read for the saves tests.
    pub fn modifier_offsets(&self, id: ObjectId) -> Vec<(i32, f32)> {
        let mut out: Vec<_> = self.rules.modifier_offsets(id);
        out.sort_by_key(|(p, _)| *p);
        out
    }

    /// As [`World::creature_property`], but a read: a creature with no record is 0 and is not loaded. The loading
    /// makes gear items (new object ids), so a logging read must not use it (DAO_COMBAT_LOG changed the game that way).
    pub fn creature_property_read(&self, id: ObjectId, prop: i32, sub: i32) -> f32 {
        if !self.rules.creatures.contains_key(&id) {
            return 0.0;
        }
        self.rules.sub_value(id, prop, sub)
    }

    /// Create an item object from the blueprint `resref` with `tag` and `stack` items, carried by
    /// `owner` (a creature, placeable or store). Returns None if the owner is missing. The item
    /// takes the owner's area.
    pub(crate) fn create_item(
        &mut self,
        owner: ObjectId,
        resref: &str,
        tag: &str,
        stack: i32,
    ) -> Option<ObjectId> {
        let area = self.object(owner)?.area;
        let at = crate::spawn::Placement {
            area,
            ..Default::default()
        };
        let id = self.new_item(resref, tag, stack, at);
        self.give_item(owner, id);
        Some(id)
    }

    /// The multiplier on an instant heal: the `HealingModifier` of the game's difficulty (the
    /// `Difficulty` game key, Normal when unset, as the GameOptions default is). 1.0 when the
    /// difficulty table is missing. The gap document says effect_heal_h applies it ([data] only; the
    /// exe side is not read).
    pub(crate) fn healing_modifier(&self) -> f32 {
        let id = self.difficulty();
        self.rules
            .tables
            .difficulty(id)
            .map_or(1.0, |def| def.healing_modifier)
    }

    /// Give creature `target` the injury `injury` (a row of the `injuries` table): a permanent
    /// modify-property effect, as the injury rows describe (`Effect` 1012, property `Effect_Int1`,
    /// amount `Effect_Float1`). Returns false for a row that is missing or not a property effect (the
    /// `CUT` row's effect 2004 is not decoded). Which injury is picked is the scripts' choice
    /// (`sys_injury.DetermineInjury`, run by `player_core` on AFTER_DEATH). The scripts apply the row
    /// themselves through Engine_ApplyEffectOnObject (verified by a DAO_TRACE run of the hero's recovery), so
    /// the port does not call this; it stays for the unit tests and as the Rust form of the apply step, with the
    /// scripts' ability id (500000 + row) and creator (the injured creature), so the repair kits find it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn add_injury(&mut self, target: ObjectId, injury: i32) -> bool {
        let Some(def) = self.rules.tables.injuries.get(&injury).cloned() else {
            return false;
        };
        if def.effect != effects::MODIFY_PROPERTY {
            return false;
        }
        let mut spec = EffectSpec::new(
            effects::MODIFY_PROPERTY,
            effects::DurationType::Permanent,
            0.0,
            target,
        );
        spec.integers.insert(0, def.property);
        spec.floats.insert(0, def.amount);
        // The ability id the scripts apply it with (500000 + the row): the repair kits' `GetEffects` filter finds an
        // injury by it, and an injury stacks only with the same injury (`effects::stacks_with`). The creator is the
        // injured creature, as the scripts' own (the hero injures himself).
        spec.ability_id = 500_000 + injury;
        self.apply_effect(target, spec).0 != effects::Applied::Rejected
    }

    /// Apply `spec` to the creature `target`. An instant heal or damage is applied here, once.
    /// Returns what the effect set did with it, and the handle it was kept under, if any.
    pub(crate) fn apply_effect(
        &mut self,
        target: ObjectId,
        spec: EffectSpec,
    ) -> (Applied, Option<u64>) {
        if !self.ensure_creature(target) {
            return (Applied::Rejected, None);
        }
        let (kind, amount, creator) = (
            spec.kind,
            spec.floats.get(&0).copied().unwrap_or(0.0),
            spec.creator,
        );
        let visual = (spec.integers.get(&0).copied(), spec.seconds);
        let applied = match self.rules.creatures.get_mut(&target) {
            Some(creature) => creature.effects.apply_numbered(
                spec,
                &self.rules.tables,
                &mut self.rules.next_effect_handle,
            ),
            None => Applied::Rejected,
        };
        if applied != Applied::Rejected {
            self.ability_effect_visual(target, kind, visual.0, amount, visual.1);
        }
        match applied {
            Applied::Instant => {
                match kind {
                    // The creature's APPLY_EFFECT script has already applied a heal (`rules_core` for effect
                    // 1010 sets the health with HealingModifier and the maximum; the exe's native apply does not
                    // write health). The engine heals only when no script ran for the effect, or the heal would
                    // be given twice (pass 362).
                    effects::HEAL
                        if !self
                            .effect_script_runs(crate::events::EventType::APPLY_EFFECT, target) =>
                    {
                        let health = self.rules.current(target, tables::HEALTH)
                            + amount * self.healing_modifier();
                        stats::set_hp_cause("heal (instant effect)");
                        self.rules.set_current(target, tables::HEALTH, health);
                    }
                    // The same rule as the heal: `rules_core`'s APPLY_EFFECT takes the damage (its 1013 path scales
                    // the amount by the target's resistances, and the exe's native apply has no damage branch for
                    // 1013). The engine deals the raw amount only when no script ran for the effect. Pass 397: a
                    // drain life cast of 20.4 cost the hero 40.6 (the script's 20.19, then this 20.40).
                    effects::DAMAGE
                        if !self
                            .effect_script_runs(crate::events::EventType::APPLY_EFFECT, target) =>
                    {
                        self.damage_creature_of_type(
                            target,
                            amount,
                            creator,
                            visual.0.unwrap_or(0),
                        );
                    }
                    // The exe's knockback is a creature effect with a one-shot (effects.gda row 1057, `Animation` 273): the
                    // target plays it and acts again when it ends. Heavy impact (1032) has no animation row; the
                    // port plays the heavy hit reaction.
                    effects::KNOCKBACK => {
                        self.stagger(target, 273);
                        self.push_anim_event(crate::animation::AnimEvent::Knockback {
                            who: target,
                        });
                    }
                    // Evasion's reaction (1055, applied by `rules_core` after a dodge inside the talent's share): the
                    // target plays the evade reaction. Its `Animation` 181 is no `anim_base` row, so the port plays the
                    // combat tree's evade states (GUESSED).
                    combat::EVASION => {
                        self.push_anim_event(crate::animation::AnimEvent::Evade { who: target });
                    }
                    effects::HEAVY_IMPACT => {
                        self.push_anim_event(crate::animation::AnimEvent::Hurt {
                            who: target,
                            heavy: true,
                        });
                    }
                    _ => {}
                }
                (applied, None)
            }
            Applied::Kept(handle) => (applied, Some(handle)),
            Applied::Rejected => (applied, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use nwscript::ObjectId;

    use super::tables::{ARMOR, ATTACK, ATTRIBUTES, DEFENSE, HEALTH, MANA_STAMINA};
    use super::*;
    use crate::world::Object;

    /// Real data (pass 655): a companion's package names the specialization ability it switches to at a level
    /// (`packages_base` `Switch1_Level`/`Switch1_Class`; Wynne 80 is level 5, 4025 Spirit Healer). A fresh Wynne holds
    /// none; joined at level 10 she holds 4025, and a level-3 Wynne does not (below the switch level). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_companion_takes_its_packages_specialization_at_the_switch_level() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        let spec = |world: &mut World, resref: &str, level: f32| {
            let mut object = Object::new(object_type::CREATURE, resref);
            object.resref = resref.to_string();
            let id = world.insert(object);
            assert!(world.ensure_creature(id));
            world.rules.set_base(id, tables::LEVEL, level);
            assert!(!world.creature_ability_list(id).contains(&4025));
            world.join_party(id);
            world.creature_ability_list(id)
        };
        assert!(spec(&mut world, "gen00fl_wynne", 10.0).contains(&4025));
        assert!(!spec(&mut world, "gen00fl_wynne", 3.0).contains(&4025));
        // Alistair's package names 4021 (Templar), Morrigan's 4018 from level 0.
        assert!(spec(&mut world, "gen00fl_alistair", 5.0).contains(&4021));
        assert!(spec(&mut world, "gen00fl_morrigan", 1.0).contains(&4018));
    }

    /// Real data: the noble's `Equip_ItemList` lists a longsword and a short bow, both in slot 0. The longsword is
    /// worn; the bow has `SetNumber` 1, so it is the other weapon set's (`make_gear`). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_first_gear_entry_of_a_slot_is_worn_and_a_second_set_entry_is_stowed() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        let mut object = Object::new(object_type::CREATURE, "default_hm_noble");
        object.resref = "default_hm_noble".to_string();
        let hero = world.insert(object);
        assert!(world.ensure_creature(hero));

        let inventory = world.inventory_of(hero).expect("the hero's inventory");
        let worn = |slot: u32| {
            inventory
                .equipped
                .get(&slot)
                .map(|item| world.rules.items[item].resref.clone())
        };
        assert_eq!(worn(0).as_deref(), Some("gen_im_wep_mel_lsw_lsw"));
        assert_eq!(worn(1).as_deref(), Some("gen_im_arm_shd_sml_wdn"));
        let other_set = inventory
            .other_set
            .get(&0)
            .map(|item| world.rules.items[item].resref.clone());
        assert_eq!(other_set.as_deref(), Some("gen_im_wep_rng_sbw_sbw"));
    }

    /// No script runs for the heal (no APPLY_EFFECT script on the creature), so the engine heals it once, by the
    /// amount times the difficulty's modifier (Normal here: the unset key), capped by the maximum.
    #[test]
    fn an_unscripted_heal_is_applied_by_the_engine_once() {
        use super::effects::{DurationType, EffectSpec, HEAL};
        use super::tables::testing::table;
        let tables = Tables::from_source(|name| match name {
            "properties" => Some(table(
                "2DA V2.0\n\n  ID Stat Type Min Max\n 7 Health DEPLETABLE 1 9999\n",
            )),
            _ => None,
        });
        let mut world = crate::world::test_world();
        world.rules = Rules::for_tests(tables);
        let pc = world.create_fake_pc();
        world.rules.set_base(pc, HEALTH, 120.0);
        world.rules.set_current(pc, HEALTH, 40.0);
        let mut spec = EffectSpec::new(HEAL, DurationType::Instant, 0.0, pc);
        spec.floats.insert(0, 50.0);
        world.apply_effect(pc, spec);
        assert_eq!(world.rules.current(pc, HEALTH), 90.0);
    }

    /// Real data: the stats of companion blueprints from the install, derived from the class,
    /// race and the tables. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn companion_blueprints_give_plausible_stats() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        assert!(world.rules.tables().class(1).is_some(), "cla_data loads");

        // Spawn a creature from its blueprint, as a script's first use would load it.
        let spawn = |world: &mut World, resref: &str| -> ObjectId {
            let mut object = Object::new(object_type::CREATURE, resref);
            object.resref = resref.to_string();
            let id = world.insert(object);
            assert!(world.ensure_creature(id));
            id
        };

        // Alistair is a human warrior (class 1, race 3) at level 1 in the blueprint.
        let alistair = spawn(&mut world, "gen00fl_alistair");
        let rules = &world.rules;
        // The warrior base is 100; the maximum adds 5 for each point of Constitution above 10 (pass 128, the exe's
        // maximum 0x79c760 and bonus 0x79c5b0, EngineLink 6): Constitution 13 gives 15.
        assert_eq!(
            rules.value(alistair, HEALTH),
            115.0,
            "warrior base health with the Constitution bonus"
        );
        assert_eq!(rules.base(alistair, ATTACK), 60.0, "warrior base attack");
        // Human warrior Strength 15 and Dexterity 14 add 4.5 attack and 4 defense.
        assert_eq!(rules.value(alistair, ATTRIBUTES[1]), 14.0);
        assert_eq!(rules.value(alistair, ATTACK), 64.5, "total attack");
        // The warrior base is 45; his blueprint's kite shield adds its itemstats Defense 4.0 (CreatureProp 10, pass 384).
        assert_eq!(
            rules.value(alistair, DEFENSE),
            53.0,
            "warrior base defense, Dexterity and the shield"
        );
        // His blueprint wears a shield, boots and gloves: their armour counts (the exact value is
        // the itemstats sum, not checked against the engine).
        assert!(
            rules.value(alistair, ARMOR) > 0.0,
            "the blueprint's worn armour counts toward Armor"
        );
        // Strength 10 + human 1 + warrior 4; Constitution 10 + warrior 3.
        assert_eq!(rules.value(alistair, ATTRIBUTES[0]), 15.0);
        assert_eq!(rules.value(alistair, ATTRIBUTES[5]), 13.0);
        assert_eq!(
            rules.current(alistair, HEALTH),
            115.0,
            "a fresh creature is at full health"
        );

        // Every creature with a class has plausible values: health and stamina within the
        // ranges the class table allows, and attribute scores in a sane band.
        let mut checked = 0;
        for resref in [
            "gen00fl_leliana",
            "gen00fl_morrigan",
            "gen00fl_oghren",
            "gen00fl_sten",
        ] {
            let id = spawn(&mut world, resref);
            let rules = &world.rules;
            let Some(class) = rules
                .creatures
                .get(&id)
                .and_then(|c| c.bases.get(&tables::CURRENT_CLASS).copied())
            else {
                continue;
            };
            let label = rules.tables().class(class as i32).map(|c| c.label.clone());
            eprintln!("{resref}: class {class} ({label:?})");
            // An advanced class (BaseHealth 0) gets its health from its base class, which the
            // blueprint does not record here (NOTES.md). Those are reported, not asserted.
            if rules
                .tables()
                .class(class as i32)
                .is_none_or(|c| c.base_health == 0.0)
            {
                continue;
            }
            assert!(class > 0.0, "{resref} has a class");
            let health = rules.value(id, HEALTH);
            assert!((50.0..=500.0).contains(&health), "{resref} health {health}");
            let mana = rules.value(id, MANA_STAMINA);
            assert!((0.0..=500.0).contains(&mana), "{resref} stamina {mana}");
            for &attr in &ATTRIBUTES {
                let score = rules.value(id, attr);
                assert!(
                    (5.0..=40.0).contains(&score),
                    "{resref} attribute {attr} = {score}"
                );
            }
            checked += 1;
        }
        eprintln!("checked {checked} other companions with a class");
    }
}
