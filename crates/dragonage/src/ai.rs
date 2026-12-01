//! Perception, threat, hostility, tactics, abilities, event listeners and heartbeats.
//!
//! The C++ tree has no bodies for these routines, so most rules here are choices made from the
//! routine names and the data. They are listed with the other unverified semantics in NOTES.md.
//!
//! Hostility uses the group ids of [`crate::script::funcs_group`] and the table SetGroupHostility
//! fills. A creature perceives a creature within its perception range that it has line of sight
//! to, and [`World::tick`] fires PERCEPTION_APPEAR and PERCEPTION_DISAPPEAR when that set
//! changes. The range comes from the creature blueprint's `PerceptionClass` (a row id of
//! `ranges.gda`, rows 8 to 15, `PercepRng*`; see [`PerceptionRanges`]). A perceived creature
//! stays perceived out to [`PERCEPTION_LOSS_RANGE`] without the line test (engine 0x6a8d60).

use crate::det::{HashMap, HashSet};
use std::time::Duration;

use aurora::gda::Table;
use nwscript::ObjectId;

use crate::events::{Event, EventType};
use crate::physics::{group, Collision, Vec3};
use crate::rules::effects;
use crate::script::funcs_group::group_of;
use crate::world::{object_type, World};

/// Hostility values, as scripts pass them to GetGroupHostility and SetGroupHostility. Verified
/// from the scripts' use: the third argument of SetGroupHostility is a flag, 1 for hostile
/// (`spell_aoe_instant` makes its temporary groups 5056.. hostile with 1, `rules_core` 0x3AD74 and
/// the area scripts pass the constant 1 between the player group 0 and the enemy groups), so 0
/// is friendly and 1 hostile. NEUTRAL is not seen in the scripts.
/// The size at which the engine's threat table stops taking weaker newcomers (0x741e13); see [`AiState::add_threat`].
const THREAT_ENTRIES: usize = 5;
pub const FRIENDLY: i32 = 0;
pub const HOSTILE: i32 = 1;
pub const NEUTRAL: i32 = 2;

/// Distance, in metres, at which a creature perceives another when `ranges.gda` cannot be read:
/// the `PrimaryRange` of its `PercepRngDefault` row (id 11).
pub const PERCEPTION_RANGE: f32 = 30.0;

/// Distance, in metres, at which a creature already perceived is lost. Between the perception range and this, the
/// creature stays perceived with no line-of-sight test. The engine's keep test (0x6a8d60, called with its flag set
/// from the loop in 0x6b89b0) compares the distance with the float at 0xadef18, 60.0.
pub const PERCEPTION_LOSS_RANGE: f32 = 60.0;

/// `ranges.gda` row of `PercepRngDefault`, the class of a creature whose blueprint names none.
pub const PERCEPTION_CLASS_DEFAULT: i32 = 11;
/// `ranges.gda` row of `PercepRngPlayer`, used for creatures with no blueprint (the player).
pub const PERCEPTION_CLASS_PLAYER: i32 = 12;

/// Game time between one creature's perception updates. The updates of the creatures are not
/// on one tick: each creature has its own phase (see [`perception_phase`]).
pub const PERCEPTION_INTERVAL: Duration = Duration::from_millis(500);

/// Game time over which the first perception updates of the creatures that an area brings are
/// spread. Seen together, a crowd would otherwise appear to each other on the same few frames,
/// with every appearance running its scripts.
const PERCEPTION_FIRST_SPREAD: Duration = Duration::from_secs(2);

/// The offset of a creature's first perception update after it is first seen, within
/// [`PERCEPTION_FIRST_SPREAD`]. Fibonacci hashing of `rank`, the creature's place among the area's creatures in creation
/// order, spreads the creatures evenly over it. The rank, not the object id, is hashed: an id is a slot and generation of
/// the object arena, so any object added or removed before it (a sound object, a placeable) moved every later creature's
/// phase, and with it the order of the perception events and the script draws behind them (pass 577, `den_landsmeet`:
/// 46 extra ids made the last guard outlive the run). The updates after the first keep this offset modulo
/// [`PERCEPTION_INTERVAL`].
fn perception_phase(rank: usize) -> Duration {
    let hash = ((rank as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as f64;
    PERCEPTION_FIRST_SPREAD.mul_f64(hash / (1u64 << 32) as f64)
}

/// Seconds between the followers' checks on the leader.
pub const FOLLOW_INTERVAL: Duration = Duration::from_millis(500);

/// How long a follower whose walk ended still out of reach of its leader waits before walking again (a guess; the
/// engine's follow retry is not read). Without it the same failing walk is re-issued every follow tick.
pub const FOLLOW_RETRY: Duration = Duration::from_secs(1);

/// A follower's walk-to-formation state. `issued` is set once a walk was given; a second walk while still out
/// of reach means the last one ended short (the slot is blocked), so the next walk goes to the leader's cell.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FollowRetry {
    pub issued: bool,
    pub next: Duration,
}
/// The longest a CommandPlayAnimation lasts (an animation asked to loop 99 times).
pub const MAX_ANIMATION_SECONDS: f32 = 30.0;

/// Height above an object's position that line of sight is cast from and to (handlers 0x668db0
/// and 0x655ca0 add the constant at 0xb0f264, 1.8, to both ends).
pub const EYE_HEIGHT: f32 = 1.8;

/// Most tactics one creature can have. SetNumTactics clamps to this.
pub const MAX_TACTICS: usize = 64;

/// One tactic entry of a creature. The command item tag the getter also names is the tag of `command_item`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tactic {
    pub enabled: bool,
    pub target_type: i32,
    pub condition: i32,
    pub command: i32,
    pub command_param: i32,
    /// The item of an item command (`CommandItem` on the Tactics screen: the object the item command uses), 0 for none.
    /// Kept in memory only: the saves' tactic block has no field for it (see `save_session`).
    pub command_item: i32,
    /// The object the entry's target names (`GetTacticTargetObject`, the exe's entry field +0x84; handler 0x66ae10 reads it
    /// and nothing else): the follower a Follower row picks, the placeable of a Placeable row. 0 for none (every entry of
    /// the 21 real saves). The Tactics screen's picker (`PickedTargetID`) is what sets it. Kept in memory only.
    pub target_object: i32,
    /// The object the entry's condition names (`GetTacticConditionObject`, handler 0x66af30). 0 for none.
    pub condition_object: i32,
}

impl Tactic {
    /// A cleared native entry (0x7abec0) has its enable toggle set but no usable command.
    pub(crate) fn blank() -> Self {
        Self {
            enabled: true,
            ..Default::default()
        }
    }

    pub(crate) fn configured(&self) -> bool {
        self.enabled && (self.target_type != 0 || self.condition != 0 || self.command != 0)
    }
}

/// The saved tactics manager. The selected slot is an index into the predefined or custom list.
#[derive(Debug, Clone, PartialEq)]
pub struct TacticPresets {
    pub(crate) enabled: bool,
    pub(crate) modified: bool,
    pub(crate) kind: i32,
    pub(crate) index: usize,
    /// Absent in older Rust saves. An explicitly empty saved list has no selectable presets.
    pub(crate) available: Option<Vec<i32>>,
    pub(crate) custom: Vec<Vec<Tactic>>,
}

impl Default for TacticPresets {
    fn default() -> Self {
        Self {
            enabled: true,
            modified: false,
            kind: 0,
            index: 0,
            available: None,
            custom: vec![Vec::new(); crate::tactics::CUSTOM_PRESET_SLOTS],
        }
    }
}

/// A creature's roam area. The scripts set it for creatures with a `ROAM_DISTANCE` over 25.
#[derive(Debug, Clone, Copy, Default)]
pub struct Roam {
    pub location: Option<[f32; 3]>,
    pub radius: f32,
    /// ROAM_DIST_EXCEEDED has been sent and the creature has not been back inside yet.
    exceeded: bool,
    /// How many times the event has been sent.
    sent: u32,
}

#[derive(Debug, Clone, Copy)]
struct Heartbeat {
    interval: Duration,
    next: Duration,
}

/// The perception rows of `ranges.gda`: the rows whose `RangeType` is 1 (`PercepRng*`, ids 8 to
/// 15 in the install), by row id. `PrimaryRange` is the larger of the two numbers in every row
/// (`SecondaryRange` is the smaller or equal one); which of them is sight and which hearing is
/// not verified, so perception here uses the primary range.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PerceptionRanges {
    rows: HashMap<i32, (f32, f32)>,
}

impl PerceptionRanges {
    /// Read the perception rows (`RangeType` 1) of a `ranges` table.
    pub fn from_table(table: &Table) -> PerceptionRanges {
        let mut rows = HashMap::default();
        for r in 0..table.row_count() {
            let Some(row) = table.row(r) else { continue };
            if row.int("RangeType") == 1 {
                rows.insert(
                    row.int("ID"),
                    (row.float("PrimaryRange"), row.float("SecondaryRange")),
                );
            }
        }
        PerceptionRanges { rows }
    }

    /// `(PrimaryRange, SecondaryRange)` of a perception class, if the table has it.
    pub fn class(&self, class: i32) -> Option<(f32, f32)> {
        self.rows.get(&class).copied()
    }

    /// The distance at which a creature of this class perceives others: the primary range,
    /// else that of the default class, else [`PERCEPTION_RANGE`].
    pub fn range(&self, class: i32) -> f32 {
        self.class(class)
            .or_else(|| self.class(PERCEPTION_CLASS_DEFAULT))
            .map_or(PERCEPTION_RANGE, |(primary, _)| primary)
    }
}

/// The state of this module, kept on the world.
#[derive(Default)]
pub struct AiState {
    /// Listeners of an object's event type, in registration order.
    listeners: HashMap<(ObjectId, EventType), Vec<ObjectId>>,
    /// The creatures each creature perceives, as of the last perception update.
    perceived: HashMap<ObjectId, HashSet<ObjectId>>,
    /// Threat per enemy, for each creature.
    threat: HashMap<ObjectId, Vec<(ObjectId, f32)>>,
    tactics: HashMap<ObjectId, Vec<Tactic>>,
    pub(crate) presets: HashMap<ObjectId, TacticPresets>,
    ai_levels: HashMap<ObjectId, i32>,
    /// Creatures whose AI level a script has set and not released.
    ai_level_locked: HashSet<ObjectId>,
    /// Cooldown end times by (owner, ability, name).
    cooldowns: HashMap<(ObjectId, i32, String), Duration>,
    modal: HashSet<(ObjectId, i32)>,
    can_use_items: HashMap<ObjectId, bool>,
    heartbeats: HashMap<ObjectId, Heartbeat>,
    /// Roam location and radius per creature (SetRoamLocation, SetRoamRadius), and whether the
    /// creature was found outside the radius at the last check.
    roam: HashMap<ObjectId, Roam>,
    /// Per creature, the perceived creatures a hostility change queued (the list at creature +0xc28 that 0x6b8470 fills
    /// and 0x6b89b0 empties into PERCEPTION_APPEAR events, see [`World::set_group_hostility`]).
    pending_appear: HashMap<ObjectId, Vec<ObjectId>>,
    /// When a party member last barked that it sighted an enemy (see [`World::sighted_bark`]).
    pub(crate) sighted_bark_at: Option<Duration>,
    /// When the leader last acknowledged an order (see [`World::player_command_added`]).
    pub(crate) command_bark_at: Option<Duration>,
    /// When each creature's next perception update is due (see [`perception_phase`]).
    perception_due: HashMap<ObjectId, Duration>,
    /// Per follower: whether its last walk to its formation slot ended still out of reach, and when it may
    /// walk again (see `party::tick_followers`).
    pub(crate) follow_retry: HashMap<ObjectId, FollowRetry>,
    next_follow: Duration,
    /// Per creature, the milliseconds its ambient tick has counted (`this+0xc84` in DAOrigins.exe 0x6be4b0).
    ambient_ms: HashMap<ObjectId, f32>,
    /// The time of the last ambient tick: the frame's step is the time since.
    ambient_last: Option<Duration>,
    /// Per creature, the milliseconds of idleness left before the engine queues an idle animation (`this+0x7e0` in
    /// DAOrigins.exe 0x6ab6e0). Absent until the first drawn.
    idle_ms: HashMap<ObjectId, f32>,
    /// The time of the last idle tick.
    idle_last: Option<Duration>,
    /// The generator of the idle draws, seeded on first use: the exe draws them with the C runtime's `rand()`
    /// (0x6a59d0), a stream apart from the game's own (script `Random`, combat rolls).
    idle_rng: Option<crate::rules::combat::Rng>,
    /// Set by tests: nobody perceives anybody, so no script puts a creature in combat.
    pub(crate) perception_off: bool,
    /// The perception rows of `ranges.gda`. Read on first use.
    ranges: Option<PerceptionRanges>,
    /// Animation ids to anis, for CommandPlayAnimation.
    pub(crate) anims: crate::anim_lookup::AnimLookup,
}

impl AiState {
    /// The number of objects with a perception record (for `ORIGINS_MEM_LOG`).
    pub(crate) fn perceived_len(&self) -> usize {
        self.perceived.len()
    }

    /// The number of cooldowns kept (for `ORIGINS_MEM_LOG`).
    pub(crate) fn cooldowns_len(&self) -> usize {
        self.cooldowns.len()
    }

