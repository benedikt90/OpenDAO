//! The quickbar of a party member: which ability sits in each slot, its icon and cooldown, and
//! using one. The HUD (`hud_backend`) shows it, the number keys and clicks use it.
//!
//! Verified from the install:
//! - A slot holds an ability id: `rules_core` calls `SetQuickslot(creature, slot, ability, "")`
//!   with an ability id of the creature as the third argument (`Abi5 = ...` in its debug text,
//!   0xF3C5), and `-1` as the slot means the first free one. The id is a row of `abi_base`, whose
//!   `Icon` column names the picture (`tlt_ico_shield_bash`), `TargetType` the targets (bits of
//!   `targettype.gda`: 1 self, 2 friendly, 4 hostile, 8 placeable, 32 ground), `UseType` how it is
//!   used (`abilityusetype.gda`: 2 toggle, 3 passive, 4 activated) and `Cooldown` its seconds.
//! - Using a slot is the `CommandUseAbility` command: its COMMAND_PENDING goes through
//!   `ability_core` (see [`crate::abilities`]), which refuses with a result when the creature lacks
//!   the mana or stamina or the target is wrong.
//!
//! Not found in the install (so a stand-in): the default quickbar of a new character. The engine
//! fills it natively (`qbar.gda` only backs the debug console's `qbar preset`), so a member with no
//! slots set by scripts gets its abilities if it has any, else the preset of its name or the
//! player preset, keeping what its class can use.

use nwscript::ObjectId;

use crate::abilities::AbilityUse;
use crate::actions::{new_command, Body, CommandType};
use crate::facing::Vec3;
use crate::rules::tables::{CURRENT_CLASS, HEALTH};
use crate::world::World;

/// Capacity of a character's quickbar (0x71f230 accepts indices below 50).
pub const QUICK_SLOTS: i32 = 50;

/// The targets of `targettype.gda`.
pub const TARGET_SELF: i32 = 1;
pub const TARGET_FRIENDLY: i32 = 2;
pub const TARGET_HOSTILE: i32 = 4;
pub const TARGET_GROUND: i32 = 32;

/// `abilityusetype.gda`.
pub const USE_TOGGLE: i32 = 2;
pub const USE_PASSIVE: i32 = 3;

/// An ability in a slot, as the HUD shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct QuickAbility {
    pub ability: i32,
    /// The `Icon` column: the picture's name.
    pub icon: String,
    pub name_ref: i32,
    /// The tooltip template's string (`ToolTipStrRef`) and the description's (`DescStrRef`): the slot's tooltip
    /// (`GenerateTooltipText`) is made of them, and shows "undefined" without the template.
    pub tooltip_ref: i32,
    pub desc_ref: i32,
    pub ability_type: i32,
    /// The mana or stamina cost, and the upkeep a sustained ability holds.
    pub cost: f32,
    pub upkeep: f32,
    pub target_type: i32,
    pub use_type: i32,
    /// The cooldown in seconds, and what is left of it.
    pub cooldown: f32,
    pub left: f32,
    /// A toggled ability that is on.
    pub active: bool,
    /// The slot's error state (`.IsError`, the movie's `Disabled_mc`) with its talk-table reason (`.Error`, 0 for none), or
    /// None. See [`World::ability_state`].
    pub error: Option<u32>,
    /// The slot's warning state (`.IsWarning`, the movie's `PrerequisiteRequired_mc`) with its reason (`.Warning`, 0 for none).
    pub warning: Option<u32>,
}

/// An item in a quickslot (pass 448): a potion or a poultice on the bar, by its template. The slot keeps the item's ability
/// in `quickslots`, and [`QuickItem`] carries the picture, the carried count and the ability's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuickItemRef {
    /// The item's template (its resref, as the save names it).
    pub resref: String,
    /// The template's picture (its blueprint's `Icon`), empty when the install has no blueprint.
    pub icon: String,
}

/// An item in a quickslot, as the HUD shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct QuickItem {
    pub resref: String,
    pub icon: String,
    /// The stack the party carries of the template, 0 once none is left (the slot stays on the bar).
    pub count: i32,
    /// The ability the item runs, shown as an ability slot shows it (its cooldown and state).
    pub ability: QuickAbility,
}

/// What a quickslot holds: an ability, or an item (see [`QuickItem`]).
#[derive(Debug, Clone, PartialEq)]
pub enum QuickEntry {
    Ability(QuickAbility),
    Item(QuickItem),
}

/// A quickslot as the save holds it (pass 447): the slot (0-based), the ability, and the item's template when the slot
/// holds an item (empty for an ability).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSlot {
    pub slot: i32,
    pub ability: i32,
    pub item: String,
}

