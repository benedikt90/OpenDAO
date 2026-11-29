//! Game-wide state that the game-system routines record: per-object values, the sound and
//! request queues the app drains, the journal, achievements, cutscene playback, atmosphere, and
//! the string table.
//!
//! Most routines in `script/funcs_game.rs` only record what the script set. The engine's UI,
//! audio, movie and service code is not ported, so those routines push a [`Request`] or a
//! [`SoundRequest`] in call order. The app takes them with [`World::take_requests`] and
//! [`World::take_sound_requests`] and acts on them.
//!
//! Values are keyed by an object and a static name. The name is the routine's state, for example
//! `"FollowerLocked"`. An object-less value uses [`GLOBAL`]. Nothing here is checked against the
//! engine (see NOTES.md).

use std::collections::{BTreeMap, BTreeSet};

use crate::det::{HashMap, HashSet};
use std::rc::Rc;

use nwscript::{ObjectId, Variable};

use crate::area::StageInstance;
use crate::conversation::Conversation;
use crate::cutscene::Cutscene;
use crate::world::World;

/// The key of a value that belongs to no object.
pub const GLOBAL: ObjectId = ObjectId::INVALID;

/// The `DifficultyLevel` option's value before anything sets it: Normal, a `difficulty.gda` row id.
pub const DEFAULT_DIFFICULTY: i32 = 1;

/// A request a routine made of the app. Recorded in call order, with the arguments the script
/// passed.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// The NWScript name of the routine.
    pub routine: &'static str,
    pub args: Vec<Variable>,
}

/// Why the port plays a sound, for the `sound_settings.gda` rows that apply to it (pass 782).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayKind {
    /// A creature's footstep: ducked while the creature is stealthy (row 0, -12 dB).
    Footstep,
    /// A sound a cutscene's track starts: its 3D rolloff is widened (row 14, x1.8).
    Cutscene(u64),
}

/// A sound or music command. Recorded in call order.
#[derive(Debug, Clone, PartialEq)]
pub enum SoundRequest {
    /// `PlaySound(source, name)`.
    Play { source: ObjectId, sound: String },
    /// A sound the port plays on its own, tagged for the mix (see [`PlayKind`]).
    PlayAs {
        source: ObjectId,
        sound: String,
        kind: PlayKind,
    },
    /// Stop sound instances owned by one cutscene playback.
    StopCutscene { owner: u64 },
    /// `StopSound(name)`.
    Stop { sound: String },
    /// `PlaySoundSet(object, type, chance)`: a sound set entry of an object. `entry` is the sound
    /// TYPE id of `ss_types` (its rows are `id * 100 ..`), `chance` the probability 0..1 that it
    /// plays (0 = the type's own `Probability`). `set` is the sound set the object speaks with
    /// (its SetSoundSet, else its blueprint's SoundSet). The third script argument is a chance, not
    /// a delay (verified 0x6b5740).
    PlaySet {
        object: ObjectId,
        set: String,
        entry: i32,
        chance: f32,
    },
    /// The voice-over of a conversation line, spoken by `source`: the sample named by the line's
    /// talk string reference in the conversation's voice bank `bank`.
    LineVoice {
        source: ObjectId,
        bank: String,
        str_ref: u32,
    },
    /// `PlaySoundObject(object)` on a sound object of the area (a `SoundList` entry), by its tag.
    PlayObject { tag: String },
    /// `StopSoundObject(object)` on a sound object of the area, by its tag.
    StopObject { tag: String },
    /// `PlayMusic(name)`: the music the script starts, by preset or event name.
    PlayMusic { music: String },
    /// `StopMusic(name)`.
    StopMusic { music: String },
    /// `SetMusicIntensity(level)`.
    MusicIntensity { level: i32 },
    /// `ActivateSoundByTag(tag, active)`.
    ActivateByTag { tag: String, active: bool },
    /// `SetMusicVolumeStateByTag(tag, state)`.
    MusicVolumeState { tag: String, state: i32 },
}

/// The journal: the story plot, story events and the quests the script removed or closed.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Journal {
    pub story_plot: Option<String>,
    /// The most recently written flag text of the selected story plot (journal field 16511).
    pub story_text: Option<crate::plot::TalkText>,
    pub story_events: Vec<i32>,
    pub removed_quests: Vec<String>,
    /// Explicit completions on this visit, in execution order. Each names a quest that existed at the call.
    pub(crate) closures: Vec<JournalClosure>,
    /// Closing the quest the journal followed explicitly clears field 16510.
    pub(crate) cleared_followed_quest: bool,
    /// Quests the loaded journal recorded as complete, including those closed with no ending plot flag.
    pub(crate) restored_completed: BTreeSet<String>,
    /// Area-entry scripts can close a quest before apply_restore installs the complete save tree.
    pub(crate) loading_records: Option<aurora::gff4_write::Record>,
    pub groups: Vec<JournalGroup>,
    /// The plot destinations (16513 to 16515) as (object tag, plot GUID) pairs: the loaded list, then the assists of the flags
    /// set since (`save_journal_tables`).
    pub destinations: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JournalClosure {
    pub resref: String,
    pub mark_complete: bool,
    pub archive: bool,
}

/// A group of quests in the player's journal. Unseen groups carry priority 65535.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalGroup {
    pub resref: String,
    pub expanded_current: bool,
    pub expanded_completed: bool,
    pub priority: u16,
}

impl JournalGroup {
    pub(crate) fn new(resref: String) -> Self {
        Self {
            resref,
            expanded_current: true,
            expanded_completed: true,
            priority: u16::MAX,
        }
    }
}