    /// Drop what is kept for an object that has been removed from the world, including the
    /// entries that name it.
    pub(crate) fn forget(&mut self, id: ObjectId) {
        self.listeners.retain(|&(owner, _), list| {
            list.retain(|&l| l != id);
            owner != id && !list.is_empty()
        });
        self.perceived.remove(&id);
        self.pending_appear.remove(&id);
        self.perception_due.remove(&id);
        self.follow_retry.remove(&id);
        for set in self.perceived.values_mut() {
            set.remove(&id);
        }
        self.threat.remove(&id);
        for table in self.threat.values_mut() {
            table.retain(|e| e.0 != id);
        }
        self.tactics.remove(&id);
        self.presets.remove(&id);
        self.ai_levels.remove(&id);
        self.ai_level_locked.remove(&id);
        self.cooldowns.retain(|key, _| key.0 != id);
        self.modal.retain(|key| key.0 != id);
        self.can_use_items.remove(&id);
        self.heartbeats.remove(&id);
        self.roam.remove(&id);
    }

    pub(crate) fn roam_mut(&mut self, id: ObjectId) -> &mut Roam {
        self.roam.entry(id).or_default()
    }

    /// How many times ROAM_DIST_EXCEEDED has been sent to the creature (for tests).
    pub fn roam_exceeded_count(&self, id: ObjectId) -> u32 {
        self.roam.get(&id).map_or(0, |r| r.sent)
    }

    pub fn roam(&self, id: ObjectId) -> Roam {
        self.roam.get(&id).copied().unwrap_or_default()
    }

    // --- Listeners --------------------------------------------------------------------------

    pub(crate) fn add_listener(&mut self, owner: ObjectId, event: EventType, listener: ObjectId) {
        let list = self.listeners.entry((owner, event)).or_default();
        if !list.contains(&listener) {
            list.push(listener);
        }
    }

    pub(crate) fn remove_listener(
        &mut self,
        owner: ObjectId,
        event: EventType,
        listener: ObjectId,
    ) {
        if let Some(list) = self.listeners.get_mut(&(owner, event)) {
            list.retain(|&l| l != listener);
            if list.is_empty() {
                self.listeners.remove(&(owner, event));
            }
        }
    }

    pub(crate) fn listeners_of(&self, owner: ObjectId, event: EventType) -> Vec<ObjectId> {
        self.listeners
            .get(&(owner, event))
            .cloned()
            .unwrap_or_default()
    }

    // --- Perception -------------------------------------------------------------------------

    pub(crate) fn perceives(&self, perceiver: ObjectId, target: ObjectId) -> bool {
        self.perceived
            .get(&perceiver)
            .is_some_and(|set| set.contains(&target))
    }