/// Why an ability was not used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NoMember,
    Empty,
    Cooldown,
    NeedsTarget,
    /// An effect's lock mask forbids it (`0x71ce90`: `(4 << kind | 0x80) & mask`, see `rules::effects::LOCK_INPUT`).
    Locked,
}

impl Refusal {
    /// The string table entry the game shows over the creature for a refused use: `Cannot use ability`
    /// (strref 376627, the text the ability scripts give a refused use). A target choice shows none: the
    /// cursor takes the target instead.
    pub fn text_ref(self) -> Option<u32> {
        match self {
            Refusal::NeedsTarget => None,
            Refusal::NoMember | Refusal::Empty | Refusal::Cooldown | Refusal::Locked => {
                Some(376627)
            }
        }
    }
}

impl World {
    /// The text the game shows for a refused use (see [`Refusal::text_ref`]), when the install has it.
    pub fn refusal_text(&self, why: Refusal) -> Option<String> {
        let strref = why.text_ref()?;
        crate::hud_backend::talk_text(&self.resources, strref)
    }

    /// A cell of the ability sheet as text.
    pub(crate) fn ability_text(&mut self, ability: i32, column: &str) -> String {
        let rm = self.resources.clone();
        let Some(table) = self.script.twodas.merged(&rm, "abi_") else {
            return String::new();
        };
        table
            .find_row("ID", &ability.to_string())
            .map(|row| row.string(column).to_owned())
            .unwrap_or_default()
    }

    /// Whether an ability belongs on a quickbar: it exists, is not passive and not hidden.
    fn quickable(&mut self, ability: i32) -> bool {
        if ability <= 0 {
            return false;
        }
        let icon = self.ability_text(ability, "Icon");
        if icon.is_empty() || icon == "hidden" || icon == "****" {
            return false;
        }
        let use_type = self.ability_row(ability, "UseType") as i32;
        use_type != USE_PASSIVE && use_type != 0
    }

    /// A row of `qbar.gda` by label: its slot abilities, in order.
    fn qbar_preset(&mut self, label: &str) -> Vec<i32> {
        let rm = self.resources.clone();
        let Some(table) = self.script.twodas.merged(&rm, "qbar") else {
            return Vec::new();
        };
        let Some(row) = (0..table.row_count())
            .filter_map(|i| table.row(i))
            .find(|r| r.string("Label").eq_ignore_ascii_case(label))
        else {
            return Vec::new();
        };
        (0..8)
            .map(|i| row.int(&format!("Slot{i}") as &str))
            .collect()
    }

    /// The abilities a new quickbar for `who` gets (see the module notes).
    fn default_quickbar(&mut self, who: ObjectId) -> Vec<i32> {
        let own: Vec<i32> = self
            .rules
            .creatures
            .get(&who)
            .map(|c| c.abilities.clone())
            .unwrap_or_default();
        let mut abilities: Vec<i32> = own.into_iter().filter(|&a| self.quickable(a)).collect();
        if abilities.is_empty() {
            let tag = self.object(who).map(|o| o.tag.clone()).unwrap_or_default();
            let name = tag.rsplit('_').next().unwrap_or("").to_owned();
            abilities = self.qbar_preset(&name);
            if abilities.is_empty() {
                abilities = self.qbar_preset("player");
            }
            // Keep what the class can use: spells for a caster, talents for the others
            let mana = self
                .rules
                .creatures
                .get(&who)
                .and_then(|c| c.bases.get(&CURRENT_CLASS))
                .and_then(|&class| self.rules.tables().class(class as i32))
                .is_some_and(|c| c.uses_mana);
            abilities.retain(|&a| {
                let spell = self.ability_row(a, "AbilityType") as i32 == crate::chargen::ABILITY_SPELL;
                self.quickable(a) && spell == mana
            });
        }
        abilities
    }

    /// Creation can rebuild the ability list on an existing character object. Drop shortcuts
    /// left by the previous build so the final bar reflects the abilities the hero holds.
    pub(crate) fn prune_creation_shortcuts(&mut self, who: ObjectId) {
        let owned = self.creature_ability_list(who);
        let game = &mut self.game;
        game.quickslots.retain(|key, ability| {
            key.0 != who || *ability == 0 || owned.contains(ability) || game.quick_items.contains_key(key)
        });
    }

    /// Put `ability` in quickslot `slot` (0-based) of `who`, as the player's drag from the spells or talents
    /// screen does (what `SetQuickslot` stores). Zero empties the slot.
    pub fn set_quickslot(&mut self, who: ObjectId, slot: i32, ability: i32) {
        // DAOrigins.exe 0x71f230 reads UseType (hash 0xacefc4c2) and rejects passive
        // abilities before changing either an explicit slot or an automatic assignment.
        if !(0..QUICK_SLOTS).contains(&slot)
            || ability != 0 && self.ability_row(ability, "UseType") as i32 == USE_PASSIVE
        {
            return;
        }
        self.write_quickslot(who, slot, ability);
    }