impl Journal {
    /// New quests receive increasing group priorities (the first in the dwarf origin is 0,
    /// followed by Ostagar at 1 and the Wilds at 2 in the original Slot 2).
    pub(crate) fn discover_group(&mut self, resref: &str) {
        let next = self
            .groups
            .iter()
            .filter(|g| g.priority != u16::MAX)
            .map(|g| g.priority)
            .max()
            .map_or(0, |p| p.saturating_add(1));
        if let Some(group) = self.groups.iter_mut().find(|g| g.resref == resref) {
            if group.priority == u16::MAX {
                group.priority = next;
            }
        } else {
            let mut group = JournalGroup::new(resref.to_owned());
            group.priority = next;
            self.groups.push(group);
        }
    }

    pub(crate) fn include_installed_groups(&mut self, plots: &[crate::plot::Plot]) {
        let names: std::collections::BTreeSet<_> = plots
            .iter()
            .flat_map(|p| &p.entries)
            .filter(|p| p.entry_type == 14)
            .map(|p| p.resref.as_str())
            .collect();
        if names.is_empty() {
            return;
        }
        for name in names.into_iter().chain(std::iter::once("")) {
            if !self.groups.iter().any(|g| g.resref == name) {
                self.groups.push(JournalGroup::new(name.to_owned()));
            }
        }
    }
}

/// One record of the engine's achievement store (0x124 bytes, indexed by the achievement id) as the scripts see
/// it: the name (`AchievementID` column) and the count that unlocks it (`UnlockedAt`, record+0x110).
#[derive(Debug, Clone, PartialEq)]
pub struct AchievementRecord {
    /// Empty for a record the loader left blank (a gap in the ids, a name of 32 characters or more, a negative
    /// `UnlockedAt`). 0x47dac0 never unlocks a record with an empty name.
    pub name: String,
    /// -1 for a blank record.
    pub target: i32,
}

/// The most records the store takes (`InitializeOfflineAchievements` 0x486b80 skips ids of 400 and more).
const MAX_ACHIEVEMENTS: usize = 400;

/// The store `InitializeOfflineAchievements` builds from the achievements table: a vector of records up to the
/// highest valid id. A row whose id is 400 or more, or whose `AchievementID` is 32 characters or longer, is
/// skipped; a row with a negative `UnlockedAt` (default 1 when the cell is empty) leaves its record blank.
fn achievement_records(table: &aurora::gda::Table) -> Vec<AchievementRecord> {
    let blank = AchievementRecord {
        name: String::new(),
        target: -1,
    };
    let mut records: Vec<AchievementRecord> = Vec::new();
    for index in 0..table.row_count() {
        let Some(row) = table.row(index) else {
            continue;
        };
        let Some(id) = usize::try_from(row.int("ID"))
            .ok()
            .filter(|&id| id < MAX_ACHIEVEMENTS)
        else {
            continue;
        };
        if records.len() <= id {
            records.resize(id + 1, blank.clone());
        }
        let name = row.string("AchievementID");
        if name.chars().count() >= 32 {
            continue;
        }
        let target = if row.is_empty("UnlockedAt") {
            1
        } else {
            row.int("UnlockedAt")
        };
        if target >= 0 {
            records[id] = AchievementRecord {
                name: name.to_string(),
                target,
            };
        }
    }
    records
}

/// Achievements the script unlocked or counted, by name and by id.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Achievements {
    /// The names of the unlocked records, plus any name `UnlockAchievement` was given (`HasAchievement`, the
    /// level-up's `Query.HasAchievement`).
    pub named: BTreeSet<String>,
    /// The ids of the unlocked records (the byte at record+0x10c).
    pub ids: BTreeSet<i32>,
    /// The count of each record (record+0x114), clamped at its target.
    pub counts: BTreeMap<i32, i32>,
    /// The store, loaded from the achievements table on first use (empty when the install has none, as the
    /// engine's store is then).
    table: Option<Rc<Vec<AchievementRecord>>>,
}

/// An atmosphere setting. `kind` is the first argument of the script's call.
#[derive(Debug, Clone, PartialEq)]
pub enum Atmosphere {
    Value { kind: i32, amount: f32 },
    Rgb { kind: i32, rgb: [f32; 3] },
}