    /// The objects `perceiver` perceives, in no particular order.
    pub(crate) fn perceived_by(&self, perceiver: ObjectId) -> Vec<ObjectId> {
        self.perceived
            .get(&perceiver)
            .map(|set| set.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Test seed: `perceiver` perceives `target` as of the last update.
    #[cfg(test)]
    pub(crate) fn remember_perceived(&mut self, perceiver: ObjectId, target: ObjectId) {
        self.perceived.entry(perceiver).or_default().insert(target);
    }

    /// Add `target` to `perceiver`'s set (the tree insert 0x6b1120 on +0xc18, which 0x6b3240 does for a new target).
    pub(crate) fn insert_perceived(&mut self, perceiver: ObjectId, target: ObjectId) {
        self.perceived.entry(perceiver).or_default().insert(target);
    }

    pub(crate) fn clear_perceived(&mut self, perceiver: ObjectId) {
        self.perceived.remove(&perceiver);
    }

    // --- Threat -----------------------------------------------------------------------------

    /// UpdateThreatTable (handler 0x659ee0 -> 0x741d80, pass 615). The table is a vector of (id, value) kept in
    /// descending value order by an insertion sort after every update (0x741a60 -> 0x741920 -> 0x741610, which moves
    /// an entry only past strictly smaller ones), so equal values stay in the order they were added. An enemy already
    /// in it gets `amount` added, and a total below zero becomes zero (the entry stays). A new enemy is ignored only
    /// when the table holds exactly five and `amount` is below the fifth entry (0x741e13); otherwise it is appended
    /// (below zero: zero) and sorted. The trim is the exe's quirk: `CMP EBX,5; JBE` at 0x741e9f erases index
    /// `size_before - 1` only when the size BEFORE the insertion was above five, so a table of five grows to six and
    /// stays there (a seventh entry erases the sixth, keeping the weakest).
    pub(crate) fn add_threat(&mut self, owner: ObjectId, enemy: ObjectId, amount: f32) {
        let table = self.threat.entry(owner).or_default();
        let before = table.len();
        if let Some(entry) = table.iter_mut().find(|e| e.0 == enemy) {
            entry.1 = (entry.1 + amount).max(0.0);
        } else {
            if before == THREAT_ENTRIES && amount < table[THREAT_ENTRIES - 1].1 {
                return;
            }
            table.push((enemy, amount.max(0.0)));
        }
        // A stable sort, descending: the insertion sort of 0x741610.
        table.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        if before > THREAT_ENTRIES {
            table.remove(before - 1);
        }
    }

    pub(crate) fn threat_value(&self, owner: ObjectId, enemy: ObjectId) -> f32 {
        self.threat
            .get(&owner)
            .and_then(|table| table.iter().find(|e| e.0 == enemy).map(|e| e.1))
            .unwrap_or(0.0)
    }

    /// The enemies `owner` has threat against, most threatening first; equal values in the order they were added.
    pub(crate) fn threat_ranked(&self, owner: ObjectId) -> Vec<(ObjectId, f32)> {
        self.threat.get(&owner).cloned().unwrap_or_default()
    }

    pub(crate) fn clear_threat(&mut self, owner: ObjectId) {
        self.threat.remove(&owner);
    }

    pub(crate) fn clear_enemy(&mut self, owner: ObjectId, enemy: ObjectId) {
        if let Some(table) = self.threat.get_mut(&owner) {
            table.retain(|e| e.0 != enemy);
        }
    }

    // --- Tactics and AI level ---------------------------------------------------------------

    pub(crate) fn tactics(&self, owner: ObjectId) -> &[Tactic] {
        self.tactics.get(&owner).map_or(&[], Vec::as_slice)
    }

    /// Set the number of tactics, clamped to [`MAX_TACTICS`]. New entries are enabled but contain no command (0x7afb70).
    pub(crate) fn set_tactic_count(&mut self, owner: ObjectId, count: usize) {
        let count = count.min(MAX_TACTICS);
        self.tactics
            .entry(owner)
            .or_default()
            .resize(count, Tactic::blank());
        for slot in &mut self.presets.entry(owner).or_default().custom {
            slot.resize(count, Tactic::blank());
        }
    }

    /// Replace the whole tactic list of `owner` (the saves' lists, see `save_session`), clamped to
    /// [`MAX_TACTICS`].
    pub(crate) fn set_tactics(&mut self, owner: ObjectId, list: Vec<Tactic>) {
        let mut list = list;
        list.truncate(MAX_TACTICS);
        self.tactics.insert(owner, list);
    }

    /// Set tactic `index`. False if there is no such tactic (SetNumTactics makes room first).
    pub(crate) fn set_tactic(&mut self, owner: ObjectId, index: i32, tactic: Tactic) -> bool {
        match self.tactics.get_mut(&owner) {
            Some(list) if index >= 0 && (index as usize) < list.len() => {
                list[index as usize] = tactic;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn tactic(&self, owner: ObjectId, index: i32) -> Option<Tactic> {
        let list = self.tactics.get(&owner)?;
        usize::try_from(index)
            .ok()
            .and_then(|i| list.get(i).copied())
    }

    /// Set what `perceiver` perceives, for tests that do not run the perception update.
    #[cfg(test)]
    pub(crate) fn set_perceived_for_tests(&mut self, perceiver: ObjectId, seen: &[ObjectId]) {
        self.perceived
            .insert(perceiver, seen.iter().copied().collect());
    }

    /// The original returns zero for an edited list, a custom slot, or an invalid index.
    pub(crate) fn preset_id(&self, owner: ObjectId) -> i32 {
        self.presets
            .get(&owner)
            .filter(|p| !p.modified && p.kind == crate::tactics::PRESET_PREDEFINED)
            .and_then(|p| p.available.as_ref()?.get(p.index))
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn set_preset(&mut self, owner: ObjectId, id: i32) -> bool {
        let Some(preset) = self.presets.get_mut(&owner) else {
            return false;
        };
        let Some(index) = preset
            .available
            .as_deref()
            .unwrap_or_default()
            .iter()
            .position(|&value| value == id)
        else {
            return false;
        };
        preset.index = index;
        preset.kind = crate::tactics::PRESET_PREDEFINED;
        preset.modified = false;
        true
    }

    pub(crate) fn add_preset(&mut self, owner: ObjectId, id: i32) {
        let list = self
            .presets
            .entry(owner)
            .or_default()
            .available
            .get_or_insert_with(Vec::new);
        if !list.contains(&id) {
            list.push(id);
        }
    }

    pub(crate) fn ai_level(&self, owner: ObjectId) -> i32 {
        self.ai_levels.get(&owner).copied().unwrap_or(0)
    }

    /// SetAILevel (handler 0x659e40). -1 releases the script's lock (the engine then recomputes
    /// the level, here the default 0). Any other value is applied only if the lock (creature
    /// +0x2b4) is not set and the level is 0 to 4 (0x64b480); the lock is set afterwards either
    /// way, so a second SetAILevel without a release in between changes nothing.
    pub(crate) fn set_ai_level(&mut self, owner: ObjectId, level: i32) {
        if level == -1 {
            self.ai_level_locked.remove(&owner);
            self.ai_levels.remove(&owner);
            return;
        }
        if !self.ai_level_locked.contains(&owner) && (0..=4).contains(&level) {
            self.ai_levels.insert(owner, level);
        }
        self.ai_level_locked.insert(owner);
    }

    // --- Abilities --------------------------------------------------------------------------

    /// Start a cooldown that ends at `until`, or clear it when `until` is None.
    pub(crate) fn set_cooldown(
        &mut self,
        owner: ObjectId,
        ability: i32,
        name: &str,
        until: Option<Duration>,
    ) {
        let key = (owner, ability, name.to_ascii_lowercase());
        match until {
            Some(end) => {
                self.cooldowns.insert(key, end);
            }
            None => {
                self.cooldowns.remove(&key);
            }
        }
    }

    /// The time left on the cooldown of `ability` under `name`, or zero.
    pub(crate) fn cooldown_remaining(
        &self,
        owner: ObjectId,
        ability: i32,
        name: &str,
        now: Duration,
    ) -> Duration {
        self.cooldowns
            .get(&(owner, ability, name.to_ascii_lowercase()))
            .map_or(Duration::ZERO, |end| end.saturating_sub(now))
    }

    /// The most seconds left on any cooldown on `ability` of `owner`.
    pub(crate) fn longest_cooldown(&self, owner: ObjectId, ability: i32, now: Duration) -> f32 {
        self.cooldowns
            .iter()
            .filter(|((o, a, _), _)| *o == owner && *a == ability)
            .map(|(_, end)| end.saturating_sub(now).as_secs_f32())
            .fold(0.0, f32::max)
    }

    /// Whether any cooldown on `ability` of `owner` is still running.
    pub(crate) fn cooldown_running(&self, owner: ObjectId, ability: i32, now: Duration) -> bool {
        self.cooldowns
            .iter()
            .any(|((o, a, _), end)| *o == owner && *a == ability && *end > now)
    }

    pub(crate) fn set_modal(&mut self, owner: ObjectId, ability: i32, active: bool) {
        if active {
            self.modal.insert((owner, ability));
        } else {
            self.modal.remove(&(owner, ability));
        }
    }

    /// The modal abilities recorded active, as (owner, ability).
    pub(crate) fn modals(&self) -> Vec<(ObjectId, i32)> {
        self.modal.iter().copied().collect()
    }

    pub(crate) fn is_modal(&self, owner: ObjectId, ability: i32) -> bool {
        self.modal.contains(&(owner, ability))
    }

    pub(crate) fn set_can_use_item(&mut self, owner: ObjectId, can: bool) {
        self.can_use_items.insert(owner, can);
    }

    /// Whether `owner` may use items. True unless a script said otherwise.
    pub(crate) fn can_use_item(&self, owner: ObjectId) -> bool {
        self.can_use_items.get(&owner).copied().unwrap_or(true)
    }

    // --- Heartbeats -------------------------------------------------------------------------

    pub(crate) fn start_heartbeat(&mut self, owner: ObjectId, interval: Duration, now: Duration) {
        self.heartbeats.insert(
            owner,
            Heartbeat {
                interval,
                next: now + interval,
            },
        );
    }

    pub(crate) fn stop_heartbeat(&mut self, owner: ObjectId) {
        self.heartbeats.remove(&owner);
    }
}

/// Whether the idle animation ([`World::tick_idle`]) also runs for creatures in combat state 1: only with
/// `DAO_IDLE_ANIMATION` set. OFF BY DEFAULT, a decision recorded in `gaps/decisions.md` (what it is, why it is off, what
/// off costs, what would turn it on); the exe's own rule skips them (pass 53). In short: on, it makes the Broodmother
/// fight hard, but the Deep Roads chain stops in Ortan Thaig (`orz_ortan`: the Dead Trenches pin stays at state 1) and a
/// genlock off the walk map blocks her death flag (passes 563 to 566).
pub fn idle_animation_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DAO_IDLE_ANIMATION").is_some())
}

/// The seed of the idle stream (the CRT's `rand()` starts from 1 when `srand` never ran).
const IDLE_SEED: u64 = 1;

/// The squared distance between two points.
pub(crate) fn dist2(a: Vec3, b: Vec3) -> f32 {
    (0..3).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum()
}

/// Whether the segment from `from` along `dir` (length `len`) reaches its end without a surface
/// in the way. A hit at the very end counts as clear, so the target does not block itself.
///
/// The exe's sight test asks the level's physics object for a line hit with the flag word 0x24
/// (`0x67c530`, `0x67c3f0` from `CheckLineOfSightVector`, pass 270): the shapes tagged
/// static geometry (0x20) or placeable (0x04) count. A shape with neither tag (a walk-only
/// blocker, water, a terrain wall) and the creatures do not block sight.
pub(crate) fn clear_along(collision: &Collision, from: Vec3, dir: Vec3, len: f32) -> bool {
    match collision.ray_cast_groups(from, dir, group::SIGHT) {
        Some(hit) => hit.distance >= len - 1e-3,
        None => true,
    }
}

impl World {
    /// How `from` stands toward `to`: [`FRIENDLY`] or [`HOSTILE`]. None if either is not a
    /// creature. This is `IsObjectHostile` (0x64b900), see [`World::pair_hostile`].
    pub(crate) fn hostility(&mut self, from: ObjectId, to: ObjectId) -> Option<i32> {
        let a = group_of(self, from);
        let b = group_of(self, to);
        (a >= 0 && b >= 0).then(|| {
            if self.pair_hostile(from, to, a, b) {
                HOSTILE
            } else {
                FRIENDLY
            }
        })
    }

    /// The reaction override set by SetReactionOverride: its value (+0x3bc), or None when no
    /// override is on (+0x3b8 clear, or ResetReaction ran). The two keys are written by
    /// `funcs_game::set_reaction_override` and `reset_reaction`.
    pub(crate) fn reaction_override(&self, id: ObjectId) -> Option<i32> {
        (self.game.int(id, "ReactionOverrideOn") == 1)
            .then(|| self.game.int(id, "ReactionOverride"))
    }

    /// Whether creatures `a` (group `ga`) and `b` (group `gb`) are hostile: the engine's
    /// `IsObjectHostile` test (0x64b900). When either has a reaction override and the groups
    /// differ, the override's value decides (1 is hostile, anything else not). Otherwise the pair
    /// is hostile only if SetGroupHostility stored it: the engine keeps the set of hostile pairs
    /// and a pair that was never set is not hostile, not even between two different groups.
    pub(crate) fn pair_hostile(&self, a: ObjectId, b: ObjectId, ga: i32, gb: i32) -> bool {
        let (oa, ob) = (self.reaction_override(a), self.reaction_override(b));
        if (oa.is_some() || ob.is_some()) && ga != gb {
            return oa == Some(HOSTILE) || ob == Some(HOSTILE);
        }
        self.group_relation(ga, gb) == HOSTILE
    }

    /// Whether TriggerPerception, and the sight update (`update_perception`, 0x6b8540), put `target` in `perceiver`'s
    /// set. 0x6b3240 inserts the target unless its flag is set, and 0x6a44d0 sets the flag for a stealthy creature
    /// (+0x7f0, GetStealthEnabled) that is hostile to the perceiver. One already in the set stays (the keep test
    /// 0x6a8d60 does not read +0x7f0: the whole exe has about thirty reads of that field, none there).
    pub(crate) fn trigger_inserts(&mut self, perceiver: ObjectId, target: ObjectId) -> bool {
        let stealthy_hostile =
            self.is_stealthy(target) && self.hostility(perceiver, target) == Some(HOSTILE);
        !stealthy_hostile
    }

    /// Whether `perceiver` has `target` in its perceived set (the play's combat log).
    pub fn perceives(&self, perceiver: ObjectId, target: ObjectId) -> bool {
        self.ai.perceives(perceiver, target)
    }

    /// The live creatures `id` perceives that it is hostile to (the diagnostic of the play's combat log: they hold the game
    /// mode in combat, `party_perceives_a_hostile`).
    pub fn perceived_hostiles(&mut self, id: ObjectId) -> Vec<ObjectId> {
        self.ai
            .perceived_by(id)
            .into_iter()
            .filter(|&o| self.hostility(id, o) == Some(HOSTILE) && !self.is_dead(o))
            .collect()
    }

    /// Whether `id` is stealthy: its `Stealth` property (SetStealthEnabled) is set, or an effect of type
    /// `EFFECT_TYPE_STEALTH` is on it. The effect is read from the list, so a removed effect leaves nothing behind.
    pub fn is_stealthy(&self, id: ObjectId) -> bool {
        self.game.int(id, "Stealth") != 0
            || self
                .rules
                .creatures
                .get(&id)
                .is_some_and(|c| c.effects.has_kind(effects::STEALTH))
    }

    /// `(AOE_Type, radius)` of `ability`: the radius is the `AOE_Param1` of the `abi_base` row (M2DA 1), or the `Radius` of the
    /// `persistent` row (M2DA 0x60) named by `AOE_Idx` when that is nonzero (handler 0x671980; the cluster search doubles it when `AOE_Type` is 1).
    /// `AOE_Type` 0 is a single-target ability. The aiming preview (`origins_engine` `Play::targeting`) draws this radius.
    pub fn ability_aoe(&mut self, ability: i32) -> (i32, f32) {
        let (mut radius, mut aoe_type, mut aoe_index) = (0.0f32, 0, 0);
        let mut ability_label = String::new();
        if let Some(row_table) = self.twoda("abi_base") {
            if let Some(row) = row_table.find_row("ID", &ability.to_string()) {
                ability_label = row.string("Label").to_owned();
                aoe_type = row.int("AOE_Type");
                aoe_index = row.int("AOE_Idx");
                if aoe_index == 0 {
                    radius = row.float("AOE_Param1");
                }
            }
        }
        if aoe_index != 0 {
            if let Some(table) = self.twoda("persistent") {
                // Id 224 is two rows (Inferno 10 m, Death Syphon 5 m): the one whose label ends with the ability's
                if let Some(row) = crate::aoe::persistent_row(&table, aoe_index, |r| {
                    crate::aoe::ends_with_label(r, &ability_label)
                }) {
                    radius = row.float("Radius");
                }
            }
        }
        (aoe_type, radius)
    }

    /// `GetClusterCenter(caster, ability, minimum, percent, _)` (handler 0x671980, pass 478): the radius is the
    /// `AOE_Param1` of the `abi_base` row (M2DA 1), or the `Radius` of the `persistent` row (M2DA 0x60) named by `AOE_Idx`
    /// when that is nonzero, doubled when `AOE_Type` is 1. The creatures looked at are those of the caster's area inside
    /// a sphere of its perception range (the `+0x68` of its stats, `PrimaryRange`) around it, the caster included; a
    /// stealthy one (`+0x7f0`) counts only within its `StealthRadius` (`+0x7f4`, default 3.0, 0xae7130) of the caster.
    /// The search is [`cluster_search`]; the roll is the script generator's (the exe's is the game's own stream). None
    /// for a caster that is not a creature, or when no cluster wins.
    pub(crate) fn cluster_center(
        &mut self,
        caster: ObjectId,
        ability: i32,
        minimum: i32,
        percent: i32,
    ) -> Option<(ObjectId, Vec3)> {
        let caster_object = self.object(caster)?;
        if caster_object.object_type != object_type::CREATURE {
            return None;
        }
        let current = self.current_area();
        let (origin, area) = (caster_object.position, caster_object.area.or(current));
        let (aoe_type, mut radius) = self.ability_aoe(ability);
        if aoe_type == 1 {
            radius += radius;
        }
        let range = self.perception_range(caster);
        let mut ids = Vec::new();
        for id in self.objects_in_order() {
            let Some(object) = self.object(id) else {
                continue;
            };
            if object.object_type != object_type::CREATURE
                || object.area.or(current) != area
                || !object.active
                || distance(origin, object.position) > range
            {
                continue;
            }
            let stealth_radius = 3.0;
            if self.is_stealthy(id) && distance(origin, object.position) > stealth_radius {
                continue;
            }
            ids.push(id);
        }
        let candidates: Vec<ClusterCandidate> = ids
            .iter()
            .map(|&id| ClusterCandidate {
                position: self.object(id).map_or([0.0; 3], |o| o.position),
                alive: !crate::script::funcs_group::object_is_dead(self, id),
                hostile: self.hostility(caster, id) == Some(HOSTILE),
            })
            .collect();
        let (_, center) = cluster_search(&candidates, radius, minimum, percent, || {
            self.script.state.random_below(100) as u32
        })?;
        Some((area.unwrap_or(ObjectId::INVALID), center))
    }

    /// Turn perception (and with it the scripts' aggro on PERCEPTION_APPEAR) on or off.
    pub fn set_perception(&mut self, on: bool) {
        self.ai.perception_off = !on;
    }

    /// Whether the creature `id` has died.
    pub fn is_dead(&self, id: ObjectId) -> bool {
        self.script.state.is_dead(id)
    }

    /// Whether `id` is in combat (its combat state, set by the scripts, is not 0).
    pub fn is_in_combat(&self, id: ObjectId) -> bool {
        self.rules
            .creatures
            .get(&id)
            .is_some_and(|c| c.combat_state != 0)
    }

    /// Set a creature's combat state: 0 out of combat, 1 in combat. The one writer the port's own rules use (the
    /// SetCombatState routine and the party's join when a hostile in combat is seen). The exe has no other writer
    /// (pass 512): the setter 0x6ae0a0 is called from the SetCombatState handler (0x65dd60), from a second script
    /// routine that passes `arg == 1` (0x6d4d75) and from the creature constructor (0x6b459c, state 0). Being struck puts
    /// a creature in combat only through the scripts (ATTACKED, PERCEPTION_APPEAR), so no engine rule belongs here.
    pub fn set_combat_state(&mut self, id: ObjectId, state: i32) {
        let changed = self.rules.creatures.get_mut(&id).is_some_and(|creature| {
            let changed = creature.combat_state != state;
            creature.combat_state = state;
            changed
        });
        // The setter 0x6ae0a0 acts on a change: into combat (arg 1) it runs 0x6aba40, which queues the draw command
        // (type 0x27, flag 1) when the weapon-set record's draw test 0x7c34c0 is false; to any other state it runs
        // 0x6abbf0, which stores -1 as the combat record's attack target and queues the sheathe (0x27, flag 0) when the
        // weapons are drawn and the record's byte +10 (the object reader's "WeaponsDrawn" field, 0x6c06f0; cleared by
        // the draw routine 0x6a7f30, never written by anything else) is clear (`kept_drawn`). The port draws and sheathes at once.
        if changed {
            if state == 1 {
                self.set_weapons_unsheathed(id, true);
            } else {
                self.clear_attack_target_record(id);
                // 0x6abbf0 queues the sheathe only when the record's byte +10 (a creature placed with `WeaponsDrawn`) is clear
                if !self.rules.creatures.get(&id).is_some_and(|c| c.kept_drawn) {
                    self.set_weapons_unsheathed(id, false);
                }
            }
        }
    }

    /// Whether `from` stands hostile toward `to` and `to` is alive (the test the game's click
    /// uses to attack rather than talk).
    pub fn is_hostile_to(&mut self, from: ObjectId, to: ObjectId) -> bool {
        !self.is_down(to) && !self.creature_dormant(to) && self.hostility(from, to) == Some(HOSTILE)
    }

    /// The stored value of a pair of groups, as `GetGroupHostility` answers it (0x64b9a0): 1 for a
    /// hostile pair that SetGroupHostility added, else 0, also for equal groups.
    pub(crate) fn group_relation(&self, a: i32, b: i32) -> i32 {
        if self.script.group_hostility(a, b) == Some(HOSTILE) {
            HOSTILE
        } else {
            FRIENDLY
        }
    }

    /// Whether the line between two points is clear of the area's collision. Clear when the area
    /// has none.
    pub(crate) fn line_clear(&mut self, from: Vec3, to: Vec3) -> bool {
        let dir = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
        let len = dist2([0.0; 3], dir).sqrt();
        if len < 1e-4 {
            return true;
        }
        match self.area_collision() {
            Some(collision) => clear_along(collision, from, dir, len),
            None => true,
        }
    }

    /// An integer field of a creature's blueprint, or 0 when there is none or it cannot be read.
    pub(crate) fn blueprint_int(&self, id: ObjectId, field: &str) -> i32 {
        let Some(object) = self.object(id) else {
            return 0;
        };
        if object.resref.is_empty() {
            return 0;
        }
        self.cached_blueprint(&object.resref, "utc", b"UTC ")
            .and_then(|gff| {
                let top = gff.top();
                top.get_sint(field)
                    .ok()
                    .flatten()
                    .or_else(|| top.get_uint(field).ok().flatten().map(|v| v as i64))
            })
            .unwrap_or(0) as i32
    }

    /// The distance at which `id` perceives other creatures. The blueprint's `PerceptionClass`
    /// names a row of `ranges.gda`; a creature with no blueprint is the player's class, and a
    /// blueprint without the field has the default class.
    pub(crate) fn perception_range(&mut self, id: ObjectId) -> f32 {
        if self.ai.ranges.is_none() {
            let ranges = aurora::filetype::from_extension("gda")
                .and_then(|ty| self.resources.get("ranges", ty).ok())
                .and_then(|data| Table::from_gda(&data).ok())
                .map(|table| PerceptionRanges::from_table(&table))
                .unwrap_or_default();
            self.ai.ranges = Some(ranges);
        }
        let class = match self.object(id) {
            Some(object) if object.resref.is_empty() => PERCEPTION_CLASS_PLAYER,
            _ => match self.blueprint_int(id, "PerceptionClass") {
                0 => PERCEPTION_CLASS_DEFAULT,
                class => class,
            },
        };
        self.ai
            .ranges
            .as_ref()
            .map_or(PERCEPTION_RANGE, |ranges| ranges.range(class))
    }

    /// The ani and length of animation `id` (a row of `anim_base.gda`) on a humanoid.
    pub fn animation_entry(&mut self, id: i32) -> Option<crate::anim_lookup::AnimEntry> {
        self.ai.anims.entry(&self.resources, id)
    }

    /// [`World::animation_entry`] for creature `object`: through its appearance's `AmbientOverride` tree when it has one.
    pub fn animation_entry_of(
        &mut self,
        object: ObjectId,
        id: i32,
    ) -> Option<crate::anim_lookup::AnimEntry> {
        let appearance = self.appearance_type(object);
        let tree = self
            .rules
            .tables()
            .ambient_override_trees
            .get(&appearance)
            .cloned();
        self.ai.anims.entry_in(&self.resources, id, tree.as_deref())
    }

    /// How long CommandPlayAnimation(`id`, `loops`) takes: the ani's length times the loops
    /// (0 is once, at most [`MAX_ANIMATION_SECONDS`]), or the default when the ani is unknown.
    pub fn animation_seconds(&mut self, id: i32, loops: i32) -> f32 {
        match self.animation_entry(id) {
            Some(entry) if entry.duration > 0.0 => {
                (entry.duration * loops.max(1) as f32).min(MAX_ANIMATION_SECONDS)
            }
            _ => crate::actions::DEFAULT_ANIMATION_SECONDS,
        }
    }

    /// IsPackageLoaded (0x6657b0) queries the running campaign's package manager.
    pub(crate) fn package_loaded(&self, name: &str) -> bool {
        self.campaign_content
            .packages
            .contains(&name.to_ascii_lowercase())
    }

    /// Queue a copy of `event` for each listener of the event's target and type, aimed at the
    /// listener. The copy has type LISTENER and the listened object as its creator.
    pub(crate) fn notify_listeners(&mut self, event: &Event) {
        for listener in self.ai.listeners_of(event.recipient(), event.event_type) {
            if self.contains(listener) {
                let copy = Event::new(EventType::LISTENER, event.recipient(), listener);
                self.signal_event(copy, None);
            }
        }
    }

    /// The AI work of one tick: perception, when its interval has passed, and heartbeats. Both
    /// queue events, which the same tick dispatches.
    pub(crate) fn tick_ai(&mut self) {
        let now = self.now();
        if !self.ai.perception_off {
            crate::profile::time("ai perception", || self.update_perception(now));
        }
        crate::profile::time("ai heartbeats", || self.tick_heartbeats(now));
        // The leader's first update starts the interval. Native 0x630faf
        // compares its accumulated time strictly above half a second.
        if self.ai.next_follow.is_zero() {
            self.ai.next_follow = now + FOLLOW_INTERVAL;
        }
        if now > self.ai.next_follow {
            self.ai.next_follow = now + FOLLOW_INTERVAL;
            crate::profile::time("ai followers", || self.tick_followers());
        }
        crate::profile::time("ai roam", || self.tick_roam());
    }

    /// The periodic AMBIENT_CONTINUE (1026) of DAOrigins.exe's creature update (`0x6be4b0`, pass 370). For each creature
    /// whose `AMBIENT_SYSTEM_STATE` has bit 0 (`0x702e90`'s bit 0 at `0x6be5ec`), the frame's milliseconds add to an
    /// accumulator (`this+0xc84`, `0x6be5fe`). Above 3000 ms (`0xb106ac`, strict) the accumulator goes back to 0
    /// (`0x6be616`-`0x6be632`), whatever comes next. Then, unless bit 0x40 is set, the creature gets 1026 with the first
    /// party member within 50 m as the event's object (`FUN_00630120`: the member's position against the creature's at
    /// `+0x120`/`+0x124`, squared distance under 2500 at `0xb0fc58`; the event is `FUN_00698960`'s queue). A period is
    /// the first frame above 3000 ms, so 3.1 s at 10 Hz.
    /// The list searched is the party roster (pass 372): `FUN_006a2cc0` is `[[DAT_00c327ec+0xd0]+0x58]`, the party
    /// object; its vector at `+0x238`/`+0x23c` holds the ids of the members (`FUN_00637560` adds one: it inserts at
    /// the slot ordered by the creature's byte at `+0x7d4`, or appends; `FUN_00635b60` and `FUN_0070d760` walk it for
    /// the four portraits and the level-up pop-up). So the 50 m rule is "near a party member": a creature farther
    /// away gets no 1026 and idles until the party comes near. A creature that is itself in the party (`0x6be554`,
    /// `FUN_00631830`) gets none either.
    /// Not decoded, so not gated: the creature flag `+0x2c5` (set in `FUN_006be980` for the blueprint's
    /// AMBIENT_SYSTEM_STATE 1 or 7) and the early-out at `0x6be4e6` (when the object at `[[DAT_00c327ec+0x114]+0x74]`
    /// has `+0x5c == 4` and `FUN_0068cc30(id)` is true, the whole update is skipped).
    pub(crate) fn tick_ambient(&mut self, now: Duration) {
        const BIT_AMBIENT: i32 = 1;
        const BIT_SUPPRESS: i32 = 0x40;
        const INTERVAL_MS: f32 = 3000.0;
        const RADIUS_SQ: f32 = 2500.0;
        let step_ms = self
            .ai
            .ambient_last
            .map_or(0.0, |last| now.saturating_sub(last).as_secs_f32() * 1000.0);
        self.ai.ambient_last = Some(now);
        let party = self.party();
        let creatures: Vec<ObjectId> = self
            .objects_in_order()
            .into_iter()
            .filter(|&id| {
                self.object(id)
                    .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
            })
            .collect();
        for id in creatures {
            let state = match self
                .object(id)
                .and_then(|o| o.vars.get("AMBIENT_SYSTEM_STATE"))
            {
                Some(nwscript::Variable::Int(v)) => *v,
                _ => 0,
            };
            if state & BIT_AMBIENT == 0 || party.contains(&id) {
                continue;
            }
            let acc = self.ai.ambient_ms.get(&id).copied().unwrap_or(0.0) + step_ms;
            if acc <= INTERVAL_MS {
                self.ai.ambient_ms.insert(id, acc);
                continue;
            }
            self.ai.ambient_ms.insert(id, 0.0);
            if state & BIT_SUPPRESS != 0 {
                continue;
            }
            let Some(at) = self.object(id).map(|o| o.position) else {
                continue;
            };
            let near = party.iter().copied().find(|&member| {
                self.object(member).is_some_and(|m| {
                    let (dx, dy) = (m.position[0] - at[0], m.position[1] - at[1]);
                    dx * dx + dy * dy < RADIUS_SQ
                })
            });
            if let Some(member) = near {
                self.signal_event(Event::new(EventType::AMBIENT_CONTINUE, member, id), None);
            }
        }
    }

    /// The engine's idle animation (`0x6ab6e0`, called from the creature update at 0x6be6d2 and 0x6be884 for every
    /// creature). It returns at once for a creature whose combat state is 1 (`FUN_006a2580`: `**(creature+0xc60) == 1`,
    /// the same field and compare as the regeneration selector at 0x6be829), so the animation is the OUT-of-combat idle
    /// (pass 53: passes 563 to 565 ported it for the creatures in combat, the opposite set). The other gates: the creature's
    /// animation object (`+0x154`, state `+0x13c` == 1, `FUN_006956b0`; read as "standing", not decoded) and no command at
    /// all (`0x73c600`). A creature with no command counts down `this+0x7e0` by the frame's milliseconds, only when a
    /// party member is within 50 m (`FUN_00630120`; the exe skips that test when `+0x2b0` is 2 or more, the AI level, which
    /// the port does too since pass 660); at 0 the engine queues a type 14 animation command (`0x73d000`) with a random idle animation
    /// 0x280 + `rand() % 5` (`0x6a01e0`; humanoid state `pausetwitch_v1` and its siblings) and draws the next period
    /// (`0x6a59d0`): `round(f)` + `rand() % round(f)` milliseconds, with `f` from the `globals` sheet (M2DA 105,
    /// `0xa2cd70`): row 12 IDLE_TIME_PARTY_MEMBERS_MS 12000 (a party member, `FUN_00631830`; NOT ported, see below), row 13
    /// IDLE_TIME_HOSTILES_MS 6000 (hostile to the leader, `FUN_006a2b80`), row 14 IDLE_TIME_FRIENDLIES_MS 10000. The
    /// animation's end is a COMMAND_COMPLETE, which starts a round again in a creature in combat whose last round queued
    /// nothing (`rules_core` 36): the Broodmother's custom AI (`orz550cr_broodmother`) idles until then and fights from
    /// there (pass 563); with `DAO_IDLE_ANIMATION` set a hostile creature in combat state 1 idles too (off by default,
    /// `gaps/decisions.md`: the exe does not do it, and the Deep Roads chain stops with it). Not ported: the
    /// party: the exe idles it too (row 12), but with it the port loses `orz_deep_roads` (the hero dies in Caridin's Cross;
    /// without it the scenario ends as before, pass 635: the party's own rounds restart by the follower code). Not ported: the
    /// 'party-list flag 0x70f463fa' test (`0x71a530`) that skips the animation, the weapon draw or sheathing that
    /// `0x6a8580` queues instead when the drawn state is not the wanted one (a creature wanting its weapon out does not
    /// idle, `0x7c34c0`; pass 660 read it: it compares the drawn state `0x7c34c0` with the wanted byte `**(+0xc60)+10`
    /// and, when they differ, queues command 0x27 with int 0 = 1 draw or 2 sheathe and skips the idle; the port keeps
    /// one flag for both, so the gate cannot fire here), the extra animation 0x6f of the flag at `+0xb29`, and the timer's start value (not decoded:
    /// the port draws the first period when it first sees the creature idle).
    pub(crate) fn tick_idle(&mut self, now: Duration) {
        const RADIUS_SQ: f32 = 2500.0;
        let step_ms = self
            .ai
            .idle_last
            .map_or(0.0, |last| now.saturating_sub(last).as_secs_f32() * 1000.0);
        self.ai.idle_last = Some(now);
        // A cutscene's stage plays the actors.
        if self.game.cutscene.is_some() {
            return;
        }
        let party = self.party();
        let Some(&leader) = party.first() else { return };
        let combat_too = idle_animation_on();
        let mut idlers: Vec<ObjectId> = self
            .rules
            .creatures
            .iter()
            .filter(|(id, c)| (c.combat_state != 1 || combat_too) && !party.contains(id))
            .map(|(&id, _)| id)
            .collect();
        idlers.sort_by_key(|id| id.0);
        for id in idlers {
            let Some(at) = self
                .object(id)
                .filter(|o| !o.static_creature)
                .map(|o| o.position)
            else {
                continue;
            };
            if self.is_down(id)
                || self.game.cutscene_held.contains(&id)
                || self.current_command(id).is_some()
            {
                continue;
            }
            // The in-combat variant (switch): only a creature hostile to the leader, outside the party.
            if self
                .rules
                .creatures
                .get(&id)
                .is_some_and(|c| c.combat_state == 1)
                && (party.contains(&id) || self.hostility(id, leader) != Some(HOSTILE))
            {
                continue;
            }
            let near = party.iter().any(|&member| {
                self.object(member).is_some_and(|m| {
                    let (dx, dy) = (m.position[0] - at[0], m.position[1] - at[1]);
                    dx * dx + dy * dy < RADIUS_SQ
                })
            });
            // The exe skips the 50 m test for a creature whose AI level (`+0x2b0`, the value GetAILevel returns, 0x659de0)
            // is 2 or more: the test sits inside `if (level < 2)` at 0x6ab6e0. ponytail: the port's level is only the one a
            // script set (`SetAILevel`), the exe's own recomputed level is not ported.
            if !near && self.ai.ai_level(id) < 2 {
                continue;
            }
            let left = match self.ai.idle_ms.get(&id) {
                Some(&left) => left,
                None => self.draw_idle_period(id, leader),
            };
            let left = left - step_ms;
            if left >= 1.0 {
                self.ai.idle_ms.insert(id, left);
                continue;
            }
            let animation = 0x280 + self.idle_random(5);
            let seconds = match self.animation_entry_of(id, animation) {
                Some(entry) if entry.duration > 0.0 => entry.duration.min(MAX_ANIMATION_SECONDS),
                _ => crate::actions::DEFAULT_ANIMATION_SECONDS,
            };
            let command = crate::actions::new_command(
                crate::actions::CommandType::PlayAnimation,
                crate::actions::Body::Animate { animation, seconds },
            );
            {
                let mut c = command.borrow_mut();
                c.ints.insert(0, animation);
                c.ints.insert(2, 0);
            }
            self.add_command(id, &command, false, false, None);
            let next = self.draw_idle_period(id, leader);
            self.ai.idle_ms.insert(id, next);
        }
    }

    /// A draw in `0..max` from the idle stream. The idle animation's draws (`0x6a59d0`, `0x6a01e0`) are the C runtime's
    /// `rand()` in the exe, so they must not advance the script generator: that shifted every later `Random()` of the
    /// scripts (pass 565).
    fn idle_random(&mut self, max: i32) -> i32 {
        let rng = self
            .ai
            .idle_rng
            .get_or_insert_with(|| crate::rules::combat::Rng::seeded(IDLE_SEED));
        (rng.next_u64() % max.max(1) as u64) as i32
    }

    /// `0x6a59d0`: the milliseconds until `id`'s next idle animation, `round(f) + rand() % round(f)`.
    fn draw_idle_period(&mut self, id: ObjectId, leader: ObjectId) -> f32 {
        let row = if self.party().contains(&id) {
            "12"
        } else if self.hostility(id, leader) == Some(HOSTILE) {
            "13"
        } else {
            "14"
        };
        let rm = self.resources.clone();
        let base =
            crate::script::funcs_m2da::sheet_in(&mut self.script.twodas, &rm, 105, "globals")
                .and_then(|sheet| sheet.find_row("ID", row).map(|r| r.float(2usize)))
                .map_or(0, |f| f.round() as i32);
        if base <= 0 {
            return 0.0;
        }
        (base + self.idle_random(base)) as f32
    }

    /// Whether `attacker` has an attack on `target` in its command queue.
    pub(crate) fn is_attacking(&self, attacker: ObjectId, target: ObjectId) -> bool {
        self.command_queue(attacker).iter().any(|c| {
            matches!(c.borrow().body, crate::actions::Body::Attack { target: t } if t == target)
        })
    }

    /// The native event builder (0x6afcf0) stores the seen creature in the event target and object 0,
    /// and queues the event for the perceiver. rules_core case 25 reads hostility in integer 0 and
    /// exits before seeding threat when the seen creature's stealth value in integer 1 is nonzero.
    pub(crate) fn perception_appear_event(
        &mut self,
        perceiver: ObjectId,
        other: ObjectId,
    ) -> Event {
        let hostile = self.hostility(perceiver, other) == Some(HOSTILE);
        let mut ev = Event::new(EventType::PERCEPTION_APPEAR, ObjectId::INVALID, other)
            .delivered_to(perceiver);
        ev.caller = perceiver;
        ev.set_object(0, other);
        ev.set_int(0, hostile as i32);
        ev.set_int(1, self.game.int(other, "Stealth"));
        ev.set_int(2, 0);
        ev.set_int(3, 0);
        ev
    }

    /// The disappearing object is event target and object 0. The native sender at 0x6b8bb8
    /// stores hostility in the bool vector (+0xc), whereas APPEAR stores it in the int vector.
    fn perception_disappear_event(&mut self, perceiver: ObjectId, other: ObjectId) -> Event {
        let mut ev = Event::new(EventType::PERCEPTION_DISAPPEAR, ObjectId::INVALID, other)
            .delivered_to(perceiver);
        ev.caller = perceiver;
        ev.set_object(0, other);
        ev.variables.set(
            "event:b:0",
            nwscript::Variable::Int(i32::from(self.hostility(perceiver, other) == Some(HOSTILE))),
        );
        ev
    }

    /// The PERCEPTION_APPEAR a hostility change sends for a creature already in the perceiver's set (0x6b89b0 calls
    /// 0x6afcf0 with its third argument 1): the same event as [`World::perception_appear_event`] plus integer 2 = 1.
    /// rules_core case 25 (NCS 0x20C9) answers integer 2 by asking `IsObjectHostile(object 0, self)` again, stores it in
    /// integer 0, and then takes the combat path (0x21B3, `SetCombatState(self, 1)` at 0x2226) when it is hostile.
    pub(crate) fn perception_reappear_event(
        &mut self,
        perceiver: ObjectId,
        other: ObjectId,
    ) -> Event {
        let mut ev = self.perception_appear_event(perceiver, other);
        ev.set_int(2, 1);
        ev
    }

    /// A creature's group went from `old` to `new` (SetGroupId: creature vtable +0x170 = 0x6b8450, which stores the group
    /// at +0x3c0 and calls 0x6b8250). The perceived sets are NOT cleared. 0x6b8250 queues on the creature's own list
    /// (+0xc28) each member of its set whose group-pair hostility to `old` differs from the one to `new`, and on every
    /// other creature of the area that has this one in its set (0x8704d0 on its +0xc18) this creature, when the hostility
    /// of that creature's group to `old` differs from the one to `new`. The next updates send those APPEARs (integer 2 = 1).
    pub(crate) fn group_changed(&mut self, id: ObjectId, old: i32, new: i32) {
        if old == new {
            return;
        }
        let log = std::env::var_os("DAO_PERCEPTION_LOG").is_some();
        let mut members = self.ai.perceived_by(id);
        members.sort_by_key(|m| m.0);
        for member in members {
            let g = group_of(self, member);
            if (self.group_relation(old, g) == HOSTILE) != (self.group_relation(new, g) == HOSTILE)
            {
                if log {
                    eprintln!("[perception] group {old}->{new}: queue APPEAR {id:?} <- {member:?}");
                }
                self.ai.pending_appear.entry(id).or_default().push(member);
            }
        }
        let creatures: Vec<ObjectId> = self
            .objects_in_order()
            .into_iter()
            .filter(|&c| {
                c != id
                    && self.ai.perceives(c, id)
                    && self
                        .object(c)
                        .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
            })
            .collect();
        for c in creatures {
            let g = group_of(self, c);
            if (self.group_relation(g, old) == HOSTILE) != (self.group_relation(g, new) == HOSTILE)
            {
                if log {
                    eprintln!("[perception] group {old}->{new}: queue APPEAR {c:?} <- {id:?}");
                }
                self.ai.pending_appear.entry(c).or_default().push(id);
            }
        }
    }

    /// `SetGroupHostility(a, b, flag)` (0x65b9a0 -> 0x64c060). Equal groups, and a flag equal to the stored state (0 or
    /// 1; the compare is on the raw flag), change nothing. Otherwise the pair is stored (1 adds, anything else removes)
    /// and 0x64b750 walks the creatures of the player's area: each one whose group is `a` or `b` has its perceived
    /// creatures of the other group queued (0x6b8470 pushes them on the list at +0xc28), and its next perception update
    /// (0x6b89b0) sends each a PERCEPTION_APPEAR with integer 2 = 1 (see [`World::perception_reappear_event`]). That is
    /// the fresh APPEAR which puts an already-perceiving pair in combat when its groups turn hostile (the Dalish altar).
    pub(crate) fn set_group_hostility(&mut self, a: i32, b: i32, flag: i32) {
        if a == b {
            return;
        }
        let stored = self.script.group_hostility(a, b) == Some(HOSTILE);
        let log = std::env::var_os("DAO_PERCEPTION_LOG").is_some();
        if log {
            eprintln!("[perception] SetGroupHostility {a} {b} {flag} (was hostile {stored})");
        }
        if stored as i32 == flag {
            return;
        }
        self.script
            .factions
            .insert((a.min(b), a.max(b)), (flag == 1) as i32);
        let creatures: Vec<ObjectId> = self
            .objects_in_order()
            .into_iter()
            .filter(|&id| {
                self.object(id)
                    .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
            })
            .collect();
        for id in creatures {
            let group = group_of(self, id);
            let other = if group == a {
                b
            } else if group == b {
                a
            } else {
                continue;
            };
            let mut members = self.ai.perceived_by(id);
            members.sort_by_key(|m| m.0);
            for member in members {
                if group_of(self, member) == other {
                    if log {
                        eprintln!("[perception] queue APPEAR {id:?} <- {member:?}");
                    }
                    self.ai.pending_appear.entry(id).or_default().push(member);
                }
            }
        }
    }

    /// Recompute which creatures each due creature perceives. PERCEPTION_APPEAR and
    /// PERCEPTION_DISAPPEAR are queued for the perceiver in creation order. A creature is due once per
    /// [`PERCEPTION_INTERVAL`], at its phase, so the work of an update is spread over the frames.
    fn update_perception(&mut self, now: Duration) {
        // A static creature (Active 0 in the area) neither perceives nor is perceived
        let creatures: Vec<(ObjectId, Vec3)> = self
            .searchable_ids()
            .iter()
            .filter_map(|&id| {
                let object = self.object(id)?;
                (object.object_type & object_type::CREATURE != 0
                    && !object.static_creature
                    && !self.creature_dormant(id))
                    .then_some((id, object.position))
            })
            .collect();

        let mut due = Vec::new();
        for (me, &(id, _)) in creatures.iter().enumerate() {
            let next = self
                .ai
                .perception_due
                .entry(id)
                .or_insert_with(|| now + perception_phase(me));
            if *next <= now {
                while *next <= now {
                    *next += PERCEPTION_INTERVAL;
                }
                due.push(me);
            }
        }
        if due.is_empty() {
            return;
        }

        // The creatures by index, so that each perceiver's seen and before sets are flags over
        // `creatures` (the events below still go out in creation order).
        let index: HashMap<ObjectId, usize> = creatures
            .iter()
            .enumerate()
            .map(|(i, &(id, _))| (id, i))
            .collect();
        let mut seen = vec![false; creatures.len()];
        let mut before = vec![false; creatures.len()];
        let down: Vec<bool> = creatures.iter().map(|&(id, _)| self.is_down(id)).collect();
        for me in due {
            let (perceiver, at) = creatures[me];
            // A down creature runs no update, so its set stays as it is (0x6b89b0 tests the creature's state
            // before it reads the set, see the note on `down` below).
            if down[me] {
                continue;
            }
            // The list a hostility change filled is sent first (0x6b89b0), then emptied.
            for other in self
                .ai
                .pending_appear
                .remove(&perceiver)
                .unwrap_or_default()
            {
                if self.contains(other) {
                    let ev = self.perception_reappear_event(perceiver, other);
                    self.signal_event(ev, None);
                }
            }
            let range = self.perception_range(perceiver);
            let range2 = range * range;
            let loss2 = PERCEPTION_LOSS_RANGE * PERCEPTION_LOSS_RANGE;
            seen.fill(false);
            before.fill(false);
            let previous = self.ai.perceived.remove(&perceiver).unwrap_or_default();
            for other in &previous {
                if let Some(&i) = index.get(other) {
                    before[i] = true;
                }
            }
            let eye = [at[0], at[1], at[2] + EYE_HEIGHT];
            for (i, &(_, pos)) in creatures.iter().enumerate() {
                // A down creature is never seen, so one already perceived is dropped (DISAPPEAR). The engine's
                // keep test (0x6a8d60) drops a target whose state at +0x1d0 is set; `down` is the port's proxy.
                if i == me || down[i] {
                    continue;
                }
                let d2 = dist2(at, pos);
                // A creature not yet perceived needs the range (3D: 0x6b8540 sums dx, dy and dz squared) and a clear
                // line between the eyes (0x67c530). One already perceived stays until it is PERCEPTION_LOSS_RANGE away
                // in the XY plane (0x6a8d60 measures with 0x67a000, whose SUBPS result is read at lanes x and y only).
                seen[i] = if before[i] {
                    let (dx, dy) = (at[0] - pos[0], at[1] - pos[1]);
                    dx * dx + dy * dy < loss2
                } else {
                    // 0x6b8873 calls the pair hostility test. Only a hostile needs a clear
                    // line and the stealth check. Survival tracking never inserts a hostile here.
                    d2 <= range2
                        && (self.hostility(perceiver, creatures[i].0) != Some(HOSTILE)
                            || !self.is_stealthy(creatures[i].0)
                                && (self.line_clear(eye, [pos[0], pos[1], pos[2] + EYE_HEIGHT])
                                    || self.segment_through_locked_door(
                                        eye,
                                        [pos[0], pos[1], pos[2] + EYE_HEIGHT],
                                    )))
                };
            }

            // A member that is no longer active (SetObjectActive 0, GetObjectActive is the keep test's `+0x6c` gate) is not
            // in `creatures`: the keep test fails for it and it leaves the set with a DISAPPEAR.
            let mut inactive: Vec<ObjectId> = previous
                .iter()
                .copied()
                .filter(|o| !index.contains_key(o) && self.contains(*o))
                .collect();
            inactive.sort_by_key(|o| o.0);
            for other in inactive {
                let event = self.perception_disappear_event(perceiver, other);
                self.signal_event(event, None);
            }
            let log = std::env::var_os("DAO_PERCEPTION_LOG").is_some();
            if log {
                // Each hostile creature within the range plus 10 m: its distance, its range and the line test, so a
                // creature that does not perceive its enemy shows which test failed (DAO_PERCEPTION_LOG).
                for (i, &(other, pos)) in creatures.iter().enumerate() {
                    if i == me || down[i] || self.hostility(perceiver, other) != Some(HOSTILE) {
                        continue;
                    }
                    let d = dist2(at, pos).sqrt();
                    if d > range + 10.0 {
                        continue;
                    }
                    let to = [pos[0], pos[1], pos[2] + EYE_HEIGHT];
                    let clear = self.line_clear(eye, to);
                    let dir = [to[0] - eye[0], to[1] - eye[1], to[2] - eye[2]];
                    let len = dist2([0.0; 3], dir).sqrt();
                    // `line_all`: the same line against every shape, whatever its tags (the port's test
                    // before pass 270), for the census of what the sight mask changes.
                    let (hit, line_all) = self
                        .area_collision()
                        .map(|c| {
                            (
                                c.ray_cast_groups(eye, dir, group::SIGHT)
                                    .map(|h| (h.distance, h.point)),
                                c.ray_cast(eye, dir)
                                    .is_none_or(|h| h.distance >= len - 1e-3),
                            )
                        })
                        .unwrap_or((None, true));
                    eprintln!(
                        "[perception] {perceiver:?} -> {other:?} d={d:.1} range={range:.1} line={clear} line_all={line_all} seen={} before={} eye={:.1},{:.1},{:.1} to={:.1},{:.1},{:.1} hit={hit:?}",
                        seen[i], before[i], eye[0], eye[1], eye[2], to[0], to[1], to[2]
                    );
                }
            }
            for (i, &(other, _)) in creatures.iter().enumerate() {
                if seen[i] && !before[i] {
                    if log {
                        eprintln!("[perception] APPEAR {perceiver:?} <- {other:?}");
                    }
                    let ev = self.perception_appear_event(perceiver, other);
                    self.signal_event(ev, None);
                    self.sighted_bark(perceiver, other);
                } else if before[i] && !seen[i] {
                    if log {
                        eprintln!("[perception] DISAPPEAR {perceiver:?} <- {other:?}");
                    }
                    let event = self.perception_disappear_event(perceiver, other);
                    self.signal_event(event, None);
                }
            }
            if seen.contains(&true) {
                let now_seen: HashSet<ObjectId> = creatures
                    .iter()
                    .zip(&seen)
                    .filter(|(_, &s)| s)
                    .map(|(&(other, _), _)| other)
                    .collect();
                self.ai.perceived.insert(perceiver, now_seen);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn tick_roam_for_test(&mut self) {
        self.tick_roam();
    }

    /// Send ROAM_DIST_EXCEEDED (97) to a creature that has gone beyond its roam radius from its
    /// roam location, once until it is back inside. Which condition the engine uses is not
    /// verified: the event handler (`creature_core` 0x1D58) clears the commands and walks the
    /// creature back to `GetRoamLocation`, so this fires on the distance alone.
    pub(crate) fn tick_roam(&mut self) {
        let mut ids: Vec<ObjectId> = self.ai.roam.keys().copied().collect();
        ids.sort_by_key(|id| id.0);
        for id in ids {
            let roam = self.ai.roam(id);
            let (Some(home), true) = (roam.location, roam.radius > 0.0) else {
                continue;
            };
            let Some(at) = self.object(id).map(|o| o.position) else {
                continue;
            };
            let out = dist2(at, home) > roam.radius * roam.radius;
            if out && !roam.exceeded {
                let r = self.ai.roam_mut(id);
                r.exceeded = true;
                r.sent += 1;
                self.fire(id, EventType::ROAM_DIST_EXCEEDED, ObjectId::INVALID);
            } else if !out && roam.exceeded {
                self.ai.roam_mut(id).exceeded = false;
            }
        }
    }

    /// Queue a HEARTBEAT2 for each heartbeat that is due, in object id order. A heartbeat that
    /// is behind by more than one interval fires once, then waits a full interval.
    fn tick_heartbeats(&mut self, now: Duration) {
        let mut due: Vec<ObjectId> = self
            .ai
            .heartbeats
            .iter()
            .filter(|(_, hb)| hb.next <= now)
            .map(|(&id, _)| id)
            .collect();
        due.sort_by_key(|id| id.0);
        for id in due {
            let Some(hb) = self.ai.heartbeats.get_mut(&id) else {
                continue;
            };
            hb.next = now + hb.interval;
            if self.contains(id) {
                self.signal_event(
                    Event::new(EventType::HEARTBEAT2, ObjectId::INVALID, id),
                    None,
                );
            }
        }
    }
}

/// One creature of the list GetClusterCenter looks at.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClusterCandidate {
    pub position: Vec3,
    /// The creature's virtual `+0x1d0` is not 1 (it has health).
    pub alive: bool,
    /// Hostile to the caster (`0x64b900`).
    pub hostile: bool,
}

fn distance(a: Vec3, b: Vec3) -> f32 {
    ((a[0] - b[0]) * (a[0] - b[0]) + (a[1] - b[1]) * (a[1] - b[1]) + (a[2] - b[2]) * (a[2] - b[2]))
        .sqrt()
}

/// The search of `GetClusterCenter` (handler 0x671980, pass 478), over the creature list in the exe's order. For every
/// living candidate `i` hostile to the caster it builds a cluster: every living candidate `j` within `radius` of `i`
/// (`j == i` and `j` at distance 0 join without more tests) that is also within `radius` of the cluster's members
/// (`0x671eb8`). A member that is not hostile to the caster counts as a friend. The cluster qualifies when its hostile
/// count reaches `minimum` and its net count (hostile minus friends) is not below the best so far; then a roll
/// (`random % 100 >= friends * percent`) decides, and the winner is the last qualifier. The answer is the winner's
/// index and the center of its members (0x672069), or None for no winner or a winner at index 0 (0x672043 tests
/// `index > 0`).
///
/// Quirks kept from the exe: the distance table is filled only for the rows of candidates that were processed (an
/// unfilled entry reads 0, so such a member never blocks); for a member after `i` in the list the exe measures from `i`
/// to that member, not from `j` (0x671f08); the friend flags are set by candidate index but read by position in the
/// member list (0x672074), so the sum may include friends, and the divisor is the count of hostile members.
pub(crate) fn cluster_search(
    candidates: &[ClusterCandidate],
    radius: f32,
    minimum: i32,
    percent: i32,
    mut roll: impl FnMut() -> u32,
) -> Option<(usize, Vec3)> {
    let n = candidates.len();
    let mut table = vec![vec![0.0f32; n]; n];
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut friends = vec![0i32; n];
    let mut flags = vec![vec![false; n]; n];
    let mut best_net = -1i32;
    let mut best: i64 = -1;
    for i in 0..n {
        if !candidates[i].hostile || !candidates[i].alive {
            continue;
        }
        for j in 0..n {
            let d = if j == i {
                table[i][i] = 0.0;
                0.0
            } else if !candidates[j].alive {
                continue;
            } else if j < i && table[j][i] != 0.0 {
                table[j][i]
            } else {
                let d = distance(candidates[i].position, candidates[j].position);
                table[i][j] = d;
                d
            };
            if radius < d {
                continue;
            }
            if d > 0.0 {
                let blocked = members[i].iter().any(|&m| {
                    let to_member = if m > i {
                        distance(candidates[i].position, candidates[m].position)
                    } else {
                        table[m][j]
                    };
                    radius < to_member
                });
                if blocked {
                    continue;
                }
            }
            members[i].push(j);
            if !candidates[j].hostile {
                friends[i] += 1;
                flags[i][j] = true;
            }
        }
        let hostile_members = members[i].len() as i32 - friends[i];
        if hostile_members < minimum {
            continue;
        }
        let net = hostile_members - friends[i];
        if net < best_net {
            continue;
        }
        let chance = (roll() % 100) as i32;
        if chance < friends[i].wrapping_mul(percent) {
            continue;
        }
        best_net = net;
        best = i as i64;
    }
    if best <= 0 {
        return None;
    }
    let best = best as usize;
    let mut sum = [0.0f32; 3];
    for (k, &member) in members[best].iter().enumerate() {
        if !flags[best][k] {
            for (axis, total) in sum.iter_mut().enumerate() {
                *total += candidates[member].position[axis];
            }
        }
    }
    let count = (members[best].len() as i32 - friends[best]) as f32;
    Some((best, [sum[0] / count, sum[1] / count, sum[2] / count]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::{Collision, NavGrid, NavMesh};
    use crate::world::{test_world, Object};

    fn id(n: u32) -> ObjectId {
        ObjectId(n)
    }

    #[test]
    fn forgetting_an_object_drops_every_entry_that_names_it() {
        let mut ai = AiState::default();
        let (a, b, c) = (id(1), id(2), id(3));
        ai.add_listener(a, EventType::SPAWN, b);
        ai.add_listener(b, EventType::SPAWN, a);
        ai.perceived.entry(a).or_default().insert(b);
        ai.perceived.entry(c).or_default().insert(b);
        ai.add_threat(a, b, 2.0);
        ai.add_threat(c, b, 2.0);
        ai.set_cooldown(b, 7, "", Some(Duration::from_secs(9)));
        ai.start_heartbeat(b, Duration::from_secs(1), Duration::ZERO);

        ai.forget(b);
        assert!(ai.listeners_of(a, EventType::SPAWN).is_empty());
        assert!(ai.listeners_of(b, EventType::SPAWN).is_empty());
        assert!(!ai.perceives(a, b) && !ai.perceives(c, b));
        assert_eq!(ai.threat_value(a, b), 0.0);
        assert!(ai.threat_ranked(c).is_empty());
        assert!(!ai.cooldown_running(b, 7, Duration::ZERO));
        assert!(ai.heartbeats.is_empty());
    }

    #[test]
    fn threat_ranks_by_value_then_order_added_and_clamps_at_zero() {
        let mut ai = AiState::default();
        let owner = id(10);
        ai.add_threat(owner, id(5), 3.0);
        ai.add_threat(owner, id(4), 3.0);
        ai.add_threat(owner, id(6), 9.0);
        // Equal values keep the order they were added in (the insertion sort of 0x741610), not the lower id first.
        assert_eq!(
            ai.threat_ranked(owner),
            vec![(id(6), 9.0), (id(5), 3.0), (id(4), 3.0)]
        );
        // A total below zero is zero, and the entry stays (handler 0x741d80).
        ai.add_threat(owner, id(6), -20.0);
        assert_eq!(ai.threat_value(owner, id(6)), 0.0);
        assert_eq!(ai.threat_ranked(owner).len(), 3);
        // An entry that climbs back to a tie goes behind the equal ones already there.
        ai.add_threat(owner, id(6), 3.0);
        assert_eq!(ai.threat_ranked(owner)[0].0, id(5));
    }

    #[test]
    fn the_threat_table_refuses_a_weaker_newcomer_at_five_and_grows_to_six() {
        let mut ai = AiState::default();
        let owner = id(10);
        for n in 1..=5 {
            ai.add_threat(owner, id(n), n as f32 * 10.0);
        }
        ai.add_threat(owner, id(6), 5.0);
        assert_eq!(ai.threat_ranked(owner).len(), 5);
        assert_eq!(ai.threat_value(owner, id(6)), 0.0);
        // A newcomer that is not below the fifth entry is kept, and the exe does not trim a table of five (0x741e9f).
        ai.add_threat(owner, id(7), 25.0);
        assert_eq!(ai.threat_ranked(owner).len(), 6);
        assert_eq!(ai.threat_value(owner, id(1)), 10.0);
        assert_eq!(ai.threat_value(owner, id(7)), 25.0);
        // At six the weakest check is off (0x741e13 tests for exactly five): any newcomer is added, then the SIXTH
        // entry is erased, so the weakest survives.
        ai.add_threat(owner, id(8), 1.0);
        let ranked = ai.threat_ranked(owner);
        assert_eq!(ranked.len(), 6);
        assert_eq!(ranked.last().copied(), Some((id(8), 1.0)));
        assert_eq!(ai.threat_value(owner, id(1)), 0.0);
        assert_eq!(ai.threat_value(owner, id(2)), 20.0);
    }

    #[test]
    fn tactics_are_set_within_the_count_only() {
        let mut ai = AiState::default();
        let owner = id(1);
        assert!(!ai.set_tactic(owner, 0, Tactic::default()));
        ai.set_tactic_count(owner, 2);
        let t = Tactic {
            enabled: true,
            target_type: 1,
            condition: 2,
            command: 3,
            command_param: 4,
            command_item: 0,
            ..Default::default()
        };
        assert!(ai.set_tactic(owner, 1, t));
        assert!(!ai.set_tactic(owner, 2, t));
        assert!(!ai.set_tactic(owner, -1, t));
        assert_eq!(ai.tactic(owner, 1), Some(t));
        assert_eq!(ai.tactic(owner, 0), Some(Tactic::blank()));
        assert!(ai.presets[&owner]
            .custom
            .iter()
            .all(|slot| slot == &[Tactic::blank(); 2]));
        assert_eq!(ai.tactic(owner, 2), None);
        ai.set_tactic_count(owner, 1000);
        assert_eq!(ai.tactics(owner).len(), MAX_TACTICS);
    }

    #[test]
    fn cooldowns_run_out_at_their_end_time() {
        let mut ai = AiState::default();
        let owner = id(1);
        ai.set_cooldown(owner, 4, "", Some(Duration::from_secs(10)));
        assert!(ai.cooldown_running(owner, 4, Duration::from_secs(9)));
        assert!(!ai.cooldown_running(owner, 4, Duration::from_secs(10)));
        assert_eq!(
            ai.cooldown_remaining(owner, 4, "", Duration::from_secs(7)),
            Duration::from_secs(3)
        );
        assert_eq!(
            ai.cooldown_remaining(owner, 4, "other", Duration::from_secs(7)),
            Duration::ZERO
        );
        ai.set_cooldown(owner, 4, "", None);
        assert!(!ai.cooldown_running(owner, 4, Duration::ZERO));
    }

    #[test]
    fn a_named_item_timer_shares_its_remaining_time_across_tag_case() {
        let mut ai = AiState::default();
        let owner = id(1);
        ai.set_cooldown(
            owner,
            200010,
            "gen_im_qck_health_101",
            Some(Duration::from_secs(61)),
        );
        ai.set_cooldown(
            owner,
            200010,
            "GEN_IM_QCK_HEALTH_101",
            Some(Duration::from_secs(62)),
        );
        assert_eq!(
            ai.cooldown_remaining(owner, 200010, "gen_im_qck_health_101", Duration::ZERO),
            Duration::from_secs(62)
        );
        ai.set_cooldown(owner, 200010, "Gen_Im_Qck_Health_101", None);
        assert!(!ai.cooldown_running(owner, 200010, Duration::ZERO));
    }

    #[test]
    fn a_change_of_combat_state_signals_no_combat_end_by_itself() {
        // COMBAT_END is signalled by the scripts that end a combat (creature_core's DISAPPEAR path, 0x9AB5, after
        // SetCombatState(0)). The port used to signal one more from its own check, so a second end followed every
        // end (pass 154). The state change alone sends nothing.
        let mut world = test_world();
        world.set_perception(false);
        let pc = world.create_fake_pc();
        world.ensure_creature(pc);
        world.rules.creatures.get_mut(&pc).unwrap().combat_state = 1;
        world.tick(0.1);
        world.rules.creatures.get_mut(&pc).unwrap().combat_state = 0;
        world.tick(0.1);
        world.tick(0.1);
        let ends = world
            .dispatched
            .iter()
            .filter(|(id, ty)| *id == pc && *ty == EventType::COMBAT_END)
            .count();
        assert_eq!(ends, 0);
    }

    #[test]
    fn a_wall_between_two_points_blocks_the_line() {
        // A vertical wall at x = 5, spanning y in [-5, 5] and z in [0, 10].
        let wall =
            Collision::from_triangles(vec![[[5.0, -5.0, 0.0], [5.0, 5.0, 0.0], [5.0, 0.0, 10.0]]]);
        let eye = [0.0, 0.0, 1.5];
        // The wall is 5 m away: a 10 m line runs into it, a 4 m line stops short of it.
        assert!(!clear_along(&wall, eye, [10.0, 0.0, 0.0], 10.0));
        assert!(clear_along(&wall, eye, [4.0, 0.0, 0.0], 4.0));
        // Off to the side of the wall's triangle the ray passes it.
        assert!(clear_along(&wall, [0.0, 8.0, 1.5], [10.0, 0.0, 0.0], 10.0));
    }

    #[test]
    fn only_shapes_tagged_static_or_placeable_block_sight() {
        // The same wall at x = 5 with different tags: the exe's sight query has the flag word 0x24
        // (static geometry 0x20 | placeables 0x04), so a shape with neither tag (a walk-only
        // blocker, water, a terrain wall, a creature) lets the line through.
        let wall = [[5.0, -5.0, 0.0], [5.0, 5.0, 0.0], [5.0, 0.0, 10.0]];
        let eye = [0.0, 0.0, 1.5];
        let blocked = |tags: u32| {
            let c = Collision::from_triangles_with_groups(vec![(wall, tags)]);
            !clear_along(&c, eye, [10.0, 0.0, 0.0], 10.0)
        };
        assert!(blocked(group::STATICGEOMETRY));
        assert!(blocked(group::PLACEABLES));
        assert!(blocked(group::STATICGEOMETRY | group::NONWALKABLE));
        assert!(blocked(group::ALL));
        assert!(!blocked(group::NONWALKABLE));
        assert!(!blocked(group::WALKABLE));
        assert!(!blocked(
            group::CREATURES | group::WATER | group::TERRAIN_WALL
        ));
        assert!(!blocked(0));
    }

    #[test]
    fn line_of_sight_is_clear_with_no_navmesh() {
        let mut world = test_world();
        assert!(world.line_clear([0.0; 3], [100.0, 0.0, 0.0]));
    }

    #[test]
    fn line_of_sight_uses_the_area_collision() {
        let mut world = test_world();
        let wall =
            Collision::from_triangles(vec![[[5.0, -5.0, 0.0], [5.0, 5.0, 0.0], [5.0, 0.0, 10.0]]]);
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]);
        world.set_navmesh(NavMesh::from_parts(grid, wall));
        assert!(!world.line_clear([0.0, 0.0, 1.5], [10.0, 0.0, 1.5]));
        assert!(world.line_clear([0.0, 0.0, 1.5], [4.0, 0.0, 1.5]));
    }

    #[test]
    fn two_creatures_in_range_perceive_each_other_once() {
        let mut world = test_world();
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.object_mut(b).unwrap().position = [3.0, 0.0, 0.0];
        // Each creature's first update is within PERCEPTION_FIRST_SPREAD of its first sighting:
        // both appear to each other by then, and after that nothing changes.
        let mut appeared = 0;
        for _ in 0..50 {
            appeared += world.tick(0.05);
        }
        assert_eq!(appeared, 2);
        assert!(world.ai.perceives(a, b) && world.ai.perceives(b, a));
        assert_eq!(world.tick(PERCEPTION_INTERVAL.as_secs_f32()), 0);
    }

    #[test]
    fn a_wall_between_two_creatures_stops_them_perceiving_each_other() {
        let mut world = test_world();
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.script.state.cache_group(a, 1);
        world.script.state.cache_group(b, 2);
        world.script.factions.insert((1, 2), HOSTILE);
        world.object_mut(b).unwrap().position = [10.0, 0.0, 0.0];
        // The wall at x = 5 is 5 m from each creature, in range, and crosses the line between their eyes.
        let wall =
            Collision::from_triangles(vec![[[5.0, -5.0, 0.0], [5.0, 5.0, 0.0], [5.0, 0.0, 10.0]]]);
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]);
        world.set_navmesh(NavMesh::from_parts(grid, wall));
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(!world.ai.perceives(a, b) && !world.ai.perceives(b, a));
        // With no wall in the way, each creature perceives the other on its next update.
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]);
        world.set_navmesh(NavMesh::from_parts(
            grid,
            Collision::from_triangles(Vec::new()),
        ));
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(world.ai.perceives(a, b) && world.ai.perceives(b, a));
    }

    /// The nonvisual branch in 0x6b88e8 updates the Survival list alone. Combat does not bypass sight.
    #[test]
    fn a_fighting_creature_behind_a_wall_does_not_trigger_perception() {
        let mut world = test_world();
        let mut rows = HashMap::default();
        rows.insert(PERCEPTION_CLASS_PLAYER, (35.0, 30.0));
        world.ai.ranges = Some(PerceptionRanges { rows });
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.script.state.cache_group(a, 1);
        world.script.state.cache_group(b, 2);
        world.script.factions.insert((1, 2), HOSTILE);
        world.object_mut(b).unwrap().position = [10.0, 0.0, 0.0];
        let wall =
            Collision::from_triangles(vec![[[5.0, -5.0, 0.0], [5.0, 5.0, 0.0], [5.0, 0.0, 10.0]]]);
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]);
        world.set_navmesh(NavMesh::from_parts(grid, wall));
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(!world.ai.perceives(a, b), "quiet: the wall hides it");
        assert!(world.ensure_creature(b));
        world.rules.creatures.get_mut(&b).unwrap().combat_state = 1;
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(!world.ai.perceives(a, b));
        assert!(!world
            .dispatched
            .contains(&(a, EventType::PERCEPTION_APPEAR)));
        // Friendly creatures within the ordinary radius bypass the hostile LOS branch.
        world.script.factions.remove(&(1, 2));
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(world.ai.perceives(a, b));
    }

    #[test]
    fn a_perceived_creature_stays_out_to_sixty_metres_without_a_line() {
        let mut world = test_world();
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.object_mut(b).unwrap().position = [40.0, 0.0, 0.0];
        let wall =
            Collision::from_triangles(vec![[[5.0, -5.0, 0.0], [5.0, 5.0, 0.0], [5.0, 0.0, 10.0]]]);
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]);
        world.set_navmesh(NavMesh::from_parts(grid, wall));
        world.ai.set_perceived_for_tests(a, &[b]);
        let disappeared = |world: &World| {
            world
                .dispatched
                .iter()
                .filter(|(id, ty)| *id == a && *ty == EventType::PERCEPTION_DISAPPEAR)
                .count()
        };
        // 40 m, behind the wall: still perceived, since the line test only applies to a new sighting.
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(world.ai.perceives(a, b));
        assert_eq!(disappeared(&world), 0);
        // Past PERCEPTION_LOSS_RANGE: lost, with one PERCEPTION_DISAPPEAR.
        world.object_mut(b).unwrap().position = [70.0, 0.0, 0.0];
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(!world.ai.perceives(a, b));
        assert_eq!(disappeared(&world), 1);
    }

    #[test]
    fn the_loss_range_ignores_height() {
        let mut world = test_world();
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        // 59 m apart in the plane, 20 m above: 62 m in 3D, still inside the loss range (0x6a8d60 uses 0x67a000, XY only).
        world.object_mut(b).unwrap().position = [59.0, 0.0, 20.0];
        world.ai.set_perceived_for_tests(a, &[b]);
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(world.ai.perceives(a, b));
    }

    #[test]
    fn a_down_creature_is_dropped_from_the_perceived_set() {
        let mut world = test_world();
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.object_mut(b).unwrap().position = [3.0, 0.0, 0.0];
        world.ai.set_perceived_for_tests(a, &[b]);
        world.set_dying_for_tests(b, a);
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(!world.ai.perceives(a, b));
        let dropped = world
            .dispatched
            .iter()
            .filter(|(id, ty)| *id == a && *ty == EventType::PERCEPTION_DISAPPEAR)
            .count();
        assert_eq!(dropped, 1);
    }

    #[test]
    fn a_perception_phase_does_not_depend_on_object_ids() {
        // Objects made before the creatures (a sound object, a placeable) move every later object id. The phase of a
        // creature's perception updates is its rank among the creatures, so the same creatures keep the same phases.
        fn phases(extra_objects: usize) -> Vec<Duration> {
            let mut world = test_world();
            for _ in 0..extra_objects {
                world.insert(Object::new(object_type::WAYPOINT, "pad"));
            }
            let ids: Vec<ObjectId> = (0..5).map(|_| world.create_fake_pc()).collect();
            world.tick(0.05);
            ids.iter().map(|id| world.ai.perception_due[id]).collect()
        }
        let plain = phases(0);
        assert_eq!(plain, phases(46));
        assert_eq!(plain, phases(1000));
        assert!(
            plain.windows(2).any(|pair| pair[0] != pair[1]),
            "the phases are spread"
        );
    }

    #[test]
    fn a_down_creature_runs_no_perception_update() {
        let mut world = test_world();
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.object_mut(b).unwrap().position = [3.0, 0.0, 0.0];
        world.ai.set_perceived_for_tests(a, &[b]);
        world.set_dying_for_tests(a, b);
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(world.ai.perceives(a, b));
    }

    #[test]
    fn a_read_of_a_creature_does_not_load_its_record() {
        // The logging read (DAO_COMBAT_LOG) must not load a creature: loading makes its gear, which takes object ids.
        let mut world = test_world();
        let pc = world.create_fake_pc();
        assert!(!world.rules.creatures.contains_key(&pc));
        let health = crate::rules::tables::HEALTH;
        assert_eq!(world.creature_property_read(pc, health, 3), 0.0);
        assert!(!world.rules.creatures.contains_key(&pc));
    }

    /// Two creatures in groups 7 and 8 that already perceive each other (the set seeded, as after a talk).
    fn perceiving_pair(world: &mut World) -> (ObjectId, ObjectId) {
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.object_mut(b).unwrap().position = [3.0, 0.0, 0.0];
        world.script.state.cache_group(a, 7);
        world.script.state.cache_group(b, 8);
        world.ai.set_perceived_for_tests(a, &[b]);
        world.ai.set_perceived_for_tests(b, &[a]);
        (a, b)
    }

    fn appears(world: &World, who: ObjectId) -> usize {
        world
            .dispatched
            .iter()
            .filter(|(id, ty)| *id == who && *ty == EventType::PERCEPTION_APPEAR)
            .count()
    }

    #[test]
    fn a_hostility_change_fires_appear_again_for_a_perceived_pair() {
        // SetGroupHostility (0x65b9a0 -> 0x64c060 -> 0x64b750 -> 0x6b8470) queues each perceived creature of the other
        // group on the perceiver's list at +0xc28; the next update (0x6b89b0) sends APPEAR for it (0x6afcf0, integer 2 = 1).
        let mut world = test_world();
        let (a, b) = perceiving_pair(&mut world);
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert_eq!((appears(&world, a), appears(&world, b)), (0, 0));
        world.set_group_hostility(7, 8, 1);
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert_eq!((appears(&world, a), appears(&world, b)), (1, 1));
        // The list is cleared once it is sent.
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert_eq!((appears(&world, a), appears(&world, b)), (1, 1));
    }

    #[test]
    fn a_group_change_re_sends_appear_only_for_pairs_whose_hostility_changed() {
        // SetGroupId (vtable +0x170 -> 0x6b8450 -> 0x6b8250) does not clear the set: it queues each member whose
        // hostility to the old and to the new group differs, and each perceiver that has this creature in its set.
        let mut world = test_world();
        let (a, b) = perceiving_pair(&mut world);
        let c = world.create_fake_pc();
        world.object_mut(c).unwrap().position = [0.0, 3.0, 0.0];
        world.script.state.cache_group(c, 9);
        world.ai.set_perceived_for_tests(a, &[b, c]);
        world.ai.set_perceived_for_tests(b, &[a, c]);
        world.ai.set_perceived_for_tests(c, &[a, b]);
        world.script.factions.insert((7, 8), 0);
        // a moves from group 7 to group 3, which is hostile to b's group 8 but not to c's group 9.
        world.script.factions.insert((3, 8), 1);
        world.script.state.cache_group(a, 3);
        world.group_changed(a, 7, 3);
        for _ in 0..50 {
            world.tick(0.05);
        }
        // a hears of b (its hostility changed) and b hears of a; c is unchanged either way.
        assert_eq!(appears(&world, a), 1);
        assert_eq!(appears(&world, b), 1);
        assert_eq!(appears(&world, c), 0);
        assert!(world.ai.perceives(a, b) && world.ai.perceives(a, c));
    }

    #[test]
    fn an_unchanged_hostility_or_another_group_fires_nothing() {
        let mut world = test_world();
        let (a, b) = perceiving_pair(&mut world);
        // Same group: ignored. Hostile again while hostile: no change (0x64c060 compares the stored state).
        world.set_group_hostility(7, 7, 1);
        world.set_group_hostility(7, 8, 1);
        for _ in 0..50 {
            world.tick(0.05);
        }
        let first = (appears(&world, a), appears(&world, b));
        world.set_group_hostility(8, 7, 1);
        // A pair of other groups queues nothing for a and b.
        world.set_group_hostility(3, 4, 1);
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert_eq!((appears(&world, a), appears(&world, b)), first);
    }

    #[test]
    fn the_hostility_appear_carries_integer_two_and_the_hostility() {
        let mut world = test_world();
        let (a, b) = perceiving_pair(&mut world);
        world.set_group_hostility(7, 8, 1);
        let int = |ev: &Event, n: i32| ev.variables.get(&format!("event:i:{n}")).cloned();
        let ev = world.perception_reappear_event(a, b);
        assert_eq!(int(&ev, 2), Some(nwscript::Variable::Int(1)));
        assert_eq!(int(&ev, 0), Some(nwscript::Variable::Int(1)));
        world.set_group_hostility(7, 8, 0);
        let ev = world.perception_reappear_event(a, b);
        assert_eq!(int(&ev, 0), Some(nwscript::Variable::Int(0)));
        assert_eq!(int(&ev, 2), Some(nwscript::Variable::Int(1)));
    }

    #[test]
    fn a_member_made_inactive_is_dropped_with_a_disappear() {
        // The keep test (0x6a8d60) fails for a target whose GetObjectActive (vcall +0x6c) is not 1, so 0x6b89b0 removes it
        // from the set and sends PERCEPTION_DISAPPEAR. The Dalish altar relies on it: Zathrian's combat ends when the
        // wolf, the golems and the shade are deactivated.
        let mut world = test_world();
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.object_mut(b).unwrap().position = [3.0, 0.0, 0.0];
        world.ai.set_perceived_for_tests(a, &[b]);
        world.object_mut(b).unwrap().static_creature = true;
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(!world.ai.perceives(a, b));
        let dropped = world
            .dispatched
            .iter()
            .filter(|(id, ty)| *id == a && *ty == EventType::PERCEPTION_DISAPPEAR)
            .count();
        assert_eq!(dropped, 1);
    }

    #[test]
    fn a_static_creature_is_neither_perceived_nor_perceives() {
        let mut world = test_world();
        let a = world.create_fake_pc();
        let rat = world.create_fake_pc();
        world.object_mut(rat).unwrap().position = [3.0, 0.0, 0.0];
        // The area marks the rat inactive (Active 0): it is static until SetObjectActive
        world.object_mut(rat).unwrap().static_creature = true;
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(!world.ai.perceives(a, rat) && !world.ai.perceives(rat, a));
        world.object_mut(rat).unwrap().static_creature = false;
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(world.ai.perceives(a, rat) && world.ai.perceives(rat, a));
    }

    #[test]
    fn leaving_the_range_fires_disappear_at_the_next_update() {
        let mut world = test_world();
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.object_mut(b).unwrap().position = [3.0, 0.0, 0.0];
        let mut appeared = 0;
        for _ in 0..50 {
            appeared += world.tick(0.05);
        }
        assert_eq!(appeared, 2);
        world.object_mut(b).unwrap().position = [500.0, 0.0, 0.0];
        // Each creature's next update falls within one interval, so both lose each other within
        // it: two DISAPPEAR events, and the perception sets are empty after that.
        let mut lost = 0;
        for _ in 0..10 {
            lost += world.tick(0.05);
        }
        assert_eq!(lost, 2);
        assert!(!world.ai.perceives(a, b));
    }

    #[test]
    fn perception_class_selects_a_row_of_ranges_gda() {
        // The shipped rows 8 to 15 (id, primary, secondary), all of RangeType 1.
        let mut ranges = PerceptionRanges::default();
        for (id, primary, secondary) in [
            (8, 10.0, 10.0),
            (9, 30.0, 20.0),
            (10, 40.0, 30.0),
            (11, 30.0, 30.0),
            (12, 35.0, 30.0),
            (13, 30.0, 20.0),
            (14, 5.0, 5.0),
            (15, 40.0, 30.0),
        ] {
            ranges.rows.insert(id, (primary, secondary));
        }
        assert_eq!(ranges.range(14), 5.0);
        assert_eq!(ranges.range(10), 40.0);
        assert_eq!(ranges.class(9), Some((30.0, 20.0)));
        // An unknown class falls back to the default row; an empty table to the constant.
        assert_eq!(ranges.range(99), 30.0);
        assert_eq!(PerceptionRanges::default().range(9), PERCEPTION_RANGE);
    }

    #[test]
    fn heartbeats_fire_once_per_interval_until_ended() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let far = world.create_fake_pc();
        world.object_mut(far).unwrap().position = [1000.0, 0.0, 0.0];
        let now = world.now();
        world.ai.start_heartbeat(pc, Duration::from_secs(1), now);
        // Perception runs on the first tick too, but nothing is in range.
        assert_eq!(world.tick(0.5), 0);
        assert_eq!(world.tick(0.5), 1);
        assert_eq!(world.tick(0.5), 0);
        assert_eq!(world.tick(0.5), 1);
        world.ai.stop_heartbeat(pc);
        assert_eq!(world.tick(5.0), 0);
    }

    #[test]
    fn listeners_get_a_copy_of_the_event_when_it_is_dispatched() {
        let mut world = test_world();
        let target = world.create_fake_pc();
        let listener = world.create_fake_pc();
        world.object_mut(target).unwrap().position = [0.0; 3];
        world.object_mut(listener).unwrap().position = [1000.0, 0.0, 0.0];
        world.ai.add_listener(target, EventType::DAMAGED, listener);
        world.signal_event(
            Event::new(EventType::DAMAGED, ObjectId::INVALID, target),
            None,
        );
        // The DAMAGED event itself, then the LISTENER copy for the listener.
        assert_eq!(world.tick(0.0), 2);
        world
            .ai
            .remove_listener(target, EventType::DAMAGED, listener);
        world.signal_event(
            Event::new(EventType::DAMAGED, ObjectId::INVALID, target),
            None,
        );
        assert_eq!(world.tick(0.0), 1);
    }

    #[test]
    fn groups_are_not_hostile_unless_a_pair_is_stored() {
        // The engine keeps only the hostile pairs (0x64b690 is the save loader): an unset pair of
        // different groups is friendly, and only a pair SetGroupHostility stored as 1 is hostile.
        let mut world = test_world();
        assert_eq!(world.group_relation(3, 3), FRIENDLY);
        assert_eq!(world.group_relation(3, 4), FRIENDLY);
        world.script.factions.insert((3, 4), 1);
        assert_eq!(world.group_relation(4, 3), HOSTILE);
        world.script.factions.insert((3, 4), 0);
        assert_eq!(world.group_relation(3, 4), FRIENDLY);
    }

    #[test]
    fn a_reaction_override_decides_between_different_groups_only() {
        let mut world = test_world();
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        // Groups 1 and 2, no stored pair: an override of 1 makes them hostile, 0 does not
        assert!(!world.pair_hostile(a, b, 1, 2));
        world.game.set_int(a, "ReactionOverrideOn", 1);
        world.game.set_int(a, "ReactionOverride", HOSTILE);
        assert!(world.pair_hostile(a, b, 1, 2));
        assert!(world.pair_hostile(b, a, 2, 1));
        // The same group ignores the override
        assert!(!world.pair_hostile(a, b, 1, 1));
        // A reset clears the flag, so the stored pair decides again
        world.game.set_int(a, "ReactionOverrideOn", 0);
        world.game.set_int(a, "ReactionOverride", 0);
        assert!(!world.pair_hostile(a, b, 1, 2));
        world.game.set_int(b, "ReactionOverrideOn", 1);
        world.game.set_int(b, "ReactionOverride", 0);
        assert!(!world.pair_hostile(a, b, 1, 2));
        world.script.factions.insert((1, 2), 1);
        assert!(!world.pair_hostile(a, b, 1, 2));
    }

    #[test]
    fn package_lookup_matches_registered_content_names_without_case() {
        let mut world = test_world();
        world.campaign_content.packages.insert("core_ep1".into());
        assert!(world.package_loaded("CORE_EP1"));
        for name in ["Default Package", "0", "core", "INVALID"] {
            assert!(!world.package_loaded(name));
        }
    }

    #[test]
    fn a_creature_out_of_combat_with_no_command_near_the_party_gets_an_idle_animation() {
        // 0x6ab6e0: a creature whose combat state is not 1 and whose queue is empty plays a type 14 animation 0x280..0x284
        // when its idle period runs out; the party is left out. The test world has no `globals` sheet, so
        // the period is 0 and the first tick fires.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let villager = world.create_fake_pc();
        world.object_mut(villager).unwrap().position = [10.0, 0.0, 0.0];
        let far = world.create_fake_pc();
        world.object_mut(far).unwrap().position = [80.0, 0.0, 0.0];
        let fighter = world.create_fake_pc();
        world.object_mut(fighter).unwrap().position = [12.0, 0.0, 0.0];
        for id in [hero, villager, far] {
            world.rules.creatures.entry(id).or_default().combat_state = 0;
        }
        world
            .rules
            .creatures
            .entry(fighter)
            .or_default()
            .combat_state = 1;
        world.tick_idle(Duration::from_millis(50));
        let queue = world.command_queue(villager);
        assert_eq!(queue.len(), 1);
        let command = queue[0].borrow();
        assert_eq!(command.ty, crate::actions::CommandType::PlayAnimation);
        assert!(matches!(
            command.body,
            crate::actions::Body::Animate { animation, .. } if (0x280..0x285).contains(&animation)
        ));
        assert!(
            world.command_queue(far).is_empty(),
            "out of the 50 m of the party"
        );
        assert!(
            world.command_queue(fighter).is_empty(),
            "combat state 1 returns at 0x6a2580"
        );
        assert!(
            world.command_queue(hero).is_empty(),
            "the party is left out (pass 635: with it the Deep Roads fight is lost)"
        );
        // A creature with a command is not idle
        drop(command);
        world.tick_idle(Duration::from_millis(100));
        assert_eq!(world.command_queue(villager).len(), 1);
    }

    #[test]
    fn a_creature_with_ai_level_two_idles_beyond_50_m_of_the_party() {
        // 0x6ab6e0 tests `+0x2b0 < 2` (the AI level, GetAILevel 0x659de0) before the party-distance test: from level 2 up
        // the creature idles wherever it stands.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let low = world.create_fake_pc();
        let high = world.create_fake_pc();
        for id in [low, high] {
            world.object_mut(id).unwrap().position = [80.0, 0.0, 0.0];
            world.rules.creatures.entry(id).or_default().combat_state = 0;
        }
        world.ai.set_ai_level(low, 1);
        world.ai.set_ai_level(high, 2);
        world.tick_idle(Duration::from_millis(50));
        assert!(
            world.command_queue(low).is_empty(),
            "level 1: the 50 m test holds"
        );
        assert_eq!(
            world.command_queue(high).len(),
            1,
            "level 2: no distance test"
        );
    }

    #[test]
    fn the_idle_draws_leave_the_script_generator_alone() {
        // 0x6a59d0 and 0x6a01e0 draw with the C runtime's rand(), not the game's generator behind Random(): an idle
        // animation must not shift the scripts' later rolls (pass 565).
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let villager = world.create_fake_pc();
        world.object_mut(villager).unwrap().position = [10.0, 0.0, 0.0];
        world
            .rules
            .creatures
            .entry(villager)
            .or_default()
            .combat_state = 0;
        let mut reference = test_world();
        let expected: Vec<i32> = (0..4)
            .map(|_| reference.script.state.random_below(1000))
            .collect();
        world.tick_idle(Duration::from_millis(50));
        assert_eq!(
            world.command_queue(villager).len(),
            1,
            "the idle animation fired"
        );
        let got: Vec<i32> = (0..4)
            .map(|_| world.script.state.random_below(1000))
            .collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn a_cutscene_holds_the_idle_animation() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let villager = world.create_fake_pc();
        world.object_mut(villager).unwrap().position = [10.0, 0.0, 0.0];
        world.game.cutscene_held.push(villager);
        world.tick_idle(Duration::from_millis(50));
        assert!(world.command_queue(villager).is_empty());
    }
}