    /// Put the item template `resref` in quickslot `slot` (0-based) of `who`, as the player's drag of a potion from the
    /// inventory does: the slot keeps the item's `ability` and the template's picture (see [`QuickItemRef`]). Refused for an
    /// ability that is passive, as [`World::set_quickslot`] refuses it.
    pub fn set_quick_item(&mut self, who: ObjectId, slot: i32, ability: i32, resref: &str) {
        if !(0..QUICK_SLOTS).contains(&slot)
            || ability == 0
            || self.ability_row(ability, "UseType") as i32 == USE_PASSIVE
        {
            return;
        }
        self.write_quickslot(who, slot, ability);
        // The tutorial's last step waits for an item on the quickbar (pass 749)
        self.training_event(crate::events::EventType::TRAINING_QBAR_ITEM_EQUIPPED);
        let icon = self.item_icon(resref);
        self.game.quick_items.insert(
            (who, slot),
            QuickItemRef {
                resref: resref.to_string(),
                icon,
            },
        );
    }

    /// [`World::set_quick_item`] for the item the GUI names by `tag` (`DraggableItem` sends the item's `Tag`, and the
    /// quickbar's own items their template): the party's item whose tag or template is `tag` gives the template.
    /// False when the party carries no such item.
    pub fn set_quick_item_by_tag(
        &mut self,
        who: ObjectId,
        slot: i32,
        ability: i32,
        tag: &str,
    ) -> bool {
        let found = self.party_pool().into_iter().find_map(|id| {
            let record = self.rules.items.get(&id)?;
            (record.tag.eq_ignore_ascii_case(tag) || record.resref.eq_ignore_ascii_case(tag))
                .then(|| record.resref.clone())
        });
        match found {
            Some(resref) => {
                self.set_quick_item(who, slot, ability, &resref);
                true
            }
            None => false,
        }
    }

    /// Write slot `slot` of `who` as an ability (zero empties it). An item in the slot is gone: a slot holds one thing.
    fn write_quickslot(&mut self, who: ObjectId, slot: i32, ability: i32) {
        self.game.quick_items.remove(&(who, slot));
        self.game.quickslots.insert((who, slot), ability);
    }

    /// Creation scripts request slot -1. The original checks for a duplicate first
    /// (0x62aca0), then scans forward from 9 for a skill or 0 otherwise (0x62ad80).
    pub fn place_quickslot(&mut self, who: ObjectId, slot: i32, ability: i32) {
        self.place_tagged_quickslot(who, slot, ability, "");
    }

    pub(crate) fn place_tagged_quickslot(
        &mut self,
        who: ObjectId,
        slot: i32,
        ability: i32,
        tag: &str,
    ) {
        let slot = if slot == -1 {
            if ability == 0
                || self.game.quickslots.iter().any(|(&key, &id)| {
                    key.0 == who
                        && id == ability
                        && (tag.is_empty()
                            || self
                                .game
                                .quick_items
                                .get(&key)
                                .is_some_and(|entry| entry.resref.eq_ignore_ascii_case(tag)))
                })
            {
                return;
            }
            let first = if self.ability_row(ability, "AbilityType") as i32 == 3 {
                9
            } else {
                0
            };
            let Some(free) = (first..QUICK_SLOTS)
                .find(|&k| self.game.quickslots.get(&(who, k)).copied().unwrap_or(0) == 0)
            else {
                return;
            };
            free
        } else {
            slot
        };
        if tag.is_empty() || ability == 0 {
            self.set_quickslot(who, slot, ability);
        } else {
            self.set_quick_item(who, slot, ability, tag);
        }
    }

    /// Put a loaded member's quickbar back (pass 447, items in pass 448): `slots` are the save's `Quickslots` entries.
    /// Every slot of the bar is set, the ones the save does not name to 0 (empty), so the member keeps the bar the save
    /// held and [`World::quickbar_entries`] does not build a default one over it. An item entry keeps its ability in the
    /// slot, and its template and picture on the item side.
    pub fn restore_quickbar(&mut self, who: ObjectId, slots: &[SavedSlot]) {
        self.game.quickslots.retain(|&(id, _), _| id != who);
        self.game.quick_items.retain(|&(id, _), _| id != who);
        for slot in 0..QUICK_SLOTS {
            self.game.quickslots.insert((who, slot), 0);
        }
        for saved in slots {
            if !(0..QUICK_SLOTS).contains(&saved.slot) {
                continue;
            }
            if saved.ability > 0 {
                self.game
                    .quickslots
                    .insert((who, saved.slot), saved.ability);
            }
            if !saved.item.is_empty() {
                let icon = self.item_icon(&saved.item);
                let item = QuickItemRef {
                    resref: saved.item.clone(),
                    icon,
                };
                self.game.quick_items.insert((who, saved.slot), item);
            }
        }
    }