impl Atmosphere {
    /// Whether `other` writes the same field (a later call replaces an earlier one).
    pub fn same_field(&self, other: &Atmosphere) -> bool {
        match (self, other) {
            (Atmosphere::Value { kind: a, .. }, Atmosphere::Value { kind: b, .. }) => a == b,
            (Atmosphere::Rgb { kind: a, .. }, Atmosphere::Rgb { kind: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// A cutscene that PlayCutscene started. The app advances it with [`World::advance_cutscene`].
#[derive(Debug, Clone)]
pub struct CutscenePlayback {
    /// The resref the cutscene was loaded under.
    pub name: String,
    /// The object the script passed to PlayCutscene.
    pub object: ObjectId,
    pub cutscene: Rc<Cutscene>,
    /// Seconds into the cutscene.
    pub time: f32,
    /// The commands queued when the cutscene started. Its player clears these when it begins, and
    /// keeps the ones the script gave after LoadCutscene (see [`World::clear_commands_queued_before`]).
    pub queued: Vec<crate::actions::Handle>,
    /// Whether the cutscene's tracks place its actors (`MoveSpline`, `Rotate`, floor snaps, `JumpToPlace`).
    /// False for a conversation line's cut. Its actors can move on an authored `line_stage`.
    pub moves_actors: bool,
    /// The area instance for a dialogue cut played on a placed stage.
    pub line_stage: Option<StageInstance>,
    /// A statement of the cutscene still holds its end: a spoken line's voice-over plays. The exe's statement update
    /// (`0x7cf840`) counts the started statements that are not done in the cutscene's `+0xe8`, and its finished test
    /// (`0x7cd290`) is true only at `+0xe8 == 0`. The app sets this each frame (see [`World::set_cutscene_end_held`]).
    pub end_held: bool,
}

/// The game-wide state the routines record.
#[derive(Default)]
pub struct GameState {
    /// The Warden's last published attributes while Awakening handles fresh creation.
    pub(crate) awakening_creation_attributes: Option<(ObjectId, [f32; 6])>,
    /// The counters of the character record's heroic page (see [`crate::heroic`]).
    pub(crate) heroic: crate::heroic::Heroic,
    values: HashMap<ObjectId, HashMap<&'static str, Variable>>,
    /// The plots (quests and codex entries, by resref) that had a journal flag set since the journal was last opened:
    /// the journal's `.Updated` highlight and the codex's `Journal.CodexUpdated` count. The port's rule (the exe's
    /// "read" record is not decoded); not saved.
    pub(crate) unread_plots: std::collections::BTreeSet<String>,
    /// The quest the journal's Make Active button chose (`Journal.SetActiveQuest`): the plot's resref, empty for none.
    /// Not in the save (the save's journal lists carry no active plot that was found), so a load forgets it.
    pub(crate) active_plot: String,
    /// The crafting recipes the party learned from items or a load (`crafting_recipes` ids): the save's list 16227. A
    /// recipe item taken into the party's items teaches its recipe for good (`World::learn_recipe`).
    pub(crate) learned_recipes: Vec<i32>,
    /// The story so far (save label 16008): codex entries unlocked and the level-up snapshots (`save_story_so_far`).
    pub(crate) story: crate::save_story_so_far::StorySoFar,
    /// The ambient conversations under way (the play layer sets them) and the ones a load restored, not yet restarted.
    pub(crate) ambient_dialogs: Vec<crate::save_story_so_far::AmbientDialog>,
    pub(crate) saved_ambient: Vec<crate::save_story_so_far::AmbientDialog>,
    /// The objects that have a `FollowerState` value, so that the party scan need not look at
    /// every object.
    pub(crate) follower_states: HashSet<ObjectId>,
    /// The creatures that have the engine's stats record at +0x1b4 (the home of `AutoLevelUp`, 0x71ccd0): made when a
    /// creature enters the active party (0x63a020), which also resets the value to the party default 0 unless it is 2.
    /// `SetAutoLevelUp` and `GetAutoLevelUp` do nothing for a creature without it. The hero has one from the start.
    pub(crate) party_records: HashSet<ObjectId>,
    /// Quickslots, by object and slot: the ability in the slot (for an item slot, the item's ability).
    pub quickslots: HashMap<(ObjectId, i32), i32>,
    /// The slots that hold an item rather than an ability (pass 448), by object and slot: the item's template.
    pub quick_items: HashMap<(ObjectId, i32), crate::quickbar::QuickItemRef>,
    pub(crate) plot_actions: crate::screens_backend::armycontrol::PlotActions,
    /// Whether a conversation line's cutscene is held back (see [`World::set_line_cuts`]). Off by default: a line cut plays.
    pub line_cuts_off: bool,
    /// Whether the line cuts were chosen, by the play view's first script or by `play linecuts` (see [`World::set_line_cuts`]).
    pub line_cuts_chosen: bool,
    /// Online statistics the script updated, by name and index.
    pub online_stats: BTreeMap<(String, i32), f32>,
    /// Visual effects on items, in the order they were added.
    pub item_visuals: HashMap<ObjectId, Vec<i32>>,
    pub sounds: Vec<SoundRequest>,
    /// Screen shakes the rules started, by their `screenshake` row, for the window to play (see `take_screen_shakes`).
    pub screen_shakes: Vec<i32>,
    /// Placeable state changes made by the scripts, for the window to animate (see
    /// [`crate::placeable_state`]).
    pub placeable_changes: Vec<crate::placeable_state::PlaceableChange>,
    pub requests: Vec<Request>,
    pub journal: Journal,
    pub achievements: Achievements,
    /// The script's `SetAtmosphere` calls since the area loaded or `ResetAtmosphere`, the last per field.
    pub atmosphere: Vec<Atmosphere>,
    pub cutscene: Option<CutscenePlayback>,
    /// The actors the playing cutscene moves: their command queues run nothing until it ends (see
    /// [`World::hold_commands_for_cutscene`]).
    pub cutscene_held: Vec<ObjectId>,
    /// Whether the primary world map is open.
    pub map_open: bool,
    /// `LinkAreaMiniMaps(a, b)` pairs, lowercase resrefs: the two areas share one minimap (see
    /// [`GameState::minimap_linked`]).
    pub minimap_links: Vec<(String, String)>,
    pub paused: bool,
    /// Parsed dialogue scripts by lowercase resref.
    pub(crate) conversations: HashMap<String, Rc<Conversation>>,
    /// The string tables, loaded on first use: the campaign's, then the core's.
    pub(crate) talk: Option<Vec<std::sync::Arc<aurora::tlk::GffTalkTable>>>,
}

impl GameState {
    /// Whether `a` and `b` are the same area or were linked by `LinkAreaMiniMaps` (either order).
    pub fn minimap_linked(&self, a: &str, b: &str) -> bool {
        a.eq_ignore_ascii_case(b)
            || self.minimap_links.iter().any(|(x, y)| {
                (x.eq_ignore_ascii_case(a) && y.eq_ignore_ascii_case(b))
                    || (x.eq_ignore_ascii_case(b) && y.eq_ignore_ascii_case(a))
            })
    }

    /// The value `key` holds for `id`, if a script set it.
    pub fn value(&self, id: ObjectId, key: &'static str) -> Option<&Variable> {
        self.values.get(&id)?.get(key)
    }

    /// An object's local engine fields and their indexes have the object's lifetime. Arena
    /// generations eventually wrap in a long session.
    pub(crate) fn forget(&mut self, id: ObjectId) {
        self.values.remove(&id);
        self.follower_states.remove(&id);
        self.party_records.remove(&id);
        self.item_visuals.remove(&id);
        self.quickslots.retain(|&(owner, _), _| owner != id);
        self.quick_items.retain(|&(owner, _), _| owner != id);
    }

    /// Preserve an item's script-set fields when a trade splits its stack.
    pub(crate) fn copy_item_values(&mut self, from: ObjectId, to: ObjectId) {
        if let Some(fields) = self.values.get(&from).cloned() {
            self.values.entry(to).or_default().extend(fields);
        }
    }

    pub(crate) fn set(&mut self, id: ObjectId, key: &'static str, value: Variable) {
        if key == "FollowerState" {
            self.follower_states.insert(id);
            if matches!(value, Variable::Int(0)) {
                if let Some(fields) = self.values.get_mut(&id) {
                    fields.remove("FollowerLocked");
                    fields.remove("FollowerSubState");
                    fields.remove("FollowPartyLeader");
                }
            }
            // Entering the active list (0x63a020): the party default replaces the value unless it is 2, then the
            // record is made (0x71ccd0)
            let active =
                matches!(value, Variable::Int(state) if crate::party::active_follower_state(state));
            if active && !crate::party::active_follower_state(self.int(id, key)) {
                if self.party_records.contains(&id) && self.int(id, "AutoLevelUp") != 2 {
                    self.values
                        .entry(id)
                        .or_default()
                        .insert("AutoLevelUp", Variable::Int(0));
                }
                self.party_records.insert(id);
            }
        }
        self.values.entry(id).or_default().insert(key, value);
    }

    pub(crate) fn set_int(&mut self, id: ObjectId, key: &'static str, value: i32) {
        self.set(id, key, Variable::Int(value));
    }

    /// The int under `key`, or 0 if it was never set.
    pub(crate) fn int(&self, id: ObjectId, key: &'static str) -> i32 {
        self.int_or(id, key, 0)
    }

    /// The int under `key`, when it was set.
    pub(crate) fn int_set(&self, id: ObjectId, key: &'static str) -> Option<i32> {
        match self.value(id, key) {
            Some(Variable::Int(v)) => Some(*v),
            _ => None,
        }
    }

    /// The int under `key`, or `default` if it was never set.
    pub(crate) fn int_or(&self, id: ObjectId, key: &'static str, default: i32) -> i32 {
        match self.value(id, key) {
            Some(Variable::Int(v)) => *v,
            _ => default,
        }
    }
}

impl World {
    /// Whether a conversation line's cutscene plays. The play view turns them off for a scripted run: the script
    /// answers a talk on frames it counted, and the cuts (28,995 embedded and 2,249 named, most lines of the install's
    /// talks) hold the talk longer than those counts, so the smoke scenarios ended mid-talk (pass 576). `play linecuts on`
    /// turns them on in a script.
    pub fn set_line_cuts(&mut self, on: bool) {
        self.game.line_cuts_off = !on;
        self.game.line_cuts_chosen = true;
    }

    /// Whether [`World::set_line_cuts`] has been called.
    pub fn line_cuts_chosen(&self) -> bool {
        self.game.line_cuts_chosen
    }

    /// See [`World::set_line_cuts`].
    pub fn line_cuts(&self) -> bool {
        !self.game.line_cuts_off
    }

    /// The game-wide state the routines recorded.
    pub fn game(&self) -> &GameState {
        &self.game
    }

    /// The achievement store (see [`AchievementRecord`]), loaded from `achievements` on first use.
    fn achievement_store(&mut self) -> Rc<Vec<AchievementRecord>> {
        if let Some(table) = &self.game.achievements.table {
            return table.clone();
        }
        let records = self
            .twoda("achievements")
            .map(|table| achievement_records(&table))
            .unwrap_or_default();
        let records = Rc::new(records);
        self.game.achievements.table = Some(records.clone());
        records
    }

    /// The record for achievement `id`, or None outside the store (every routine of the by-id family tests
    /// `id < size` first: 0x47a5c0, 0x47dac0, 0x47eb30).
    fn achievement_record(&mut self, id: i32) -> Option<AchievementRecord> {
        let store = self.achievement_store();
        usize::try_from(id).ok().and_then(|i| store.get(i).cloned())
    }

    /// Unlock the achievement `name`, as `UnlockAchievement` (routine 638) does. The engine's name path matches
    /// an existing record (0x47d7c0) and sets that record's flag, the byte `GetHasAchievementByID` and
    /// `GetHasAchievement` read; a name no record carries unlocks nothing there. The port also keeps the name
    /// itself (`named`: the level-up's `Query.HasAchievement`).
    pub fn unlock_achievement(&mut self, name: &str) {
        self.game.achievements.named.insert(name.to_string());
        let store = self.achievement_store();
        if let Some(id) = store
            .iter()
            .position(|record| !record.name.is_empty() && record.name == name)
        {
            self.game.achievements.ids.insert(id as i32);
        }
    }

    /// Take the achievement `name` back (a test and debug helper: a save that holds an unlock can be put before it).
    pub fn forget_achievement(&mut self, name: &str) {
        self.game.achievements.named.remove(name);
        let store = self.achievement_store();
        if let Some(id) = store
            .iter()
            .position(|record| !record.name.is_empty() && record.name == name)
        {
            self.game.achievements.ids.remove(&(id as i32));
        }
    }

    /// Unlock the achievement with id `id` (`UnlockAchievementByID`, 616; 0x47dac0): nothing for an id outside
    /// the store, for a record already unlocked, or for a blank one. Returns whether the call unlocked it.
    pub fn unlock_achievement_by_id(&mut self, id: i32) -> bool {
        let Some(record) = self.achievement_record(id) else {
            return false;
        };
        if record.name.is_empty() || self.game.achievements.ids.contains(&id) {
            return false;
        }
        self.game.achievements.ids.insert(id);
        self.game.achievements.named.insert(record.name);
        true
    }

    /// Whether the record `id` is unlocked (`GetHasAchievementByID`, 603; 0x47a5c0): 0 outside the store.
    pub fn has_achievement_id(&mut self, id: i32) -> bool {
        self.achievement_record(id).is_some() && self.game.achievements.ids.contains(&id)
    }

    /// `IncrementAchievementCountByID` (617; 0x47eb30): outside the store nothing happens and the answer is 0.
    /// Else the count rises by `amount`; at the target (`UnlockedAt`) it is clamped there, and when the record
    /// was still locked the call unlocks it and answers 1 (also for a blank record, whose unlock is refused).
    pub fn increment_achievement_count_by_id(&mut self, id: i32, amount: i32) -> i32 {
        let Some(record) = self.achievement_record(id) else {
            return 0;
        };
        let was_unlocked = self.game.achievements.ids.contains(&id);
        let count = self.game.achievements.counts.entry(id).or_insert(0);
        *count = count.saturating_add(amount);
        if record.target <= *count {
            *count = record.target;
            if !was_unlocked {
                self.unlock_achievement_by_id(id);
                return 1;
            }
        }
        0
    }

    /// Take the sound requests recorded since the last call, oldest first.
    pub fn take_sound_requests(&mut self) -> Vec<SoundRequest> {
        std::mem::take(&mut self.game.sounds)
    }

    /// Cancel foreground statements that have not been sent to the audio player yet.
    pub fn discard_queued_line_voices(&mut self) {
        self.game.sounds.retain(|request| !matches!(request, SoundRequest::LineVoice { .. }));
    }

    /// Start a screen shake with `screenshake` row `row` (presentation 8). The window moves the camera (see
    /// `origins_engine::screen_shake`).
    pub fn push_screen_shake(&mut self, row: i32) {
        self.game.screen_shakes.push(row);
    }

    /// The screen shakes started since the last call, by `screenshake` row, oldest first.
    pub fn take_screen_shakes(&mut self) -> Vec<i32> {
        std::mem::take(&mut self.game.screen_shakes)
    }

    /// Queue a sound request the window makes itself (footsteps, weapon impacts), played with the
    /// script's own requests by the next [`World::take_sound_requests`] caller.
    pub fn push_sound_request(&mut self, request: SoundRequest) {
        // The queue is for the window; a world that nobody takes from stays bounded
        if self.game.sounds.len() < 4096 {
            self.game.sounds.push(request);
        }
    }

    /// Record a placeable's state change from `from` to `to`. A change to the same state is not
    /// recorded.
    pub fn note_placeable_change(&mut self, object: ObjectId, from: i32, to: i32) {
        if from != to && self.game.placeable_changes.len() < 4096 {
            self.game
                .placeable_changes
                .push(crate::placeable_state::PlaceableChange { object, from, to });
        }
    }

    /// Take the placeable state changes recorded since the last call, oldest first.
    pub fn take_placeable_changes(&mut self) -> Vec<crate::placeable_state::PlaceableChange> {
        std::mem::take(&mut self.game.placeable_changes)
    }

    /// Take the UI, movie and service requests recorded since the last call, oldest first.
    pub fn take_requests(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.game.requests)
    }

    /// Take the UI, movie and service requests recorded since the last call, except the `WorldMapStartTravelling`
    /// ones, which stay queued for the trip (`take_travel_starts`). The screens' handler drains with this, so a trip's
    /// destination (a random encounter's area included) is not logged and dropped before the trip reads it.
    pub fn take_requests_but_travel_starts(&mut self) -> Vec<Request> {
        let (starts, rest): (Vec<Request>, Vec<Request>) = std::mem::take(&mut self.game.requests)
            .into_iter()
            .partition(|r| r.routine == "WorldMapStartTravelling");
        self.game.requests = starts;
        rest
    }

    /// Take the `WorldMapStartTravelling` requests recorded since the last call, as (encounter area, waypoint, source pin), oldest first.
    /// The other requests stay queued. The travel scripts name the trip's destination this way, and so does a random
    /// or plot encounter (its area, the waypoint "start").
    pub fn take_travel_starts(&mut self) -> Vec<(String, String, ObjectId)> {
        let (starts, rest): (Vec<Request>, Vec<Request>) = std::mem::take(&mut self.game.requests)
            .into_iter()
            .partition(|r| r.routine == "WorldMapStartTravelling");
        self.game.requests = rest;
        starts
            .into_iter()
            .map(|r| {
                let text = |i: usize| match r.args.get(i) {
                    Some(nwscript::Variable::String(s)) => s.clone(),
                    _ => String::new(),
                };
                (
                    text(0),
                    text(1),
                    r.args
                        .get(2)
                        .and_then(|v| v.as_object().ok())
                        .unwrap_or(ObjectId::INVALID),
                )
            })
            .collect()
    }

    /// The parsed dialogue `<resref>.dlg`, for the app to run with a
    /// [`crate::conversation::ConversationRunner`]. None if the resource is missing or does not
    /// parse. Loaded once per resref.
    pub fn conversation(&mut self, resref: &str) -> Option<Rc<Conversation>> {
        let key = resref.to_ascii_lowercase();
        if let Some(conv) = self.game.conversations.get(&key) {
            return Some(conv.clone());
        }
        let ty = aurora::filetype::from_extension("dlg")?;
        let data = self.resources.get(resref, ty).ok()?;
        let mut conv = Conversation::parse(&data).ok()?;
        conv.mark_blank(|strref| self.string_is_empty(strref));
        let conv = Rc::new(conv);
        self.game.conversations.insert(key, conv.clone());
        Some(conv)
    }

    /// Advance the playing cutscene by `dt` seconds. Returns the cutscene's end script when it
    /// finishes; the playback is then dropped.
    pub fn advance_cutscene(&mut self, dt: f32) -> Option<String> {
        let playback = self.game.cutscene.as_mut()?;
        playback.time += dt;
        if playback.time < playback.cutscene.duration {
            return None;
        }
        if playback.end_held {
            playback.time = playback.cutscene.duration;
            return None;
        }
        let finished = self.game.cutscene.take()?;
        self.game.cutscene_held.clear();
        Some(finished.cutscene.end_script.clone())
    }

    /// Hold the command queues of `ids` until the playing cutscene ends. The cutscene moves its
    /// actors (a MoveSpline track sets the hero's place each frame), so a command given to one of
    /// them while it plays runs after it, as the third door's jump to its post-door waypoint does.
    pub fn hold_commands_for_cutscene(&mut self, ids: Vec<ObjectId>) {
        self.game.cutscene_held = ids;
    }

    pub fn set_special_move_floaties(&mut self, show: bool) {
        self.game
            .set_int(GLOBAL, "SpecialMoveFloaties", i32::from(show));
    }

    pub fn special_move_floaties(&self) -> bool {
        self.game
            .int_set(GLOBAL, "SpecialMoveFloaties")
            .map_or_else(|| self.game_ini.special_move_floaties(), |value| value != 0)
    }

    /// Set `GameOptions.ShowGore` (exe default 1; registration `0x5e7dd0`, read in the config load `0x5e13e2`). Off, a death
    /// leaves no blood pool under the body. What else the exe's switch gates (dismemberment, wound decals) is unread
    /// (GUESSED: the port's only gore is the pool).
    pub fn set_show_gore(&mut self, show: bool) {
        self.show_gore = show;
    }

    /// Set the graphics detail option used by GetGraphicsDetailLevel and area population.
    pub fn set_graphics_detail(&mut self, level: i32) {
        self.game.set_int(GLOBAL, "GraphicsDetail", level);
    }

    pub(crate) fn creature_detail_class(&self) -> Option<i32> {
        self.game
            .int_set(GLOBAL, "GraphicsDetail")
            .map(|level| i32::from(level >= 2))
    }

    /// Set the combat difficulty used by the rules and GetGameDifficulty.
    pub fn set_difficulty(&mut self, difficulty: i32) {
        self.game.set_int(GLOBAL, "Difficulty", difficulty);
    }

    /// The game's difficulty (see [`World::set_difficulty`]): Normal (1) when none was set. The engine's
    /// `GetGameDifficulty` (0x654cb0) reads the `DifficultyLevel` client option (`[[0xc32938]+0x74]`), which the
    /// options constructor (0x5e7dd0, the store at 0x5e8839 to 0x5e8847) sets to 1. The option lives in the
    /// config file, not in a save, so it is the same value in every game until the Options screen changes it.
    pub fn difficulty(&self) -> i32 {
        self.game.int_or(GLOBAL, "Difficulty", DEFAULT_DIFFICULTY)
    }

    /// [`World::start_cutscene`], with `moves_actors` (see [`CutscenePlayback::moves_actors`]).
    pub fn start_cutscene_with(
        &mut self,
        name: &str,
        object: ObjectId,
        cutscene: Cutscene,
        moves_actors: bool,
    ) {
        self.start_cutscene(name, object, cutscene);
        if let Some(playback) = self.game.cutscene.as_mut() {
            playback.moves_actors = moves_actors;
        }
    }

    /// Start `cutscene`, loaded as `name` and started by `object`, in place of any playing one. The
    /// app advances it with [`World::advance_cutscene`], as it does one a script started.
    pub fn start_cutscene(&mut self, name: &str, object: ObjectId, cutscene: Cutscene) {
        let queued = self.queued_commands();
        self.game.cutscene_held.clear();
        self.game.cutscene = Some(CutscenePlayback {
            name: name.to_string(),
            object,
            cutscene: Rc::new(cutscene),
            time: 0.0,
            queued,
            moves_actors: true,
            line_stage: None,
            end_held: false,
        });
    }

    /// Hold the playing cutscene's end while one of its statements runs (see [`CutscenePlayback::end_held`]).
    pub fn set_cutscene_end_held(&mut self, held: bool) {
        if let Some(playback) = self.game.cutscene.as_mut() {
            playback.end_held = held;
        }
    }

    /// Start the cutscene `name` (a `.cut` resref, with or without its extension) for `object`: what a
    /// script's `LoadCutscene` does, and what a conversation line's embedded `Cut` does when it is shown.
    /// False, and nothing starts, when the install has no such cutscene or it does not parse.
    pub fn start_cutscene_resref(&mut self, name: &str, object: ObjectId) -> bool {
        self.load_cutscene(name, object, true)
    }

    /// Start a conversation line's cut, with its area stage when the dialogue names one.
    pub fn start_line_cutscene_resref(
        &mut self,
        name: &str,
        object: ObjectId,
        stage: Option<&StageInstance>,
    ) -> bool {
        if !self.load_cutscene(name, object, false) {
            return false;
        }
        if let Some(playback) = self.game.cutscene.as_mut() {
            playback.line_stage = stage.cloned();
        }
        true
    }

    fn load_cutscene(&mut self, name: &str, object: ObjectId, moves_actors: bool) -> bool {
        let Some(ty) = aurora::filetype::from_extension("cut") else {
            return false;
        };
        // The script's `resource` constant carries the extension ("game_intro.cut"); the resource
        // manager takes the resref alone. A resref has no dot, so the part after it is dropped.
        let resref = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let cutscene = self
            .resources
            .get(resref, ty)
            .ok()
            .and_then(|data| Cutscene::parse(&data).ok());
        match cutscene {
            Some(cutscene) => {
                self.start_cutscene_with(resref, object, cutscene, moves_actors);
                true
            }
            None => false,
        }
    }

    /// Stop the playing cutscene now, as a skip does. Returns its end script, if one was playing.
    pub fn end_cutscene(&mut self) -> Option<String> {
        let finished = self.game.cutscene.take()?;
        self.game.cutscene_held.clear();
        Some(finished.cutscene.end_script.clone())
    }

    /// Queue a sound command for the app, as the sound routines do.
    pub fn request_sound(&mut self, request: SoundRequest) {
        self.game.sounds.push(request);
    }

    /// The name an object is shown by, as the screens and the scripts' `GetName` give it: the `SetName` text,
    /// else the `LocName` in English, else the string tables' text of the `LocName` reference. A blueprint
    /// with no embedded English names its object only by reference, so the English alone gives "" for it
    /// (the corpse container showed its tag that way).
    pub fn object_name_text(&mut self, id: ObjectId) -> String {
        let Some(object) = self.object(id) else {
            return String::new();
        };
        if !object.name.is_empty() {
            return object.name.clone();
        }
        let english = object
            .loc_name
            .get(
                aurora::locstring::Language::English as u32,
                aurora::locstring::Gender::Male,
            )
            .unwrap_or("");
        if !english.is_empty() {
            return english.to_string();
        }
        let strref = object.loc_name.str_ref;
        i32::try_from(strref)
            .ok()
            .and_then(|s| self.string_table_text(s))
            .unwrap_or_default()
    }

    /// The text of string `strref` in the string tables, if one of them has it. Dragon Age keeps
    /// its tables as GFF: the campaign's (`singleplayer_en-us`) comes first, then the core's
    /// (`core_en-us`).
    pub fn string_table_text(&mut self, strref: i32) -> Option<String> {
        let id = u32::try_from(strref).ok()?;
        self.load_talk_tables();
        self.game
            .talk
            .as_ref()?
            .iter()
            .find_map(|table| table.get(id).filter(|s| !s.is_empty()))
    }

    /// Whether the string tables have an entry for `strref` and every entry they have is empty: a line with such a
    /// reference is blank to the exe (see `Line::blank_in_table`). A reference no table has is not blank here, since
    /// the port loads the base game's tables only.
    pub fn string_is_empty(&mut self, strref: u32) -> bool {
        self.load_talk_tables();
        self.loaded_string_is_empty(strref)
    }

    pub(crate) fn loaded_string_is_empty(&self, strref: u32) -> bool {
        let Some(tables) = self.game.talk.as_ref() else {
            return false;
        };
        let mut found = false;
        for table in tables {
            match table.get_str(strref) {
                Some(text) if !text.is_empty() => return false,
                Some(_) => found = true,
                None => {}
            }
        }
        found
    }

    /// Read the string tables once.
    pub(crate) fn load_talk_tables(&mut self) {
        if self.game.talk.is_none() {
            let tables = self
                .resources
                .campaign_talk_tables()
                .filter(|name| name.ends_with("_en-us"))
                .chain(["singleplayer_en-us", "core_en-us"])
                .filter_map(|name| self.resources.gff_talk_table(name).ok())
                .collect();
            self.game.talk = Some(tables);
        }
    }
}

/// The string table (`dialog.tlk`, TLK V3.0). Header: "TLK ", "V3.0", the language, the string
/// count and the offset of the text. Each 40-byte entry holds the flags, the sound resref, the
/// variances, the text offset and size, and the sound length. The text is at the offset from the
/// text start.
#[derive(Debug, Clone, PartialEq)]
pub struct TalkTable {
    data: Vec<u8>,
    count: usize,
    text_start: usize,
}

const TLK_HEADER: usize = 20;
const TLK_ENTRY: usize = 40;

impl TalkTable {
    /// Parse a TLK V3.0 file. None if the magic or the layout is wrong.
    pub fn parse(data: &[u8]) -> Option<TalkTable> {
        if data.len() < TLK_HEADER || &data[0..4] != b"TLK " || &data[4..8] != b"V3.0" {
            return None;
        }
        let count = u32_at(data, 12)? as usize;
        let text_start = u32_at(data, 16)? as usize;
        if TLK_HEADER + count * TLK_ENTRY > data.len() || text_start > data.len() {
            return None;
        }
        Some(TalkTable {
            data: data.to_vec(),
            count,
            text_start,
        })
    }

    /// Number of strings in the table.
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The text of string `strref`. None if it is out of range or the entry is malformed. An
    /// entry with no text (flag bit 0 clear) gives an empty string.
    pub fn text(&self, strref: i32) -> Option<String> {
        let index = usize::try_from(strref).ok().filter(|&i| i < self.count)?;
        let entry = TLK_HEADER + index * TLK_ENTRY;
        let flags = u32_at(&self.data, entry)?;
        if flags & 1 == 0 {
            return Some(String::new());
        }
        let offset = u32_at(&self.data, entry + 28)? as usize;
        let size = u32_at(&self.data, entry + 32)? as usize;
        let start = self.text_start.checked_add(offset)?;
        let bytes = self.data.get(start..start.checked_add(size)?)?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TLK with two strings: "Hello" (with text) and an entry with no text.
    fn tiny_tlk() -> Vec<u8> {
        let text = b"Hello";
        let mut data = Vec::new();
        data.extend_from_slice(b"TLK V3.0");
        data.extend_from_slice(&0u32.to_le_bytes()); // language
        data.extend_from_slice(&2u32.to_le_bytes()); // count
        let text_start = (TLK_HEADER + 2 * TLK_ENTRY) as u32;
        data.extend_from_slice(&text_start.to_le_bytes());
        // Entry 0: text present, offset 0, size 5. Sound resref, then two variances.
        data.extend_from_slice(&1u32.to_le_bytes());
        data.extend_from_slice(&[0u8; 16]);
        data.extend_from_slice(&[0u8; 8]);
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&(text.len() as u32).to_le_bytes());
        data.extend_from_slice(&0f32.to_le_bytes());
        // Entry 1: no text.
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&[0u8; 16]);
        data.extend_from_slice(&[0u8; 8]);
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0f32.to_le_bytes());
        data.extend_from_slice(text);
        data
    }

    #[test]
    fn talk_table_reads_text_and_empty_entries() {
        let table = TalkTable::parse(&tiny_tlk()).expect("parses");
        assert_eq!(table.len(), 2);
        assert_eq!(table.text(0).as_deref(), Some("Hello"));
        assert_eq!(table.text(1).as_deref(), Some(""));
        assert_eq!(table.text(2), None);
        assert_eq!(table.text(-1), None);
    }

    #[test]
    fn talk_table_rejects_other_files() {
        assert!(TalkTable::parse(b"not a table at all, but long enough to read").is_none());
        assert!(TalkTable::parse(&tiny_tlk()[..30]).is_none());
    }

    #[test]
    fn values_default_to_zero_and_keep_what_was_set() {
        let mut state = GameState::default();
        let id = ObjectId(0x500);
        assert_eq!(state.int(id, "Locked"), 0);
        assert_eq!(state.int_or(id, "Locked", 7), 7);
        state.set_int(id, "Locked", 3);
        assert_eq!(state.int(id, "Locked"), 3);
        assert_eq!(state.value(id, "Locked"), Some(&Variable::Int(3)));
        assert_eq!(state.value(id, "Missing"), None);
    }

    /// A trip's destination is a `WorldMapStartTravelling` request: the screens' drain leaves it for the trip, and the
    /// other requests go to the screens.
    #[test]
    fn the_screens_drain_leaves_the_travel_starts_for_the_trip() {
        let mut world = crate::world::test_world();
        let text = |s: &str| Variable::String(s.into());
        world.game.requests.push(Request {
            routine: "DisplayFloatyMessage",
            args: vec![text("hi")],
        });
        world.game.requests.push(Request {
            routine: "WorldMapStartTravelling",
            args: vec![
                text("ran700ar_merchant"),
                text("start"),
                Variable::Object(ObjectId(14)),
            ],
        });
        let rest = world.take_requests_but_travel_starts();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].routine, "DisplayFloatyMessage");
        assert_eq!(
            world.take_travel_starts(),
            [(
                "ran700ar_merchant".to_string(),
                "start".to_string(),
                ObjectId(14)
            )]
        );
        assert!(world.take_travel_starts().is_empty());
    }

    /// `0x7cd290`: a cutscene whose statement still runs is not finished at its run time.
    #[test]
    fn a_held_statement_holds_the_cutscenes_end() {
        let mut world = crate::world::test_world();
        let cutscene = Cutscene {
            duration: 1.0,
            ..Cutscene::default()
        };
        world.start_cutscene("held", ObjectId(1), cutscene);
        world.set_cutscene_end_held(true);
        assert_eq!(world.advance_cutscene(1.5), None, "held past its run time");
        assert_eq!(world.game().cutscene.as_ref().map(|p| p.time), Some(1.0));
        world.set_cutscene_end_held(false);
        assert!(world.advance_cutscene(0.1).is_some(), "ends once released");
        assert!(world.game().cutscene.is_none());
    }
}