    /// The picture of an item template: its blueprint's `Icon`, empty when the install has none.
    fn item_icon(&self, resref: &str) -> String {
        self.blueprint(resref, "uti", b"UTI ")
            .and_then(|gff| gff.top().get_string("Icon").ok().flatten())
            .unwrap_or_default()
    }

    /// The first of the party's items of the template `resref`: the quickslot's source item (`.SourceItem`).
    pub fn carried_item_of(&self, resref: &str) -> Option<ObjectId> {
        self.party_pool().into_iter().find(|id| {
            self.rules
                .items
                .get(id)
                .is_some_and(|r| r.resref.eq_ignore_ascii_case(resref))
        })
    }

    /// The stack the party carries of the item template `resref` (the backpack and the members' carried items), summed
    /// over its items. Zero when none is left.
    fn carried_count(&self, resref: &str) -> i32 {
        self.party_pool()
            .into_iter()
            .filter(|id| {
                self.rules
                    .items
                    .get(id)
                    .is_some_and(|r| r.resref.eq_ignore_ascii_case(resref))
            })
            .map(|id| self.creation.items.get(&id).map_or(1, |i| i.stack))
            .sum()
    }

    /// Use the item in quickslot `slot` (0-based) of `who`: one of the party's items of the slot's template is used as
    /// [`World::use_item`] uses it, on `who`. Refused when the slot holds no item or the party carries none of it.
    pub fn use_quick_item(&mut self, who: ObjectId, slot: i32) -> Result<ObjectId, String> {
        let Some(entry) = self.game.quick_items.get(&(who, slot)).cloned() else {
            return Err("the slot holds no item".into());
        };
        let item = self
            .party_pool()
            .into_iter()
            .find(|id| {
                self.rules
                    .items
                    .get(id)
                    .is_some_and(|r| r.resref.eq_ignore_ascii_case(&entry.resref))
            })
            .ok_or_else(|| format!("no {} carried", entry.resref))?;
        self.use_item(who, item)
    }

    /// The abilities of `who`'s quickslots, by slot. A member with none set gets its default
    /// quickbar, kept from then on so scripts' `SetQuickslot` edits it.
    pub fn quickbar(&mut self, who: ObjectId) -> Vec<Option<QuickAbility>> {
        self.quickbar_entries(who)
            .into_iter()
            .map(|slot| match slot {
                Some(QuickEntry::Ability(a)) => Some(a),
                _ => None,
            })
            .collect()
    }

    /// The entries of `who`'s quickslots, by slot: an ability, an item (pass 448), or empty. A member with none set gets
    /// its default quickbar, kept from then on so scripts' `SetQuickslot` edits it.
    pub fn quickbar_entries(&mut self, who: ObjectId) -> Vec<Option<QuickEntry>> {
        let any = (0..QUICK_SLOTS).any(|slot| self.game.quickslots.contains_key(&(who, slot)));
        if !any {
            for (slot, ability) in self.default_quickbar(who).into_iter().enumerate() {
                self.game.quickslots.insert((who, slot as i32), ability);
            }
        }
        (0..QUICK_SLOTS)
            .map(|slot| {
                let ability = self.game.quickslots.get(&(who, slot)).copied().unwrap_or(0);
                if let Some(item) = self.game.quick_items.get(&(who, slot)).cloned() {
                    return Some(QuickEntry::Item(QuickItem {
                        count: self.carried_count(&item.resref),
                        ability: self.quick_ability(who, ability),
                        resref: item.resref,
                        icon: item.icon,
                    }));
                }
                if ability <= 0 {
                    return None;
                }
                Some(QuickEntry::Ability(self.quick_ability(who, ability)))
            })
            .collect()
    }

    /// An ability as a quickslot shows it: its picture, costs, cooldown (what is left of it for `who`) and state.
    fn quick_ability(&mut self, who: ObjectId, ability: i32) -> QuickAbility {
        let now = self.now();
        let cooldown = self.ability_row(ability, "Cooldown");
        let left = self.ai.longest_cooldown(who, ability, now);
        let (error, warning) = self.ability_state(who, ability);
        QuickAbility {
            ability,
            icon: self.ability_text(ability, "Icon"),
            name_ref: self.ability_row(ability, "NameStrRef") as i32,
            tooltip_ref: self.ability_row(ability, "ToolTipStrRef") as i32,
            desc_ref: self.ability_row(ability, "DescStrRef") as i32,
            ability_type: self.ability_row(ability, "AbilityType") as i32,
            cost: self.ability_row(ability, "Cost"),
            upkeep: self.ability_row(ability, "CostUpkeep"),
            target_type: self.ability_row(ability, "TargetType") as i32,
            use_type: self.ability_row(ability, "UseType") as i32,
            cooldown,
            left,
            active: self.ai.is_modal(who, ability),
            error,
            warning,
        }
    }

    /// The error and warning marks of a quickslot's ability for `who` (the exe's slot token class, 0x75a230, holds `IsError`
    /// and `IsWarning`; the movie's `GetErrorWarningReason` shows the `.Error` / `.Warning` talk-table string in the tooltip).
    /// Error (the icon is greyed): `who` is held by a disabling effect (223888 "Disabled by effects"), or its pool is short
    /// of the cost (376267 "Insufficient mana" for a class that uses mana, else 376268 "Insufficient stamina": the exe's own
    /// pre-check at 0x71ce90 compares `Cost * (1 + property 41 * 0.01)` with the current pool, see the pass 656 test in
    /// `abilities.rs`; a toggle that is already on is not charged again). Warning (the prerequisite mark): GUESSED, an ability
    /// that needs a hostile target in combat with none in perception, or one whose `Range` is shorter than the distance to the
    /// current enemy; no reason text. A running cooldown is not an error: the slot's pie shows it.
    pub fn ability_state(&mut self, who: ObjectId, ability: i32) -> (Option<u32>, Option<u32>) {
        if self.is_disabled(who) {
            return (Some(223888), None);
        }
        let cost = self.ability_row(ability, "Cost");
        let active = self.ai.is_modal(who, ability);
        if cost > 0.0 && !active {
            let charged = cost * (1.0 + self.rules.value(who, 41) * 0.01);
            if self.rules.current(who, crate::rules::tables::MANA_STAMINA) < charged {
                let mana = self
                    .rules
                    .creatures
                    .get(&who)
                    .and_then(|c| c.bases.get(&CURRENT_CLASS))
                    .and_then(|&class| self.rules.tables().class(class as i32))
                    .is_some_and(|c| c.uses_mana);
                return (Some(if mana { 376267 } else { 376268 }), None);
            }
        }
        if self.in_combat_mode() && self.ability_wants_enemy(ability) {
            let range = self.ability_reach(ability);
            let enemy = self.current_enemy(who);
            let far = enemy.is_some_and(|e| {
                let (Some(me), Some(them)) = (
                    self.object(who).map(|o| o.position),
                    self.object(e).map(|o| o.position),
                ) else {
                    return false;
                };
                range > 0.0 && (me[0] - them[0]).hypot(me[1] - them[1]) > range
            });
            if enemy.is_none() || far {
                return (None, Some(0));
            }
        }
        (None, None)
    }

    /// Whether `ability` is aimed at an enemy (its `TargetType` has the hostile bit and is not
    /// also a self ability).
    pub fn ability_wants_enemy(&mut self, ability: i32) -> bool {
        let kinds = self.ability_row(ability, "TargetType") as i32;
        kinds & TARGET_HOSTILE != 0 && kinds & TARGET_SELF == 0
    }

    /// The creature `who` is attacking, or failing that the nearest hostile it perceives.
    pub fn current_enemy(&mut self, who: ObjectId) -> Option<ObjectId> {
        for command in self.command_queue(who) {
            if let Body::Attack { target } = command.borrow().body {
                if self.creature_can_be_targeted(target) && self.is_hostile_to(who, target) {
                    return Some(target);
                }
            }
        }
        let me = self.object(who)?.position;
        let mut best: Option<(f32, ObjectId)> = None;
        for other in self.ai.perceived_by(who) {
            let Some(pos) = self.object(other).map(|o| o.position) else {
                continue;
            };
            if !self.creature_can_be_targeted(other) || !self.is_hostile_to(who, other) {
                continue;
            }
            let d = (pos[0] - me[0]).hypot(pos[1] - me[1]);
            if best.is_none_or(|(b, _)| d < b) {
                best = Some((d, other));
            }
        }
        best.map(|(_, id)| id)
    }

    /// The party member with the least health relative to its maximum.
    fn most_hurt_member(&mut self) -> Option<ObjectId> {
        let mut best: Option<(f32, ObjectId)> = None;
        for id in self.party_members() {
            if self.is_dead(id) {
                continue;
            }
            let max = self.rules.value(id, HEALTH).max(1.0);
            let fraction = self.rules.current(id, HEALTH) / max;
            if best.is_none_or(|(b, _)| fraction < b) {
                best = Some((fraction, id));
            }
        }
        best.map(|(_, id)| id)
    }

    /// Whether `who` has `ability` in its ability list (the granted talents, spells and skills, see
    /// `creature_ability_list`). The `play ability` harness casts only what its lead knows (`ops.rs`).
    pub fn knows_ability(&mut self, who: ObjectId, ability: i32) -> bool {
        self.creature_ability_list(who).contains(&ability)
    }

    /// The authored TargetType bitmask used by cursor preview and click confirmation.
    pub fn ability_target_types(&mut self, ability: i32) -> i32 {
        self.ability_row(ability, "TargetType") as i32
    }

    /// Whether `ability` can be aimed at the ground (its `TargetType` has the ground bit). Glyph of Warding's row
    /// has every bit, so this alone does not say the ability is ground-only.
    pub fn ability_wants_ground(&mut self, ability: i32) -> bool {
        self.ability_target_types(ability) & TARGET_GROUND != 0
    }

    /// The refusals every use makes before its target is chosen: a party member that is alive, a real ability, not
    /// on its cooldown.
    fn check_ability_use(&mut self, who: ObjectId, ability: i32) -> Result<(), Refusal> {
        if !self.party_members().contains(&who) || self.is_dead(who) {
            return Err(Refusal::NoMember);
        }
        if ability <= 0 {
            return Err(Refusal::Empty);
        }
        // The player's ability pre-check (exe 0x71ce90) refuses a kind the lock mask forbids before it tests the cost;
        // the kind is the ability's `AbilityType` (GUESSED: the exe's kind index n is taken to be that column).
        let kind = (self.ability_row(ability, "AbilityType") as u32).min(7);
        if self.lock_mask(who)
            & ((4 << kind)
                | crate::rules::effects::LOCK_INPUT
                | crate::rules::effects::LOCK_QUICKBAR)
            != 0
        {
            return Err(Refusal::Locked);
        }
        let now = self.now();
        if self.ai.cooldown_running(who, ability, now) {
            return Err(Refusal::Cooldown);
        }
        Ok(())
    }

    /// Use `ability` as `who` on the ground at `position`: the `CommandUseAbility` command with its location and no
    /// creature. The caster approaches if needed to reach spell range, and the scripts read the place from
    /// the event (`ability_step`, `GetEventLocation`). The player's ground click and `play ability ID x,y` both come here.
    pub fn use_ability_at(
        &mut self,
        who: ObjectId,
        ability: i32,
        position: Vec3,
    ) -> Result<(), Refusal> {
        self.check_ability_use(who, ability)?;
        let usage = AbilityUse {
            ability,
            target: ObjectId::INVALID,
            location: Some(position),
        };
        let command = new_command(CommandType::UseAbility, Body::Ability(usage));
        self.add_player_ability_command(who, &command);
        Ok(())
    }

    /// Use `ability` as `who`: the `CommandUseAbility` command goes to the front of its queue. The
    /// target is `clicked` if given, else (stand-in for the game's targeting) what the ability's
    /// `TargetType` suggests: itself, the most hurt friend, or the current or nearest enemy.
    pub fn use_ability_command(
        &mut self,
        who: ObjectId,
        ability: i32,
        clicked: Option<ObjectId>,
    ) -> Result<ObjectId, Refusal> {
        self.queue_targeted_ability(who, ability, clicked, ObjectId::INVALID)
    }

    /// The source item occupies command object slot 1 through pending, cast, and impact.
    pub(crate) fn queue_targeted_ability(
        &mut self,
        who: ObjectId,
        ability: i32,
        clicked: Option<ObjectId>,
        item: ObjectId,
    ) -> Result<ObjectId, Refusal> {
        self.check_ability_use(who, ability)?;
        let kinds = self.ability_row(ability, "TargetType") as i32;
        let use_type = self.ability_row(ability, "UseType") as i32;
        let target = match clicked {
            Some(t) => Some(t),
            None if kinds & !TARGET_SELF == 0 || use_type == USE_TOGGLE => Some(who),
            None if kinds & TARGET_HOSTILE != 0 => self.current_enemy(who),
            None if kinds & TARGET_FRIENDLY != 0 => self.most_hurt_member(),
            None => None,
        };
        let Some(target) = target else {
            return Err(Refusal::NeedsTarget);
        };
        let usage = AbilityUse {
            ability,
            target,
            location: None,
        };
        let command = new_command(CommandType::UseAbility, Body::Ability(usage));
        command.borrow_mut().objects.insert(1, item);
        self.add_player_ability_command(who, &command);
        Ok(target)
    }

    /// HARNESS ONLY (`drain`): empty `who`'s mana or stamina pool.
    pub fn drain_pool(&mut self, who: ObjectId) {
        self.rules
            .set_current(who, crate::rules::tables::MANA_STAMINA, 0.0);
    }

    /// Whether `ability` of `who` is on its cooldown now: the game refuses a use until it ends (the same test the use
    /// makes, see [`World::use_ability_command`]). HARNESS ONLY readers: autofight's poultice pick.
    pub fn ability_cooling(&self, who: ObjectId, ability: i32) -> bool {
        self.ai.cooldown_running(who, ability, self.now())
    }

    /// Whether `who` fires at range or casts: a ranged main-hand weapon, or an ability as its head command (an
    /// archer's shot, a caster's spell). Autofight's target order reads it (`combat.rs`, HARNESS ONLY).
    pub fn fires_at_range(&self, who: ObjectId) -> bool {
        self.ranged_reach(who).is_some()
            || self
                .current_command(who)
                .is_some_and(|c| matches!(c.borrow().body, Body::Ability(_)))
    }
}

#[cfg(test)]
mod tests {
    use crate::world::test_world;

    #[test]
    fn passive_assignments_preserve_slots_and_do_not_consume_an_automatic_slot() {
        let mut world = test_world();
        let who = world.create_fake_pc();
        world.script.twodas.preset(
            "abi_",
            crate::rules::tables::testing::table("ID UseType\n3080 3\n14 4\n17 4\n200253 2"),
        );
        world.place_quickslot(who, -1, 3080);
        assert!(world.game.quickslots.is_empty());
        world.place_quickslot(who, -1, 14);
        assert_eq!(world.game.quickslots.get(&(who, 0)), Some(&14));
        world.place_quickslot(who, 0, 3080);
        world.set_quickslot(who, 0, 3080);
        assert_eq!(world.game.quickslots.get(&(who, 0)), Some(&14));
        world.place_quickslot(who, -1, 200253);
        assert_eq!(world.game.quickslots.get(&(who, 1)), Some(&200253));
        world.set_quickslot(who, 0, 0);
        assert_eq!(world.game.quickslots.get(&(who, 0)), Some(&0));
        world.place_quickslot(who, -1, 17);
        assert_eq!(world.game.quickslots.get(&(who, 0)), Some(&17));
    }

    /// A refused use shows the game's "Cannot use ability" (strref 376627); a target choice shows nothing, the
    /// cursor takes the target instead.
    #[test]
    fn a_refused_use_has_the_game_text_and_a_target_choice_none() {
        use super::Refusal;
        assert_eq!(Refusal::Cooldown.text_ref(), Some(376627));
        assert_eq!(Refusal::Empty.text_ref(), Some(376627));
        assert_eq!(Refusal::NoMember.text_ref(), Some(376627));
        assert_eq!(Refusal::NeedsTarget.text_ref(), None);
    }

    /// A drag of a potion to the quickbar names the item by its tag: the slot takes the item (its template and ability), an
    /// item the party does not carry is refused, and a passive ability is refused as for an ability.
    #[test]
    fn an_item_dropped_on_a_quickslot_is_found_by_its_tag() {
        let mut world = test_world();
        let who = world.create_fake_pc();
        world.script.twodas.preset(
            "abi_",
            crate::rules::tables::testing::table("ID UseType\n200010 2\n3080 3"),
        );
        assert!(!world.set_quick_item_by_tag(who, 3, 200010, "gen_im_qck_health_101"));
        world.set_quick_item(who, 3, 200010, "gen_im_qck_health_101");
        assert_eq!(world.game.quickslots.get(&(who, 3)), Some(&200010));
        assert_eq!(
            world
                .game
                .quick_items
                .get(&(who, 3))
                .map(|i| i.resref.as_str()),
            Some("gen_im_qck_health_101")
        );
        world.set_quick_item(who, 4, 3080, "gen_im_qck_health_101");
        assert_eq!(world.game.quickslots.get(&(who, 4)), None);
        // An ability on the slot afterwards replaces the item
        world.set_quickslot(who, 3, 200010);
        assert!(!world.game.quick_items.contains_key(&(who, 3)));
    }

    /// `SetQuickslot(obj, -1, ability)` (the creation's AddAbility wrapper) puts the ability in the first empty
    /// quickslot: a slot set to zero (the wizard's clear) is empty, a slot with an ability is not, and an explicit
    /// slot is set as it is.
    #[test]
    fn slot_minus_one_takes_the_first_empty_quickslot() {
        let mut world = test_world();
        let who = world.create_fake_pc();
        world.game.quickslots.insert((who, 0), 0);
        world.game.quickslots.insert((who, 1), 0);
        world.game.quickslots.insert((who, 2), 5);
        world.place_quickslot(who, -1, 10204);
        assert_eq!(world.game.quickslots.get(&(who, 0)), Some(&10204));
        world.place_quickslot(who, -1, 9);
        assert_eq!(world.game.quickslots.get(&(who, 1)), Some(&9));
        assert_eq!(world.game.quickslots.get(&(who, 2)), Some(&5));
        world.place_quickslot(who, 2, 7);
        assert_eq!(world.game.quickslots.get(&(who, 2)), Some(&7));
    }

    #[test]
    fn automatic_skill_placement_uses_the_skill_range_and_keeps_existing_assignments() {
        let mut world = test_world();
        let who = world.create_fake_pc();
        world.script.twodas.preset(
            "abi_",
            crate::rules::tables::testing::table(
                "ID AbilityType UseType\n100041 3 4\n19 1 2\n617 1 4",
            ),
        );
        world.place_quickslot(who, -1, 19);
        world.place_quickslot(who, -1, 100041);
        world.place_quickslot(who, -1, 19);
        world.place_quickslot(who, -1, 617);
        assert_eq!(world.game.quickslots[&(who, 0)], 19);
        assert_eq!(world.game.quickslots[&(who, 1)], 617);
        assert_eq!(world.game.quickslots[&(who, 9)], 100041);
        world.set_quickslot(who, 49, 617);
        world.set_quickslot(who, 50, 19);
        assert_eq!(world.game.quickslots[&(who, 49)], 617);
        assert!(!world.game.quickslots.contains_key(&(who, 50)));
    }

    #[test]
    fn automatic_item_slots_distinguish_tags_that_share_an_ability() {
        let mut world = test_world();
        let who = world.create_fake_pc();
        let other = world.create_fake_pc();
        for tag in ["potion_a", "potion_b", "potion_a", ""] {
            world.place_tagged_quickslot(who, -1, 200010, tag);
        }
        world.place_tagged_quickslot(other, -1, 200010, "potion_a");
        assert_eq!(world.game.quick_items[&(who, 0)].resref, "potion_a");
        assert_eq!(world.game.quick_items[&(who, 1)].resref, "potion_b");
        assert!(!world.game.quickslots.contains_key(&(who, 2)));
        assert_eq!(world.game.quick_items[&(other, 0)].resref, "potion_a");
    }

    /// The `play ability` harness casts for its lead only what the lead has: a granted spell is known, and a spell
    /// the caster lacks is not (pass 141's case, LIGHTNING 14001, which the hero did not have).
    #[test]
    fn a_caster_knows_only_its_granted_abilities() {
        let mut world = test_world();
        let who = world.create_fake_pc();
        world.grant_ability(who, 10003);
        assert!(world.knows_ability(who, 10003));
        assert!(!world.knows_ability(who, 14001));
    }

    /// A ground use queues `CommandUseAbility` with the point and no creature: the scripts read the place from the
    /// event, and the caster walks there first (`ability_step`). A creature that is not in the party is refused.
    #[test]
    fn a_ground_use_queues_the_point_and_no_creature() {
        use crate::actions::Body;
        let mut world = test_world();
        let who = world.create_fake_pc();
        world.join_party(who);
        world.script.twodas.preset(
            "abi_",
            crate::rules::tables::testing::table("ID TargetType\n10601 127"),
        );
        let point = [3.5, -2.0, 0.0];
        assert_eq!(world.use_ability_at(who, 10601, point), Ok(()));
        let command = world.current_command(who).expect("the ability command");
        let body = command.borrow().body.clone();
        let Body::Ability(usage) = body else {
            panic!("not an ability command: {body:?}")
        };
        assert_eq!(usage.ability, 10601);
        assert_eq!(usage.target, nwscript::ObjectId::INVALID);
        assert_eq!(usage.location, Some(point));
        let stranger = world.create_fake_pc();
        assert_eq!(
            world.use_ability_at(stranger, 10601, point),
            Err(super::Refusal::NoMember)
        );
    }

    /// A slot greys out when the pool is short of the cost (the exe's pre-check text 376268 for a non-caster) and is clear
    /// once the pool covers it; the held case is the `disabled_by` rule (223888).
    #[test]
    fn a_slot_is_an_error_when_the_pool_is_short_or_the_creature_is_held() {
        use crate::rules::tables::MANA_STAMINA;
        let mut world = test_world();
        let who = world.create_fake_pc();
        world.script.twodas.preset(
            "abi_",
            crate::rules::tables::testing::table("ID Cost TargetType\n38 30 4"),
        );
        world.rules.set_current(who, MANA_STAMINA, 0.0);
        assert_eq!(world.ability_state(who, 38), (Some(376268), None));
        world.rules.set_base(who, MANA_STAMINA, 100.0);
        world.rules.set_current(who, MANA_STAMINA, 100.0);
        assert_eq!(world.ability_state(who, 38), (None, None));
    }
}
