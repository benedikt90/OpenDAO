//! The Dragon Age game world: the objects of the running module and area, and the state
//! the script routines read and write.
//!
//! Port of the runtime part of `src/engines/dragonage/object.cpp`, `objectcontainer.cpp`,
//! `campaign.cpp` (module and area entry and exit), `area.cpp` (instance objects) and
//! `game.cpp` (fake PC). Event dispatch is in [`crate::events`].
//!
//! Objects live in an [`Arena`] keyed by [`ObjectId`]. The C++ keeps one list per object type
//! and a multimap by tag. Here one arena holds every object, and [`World`] keeps the tag index.

use crate::det::{HashMap, HashSet};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use aurora::error::format_err;
use aurora::filetype;
use aurora::gff3::{Gff3, Struct as Gff3Struct};
use aurora::gff4::{Gff4, Struct as Gff4Struct};
use aurora::locstring::{Gender, Language, LocString};
use aurora::resman::ResMan;
use aurora::Result;
use nwscript::{Ncs, ObjectId, Variable, VariableContainer};

use crate::area::Area;
use crate::campaign::Campaign;
use crate::da2::GameVariant;
use crate::events::{EventQueue, EventType, GameClock};
use crate::script::funcs_object::slot;

/// Object type bits, from `src/engines/dragonage/types.h` (`ObjectType`).
pub mod object_type {
    pub const MODULE: u32 = 1 << 2;
    pub const AREA: u32 = 1 << 3;
    pub const STORE: u32 = 1 << 4;
    pub const CREATURE: u32 = 1 << 5;
    /// 64, as scripts compare `GetObjectType` against (`denpt_talked_to` rejects an item owner
    /// with `== 64`); `types.h` agrees. This was 1 << 4, the store bit, before the audit.
    pub const ITEM: u32 = 1 << 6;
    pub const TRIGGER: u32 = 1 << 7;
    pub const PLACEABLE: u32 = 1 << 9;
    pub const AREA_OF_EFFECT: u32 = 1 << 11;
    pub const WAYPOINT: u32 = 1 << 12;
    /// A script projectile in flight ([`crate::projectile`]); the engine's type bit is not read (GUESSED).
    pub const PROJECTILE: u32 = 1 << 13;
}

/// Resource type ids for the files the world reads.
/// The first id of the handles for the current area's sound objects (see [`World::sound_object_handle`]); below the
/// world map's (`0x7D00_0000`) and pins' (`0x7E00_0000`) ranges.
const SOUND_HANDLE_BASE: u32 = 0x7C00_0000;
const ARE_TYPE: u32 = u32::from_be_bytes(*b"ARE ");
const CIF_TYPE: u32 = u32::from_be_bytes(*b"CIF ");
/// GFF4 label of a VARS entry, and its fields (`src/aurora/gff4fields.h`).
const VARS_LABEL: u32 = u32::from_be_bytes(*b"VARS");
const GFF4_SCRIPT_VAR_TABLE: u32 = 17000;
const GFF4_VAR_NAME: u32 = 17001;
const GFF4_VAR_TYPE: u32 = 17002;
const GFF4_VAR_VALUE: u32 = 17003;

/// The name the fake PC gets (`Creature::createFakePC`).
const FAKE_PC_NAME: &str = "Fakoo McFakeston";

/// Slots and generations, packed into an [`ObjectId`]: the low 24 bits hold the slot index plus
/// one, so 0 is never an id, and the high byte holds the generation plus [`GENERATION_BASE`].
/// Generations run 0..0x3F, so the high byte runs 0x40..=0x7E: every id is at least 0x40000001,
/// above any id the original writes (the 21 real saves stay below 0x2B49B), so an object the port
/// writes never takes the id of a record a save keeps (the world map's, an area the session did
/// not enter); and no id reaches the reserved OBJECT_INVALID value 0x7F000000.
const INDEX_MASK: u32 = 0x00FF_FFFF;
const GENERATIONS: u8 = 0x3F;
const GENERATION_BASE: u32 = 0x40;

/// Slot storage keyed by [`ObjectId`]. A reused slot gets a new generation, so an id held
/// after its object was removed does not resolve to whatever takes the slot next.
#[derive(Debug)]
pub struct Arena<T> {
    slots: Vec<Slot<T>>,
    free: Vec<usize>,
}

#[derive(Debug)]
struct Slot<T> {
    generation: u8,
    value: Option<T>,
}

impl<T> Default for Arena<T> {
    fn default() -> Self {
        Arena {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }
}

impl<T> Arena<T> {
    /// The number of values stored.
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|s| s.value.is_some()).count()
    }

    /// Whether no value is stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Store `value` and return its id.
    pub fn insert(&mut self, value: T) -> ObjectId {
        let index = match self.free.pop() {
            Some(index) => {
                let slot = &mut self.slots[index];
                slot.generation = (slot.generation + 1) % GENERATIONS;
                slot.value = Some(value);
                index
            }
            None => {
                self.slots.push(Slot {
                    generation: 0,
                    value: Some(value),
                });
                self.slots.len() - 1
            }
        };
        assert!((index as u32) < INDEX_MASK, "object arena is full");
        Self::id_of(index, self.slots[index].generation)
    }

    /// Remove and return the value, or None if `id` is not live.
    pub fn remove(&mut self, id: ObjectId) -> Option<T> {
        let index = self.locate(id)?;
        let value = self.slots[index].value.take()?;
        self.free.push(index);
        Some(value)
    }

    pub fn get(&self, id: ObjectId) -> Option<&T> {
        let index = self.locate(id)?;
        self.slots[index].value.as_ref()
    }

    pub fn get_mut(&mut self, id: ObjectId) -> Option<&mut T> {
        let index = self.locate(id)?;
        self.slots[index].value.as_mut()
    }

    /// Ids of the live values, in slot order.
    pub fn ids(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.slots.iter().enumerate().filter_map(|(index, slot)| {
            slot.value
                .as_ref()
                .map(|_| Self::id_of(index, slot.generation))
        })
    }

    fn id_of(index: usize, generation: u8) -> ObjectId {
        ObjectId(((GENERATION_BASE + generation as u32) << 24) | (index as u32 + 1))
    }

    /// The slot index `id` refers to, if the slot still holds that generation.
    fn locate(&self, id: ObjectId) -> Option<usize> {
        let low = id.0 & INDEX_MASK;
        if low == 0 {
            return None;
        }
        let index = (low - 1) as usize;
        let slot = self.slots.get(index)?;
        let generation = (id.0 >> 24).checked_sub(GENERATION_BASE)?;
        (u32::from(slot.generation) == generation && slot.value.is_some()).then_some(index)
    }
}

/// One object of the running game.
#[derive(Debug)]
pub struct Object {
    /// One of the [`object_type`] bits.
    pub object_type: u32,
    pub tag: String,
    /// The blueprint resref (`TemplateResRef`), or the area's resref. Empty for the module and the PC.
    pub resref: String,
    /// Non-localized name, set by SetName. It takes priority over `loc_name`.
    pub name: String,
    /// Localized name (`LocName`, or the area's `Name`).
    pub loc_name: LocString,
    /// The creature appearance's decapitation flag, retained when its area is unloaded.
    pub decapitated: bool,
    /// The saved looping animation, including ambient poses and corpse poses.
    pub looping_animation: Option<u32>,
    pub(crate) synchronized_death: Option<(crate::animation::DeathBlowAnimation, ObjectId)>,
    /// Native placeable detection marker, independent of the trap script’s local variable.
    pub trap_detected: bool,
    pub position: [f32; 3],
    /// Quaternion `[x, y, z, w]`.
    pub orientation: [f32; 4],
    pub script: Option<String>,
    /// A script gave this object its event script (`SetEventScript`, or a restore of the save's 16221): the save writes it, as the
    /// real saves hold the army soldiers' `cli000cr_army_ds` (the others hold ""), and a load puts it back (pass 701).
    pub script_set: bool,
    /// The object's own conversation (a placeable's `Conversation`), which `BeginConversation` with
    /// an empty resref starts. Empty for objects that have none.
    pub conversation: String,
    /// Scripts for particular event types, which take the place of `script` for those events.
    /// Only areas set them (see [`area_event_scripts`]).
    pub event_scripts: Vec<(EventType, String)>,
    /// What GetObjectActive answers (0x668a20 case 0x8d: the byte at object+0x2c5, unless a deactivation is pending at
    /// +0x421). The base object constructor (0x699670, the store at 0x699ba4) starts it at 1 and the common property
    /// loader (0x69aad0) overwrites it only when the record has an `Active` field, so every object is active until a
    /// record or SetObjectActive says otherwise.
    pub active: bool,
    /// A creature the area file marks inactive (`Active` 0): static, so it neither perceives nor
    /// is perceived, and does not fight, until SetObjectActive makes it active. The engine's
    /// `Creature::isStatic` (src/engines/dragonage/creature.cpp).
    pub static_creature: bool,
    /// Made at run time (CreateObject, a summon, a party join, the harness), not by the area's list. The
    /// play draws such a creature as a follower of the area (see `spawned_creatures_in_area`).
    pub spawned: bool,
    /// The index of a creature instance in the area file's `CreatureList`. A save names it, so a load gives each
    /// saved record back to the instance it came from (`save_session::plan_creatures`). None for a creature made at
    /// run time.
    pub are_index: Option<usize>,
    /// The population class in the area or save record (16263).
    pub(crate) importance: Option<i32>,
    pub usable: bool,
    /// The instance's `TeamId`, for creatures that have one. GetTeam searches by it.
    pub team: Option<i32>,
    /// Local variables (the VARS table).
    pub vars: VariableContainer,
    /// The declared defaults the object was seeded with (`World::insert`), by name. A seeded variable the object still
    /// holds at its default is not saved (see [`Object::saved_vars`]).
    pub(crate) seeded: std::collections::HashMap<String, Variable>,
    /// The area this object was loaded with. None for the module, the area itself and the PC.
    pub area: Option<ObjectId>,
    /// Values scripts set in place of the blueprint's (SetPlot, SetPlaceableState, ...).
    pub overrides: crate::script::funcs_query::Overrides,
    /// Creation order. Object searches return objects in this order, as the C++ lists do.
    seq: u64,
    /// The event types this object handles (`ScriptContainer::_eventEnabled`).
    enabled_events: HashSet<EventType>,
}

impl Object {
    /// The object's place in creation order, which object searches return objects in.
    pub(crate) fn creation_seq(&self) -> u64 {
        self.seq
    }

    /// The script that runs for `event`: the event's own script if the object has one, else
    /// `script`.
    pub fn script_for(&self, event: EventType) -> Option<&str> {
        self.event_scripts
            .iter()
            .find(|(kind, _)| *kind == event)
            .map(|(_, script)| script.as_str())
            .or(self.script.as_deref())
    }

    pub fn new(object_type: u32, tag: &str) -> Object {
        Object {
            object_type,
            tag: tag.to_string(),
            resref: String::new(),
            name: String::new(),
            loc_name: LocString::new(),
            decapitated: false,
            looping_animation: None,
            synchronized_death: None,
            trap_detected: false,
            position: [0.0; 3],
            orientation: [0.0; 4],
            script: None,
            script_set: false,
            conversation: String::new(),
            event_scripts: Vec::new(),
            active: true,
            static_creature: false,
            spawned: false,
            are_index: None,
            importance: None,
            usable: false,
            team: None,
            vars: VariableContainer::default(),
            seeded: Default::default(),
            area: None,
            overrides: Default::default(),
            seq: 0,
            enabled_events: HashSet::default(),
        }
    }

    /// The variables the save writes for this object. A declared default the object was seeded with, and still holds
    /// unchanged, is left out: a load seeds it again, so the save need not carry it. The original's saves hold the
    /// variables that a script, a blueprint or an earlier save set, and not every declared default (pass 473).
    pub(crate) fn saved_vars(&self) -> VariableContainer {
        let mut out = VariableContainer::default();
        for (name, value) in self.vars.entries() {
            let unchanged_default = self
                .seeded
                .get(name)
                .is_some_and(|seed| same_variable(seed, value));
            if !unchanged_default {
                out.set(name.to_string(), value.clone());
            }
        }
        out
    }

    /// A script's write of a local (`SetLocal*`): the variable is no longer an untouched seeded default, so the save holds
    /// it whatever its value (pass 473).
    pub(crate) fn set_var_in(&mut self, slot: u8, name: impl Into<String>, value: Variable) {
        let name = name.into();
        self.seeded.remove(&name);
        self.vars.set_in(slot, name, value);
    }

    /// A write of a variable that is not a script's (a save's, or the area's own): see [`Object::set_var_in`].
    pub(crate) fn set_var(&mut self, name: impl Into<String>, value: Variable) {
        let name = name.into();
        self.seeded.remove(&name);
        self.vars.set(name, value);
    }

    /// Whether this object handles `event`. Events are off unless enabled.
    pub fn event_enabled(&self, event: EventType) -> bool {
        self.enabled_events.contains(&event)
    }

    /// Enable or disable one event type on this object (`EnablevEvent`).
    pub fn set_event_enabled(&mut self, event: EventType, enabled: bool) {
        if enabled {
            self.enabled_events.insert(event);
        } else {
            self.enabled_events.remove(&event);
        }
    }

    /// Enable or disable the events the C++ `ScriptContainer::enableEvents` covers. The range
    /// ends are excluded there, as in C++, so PartyPickerInit and TrainingMovementCommandIssued
    /// are not enabled.
    pub fn enable_events(&mut self, enabled: bool) {
        self.enabled_events.clear();
        if !enabled {
            return;
        }
        let general = 1..EventType::PARTY_PICKER_INIT.0;
        // The script-defined events of `engineevents.gda` (1001 to 1058: AFTER_DEATH, DYING,
        // HEARTBEAT, AMBIENT_PAUSE and AMBIENT_CONTINUE, ...) are handled by `creature_core`
        // and the other cores; they were left out of the list before (unverified: the C++ list).
        let scripted = 1001..EventType::TRAINING_BEGIN.0;
        let training = EventType::TRAINING_BEGIN.0..EventType::TRAINING_MOVEMENT_COMMAND_ISSUED.0;
        // The script-defined user events of the 50000 range (50009 the army's death signal, 50010, 50013 and 50014
        // the night and siege scripts' own events). Without them a DelayEvent or SignalEvent of one is dropped at
        // dispatch, and the area's forward to the army script never runs (round 34). The range's end is unverified.
        let user = 50000..51000;
        // DELAYED_GM_CHANGE (2000): the scripts' own DelayEvent to the module and to the creatures. Without it the
        // delayed send is dropped at dispatch (the module's 2000 handler never runs).
        // AUTOPAUSE (2001) the same way: the module's own DelayEvent after the combat mode starts with AutoPauseCombat
        // on (pass 656: dropped at dispatch before, so the module's pause never ran).
        let gm_change = EventType::DELAYED_GM_CHANGE.0..EventType::AUTOPAUSE.0 + 1;
        for value in general
            .chain(scripted)
            .chain(training)
            .chain(user)
            .chain(gm_change)
        {
            self.enabled_events.insert(EventType(value));
        }
    }

    /// The name scripts see: the non-localized name if set, else the localized one.
    pub fn display_name(&self) -> &str {
        if !self.name.is_empty() {
            return &self.name;
        }
        self.loc_name
            .get(Language::English as u32, Gender::Male)
            .unwrap_or("")
    }
}

/// What the script runs did. The coverage report reads this.
#[derive(Debug, Default, Clone)]
pub struct RunStats {
    /// Completed runs per script name.
    pub scripts: BTreeMap<String, u64>,
    /// Load and VM errors, and dropped events, as "script: message".
    pub errors: Vec<String>,
    /// Calls to routines the host does not implement, per routine name.
    pub unimplemented: BTreeMap<String, u64>,
    /// Faults the VM worked around, such as an out-of-range array read.
    pub warnings: u64,
    /// The first distinct texts of those faults, so a report can say what they were.
    pub warning_texts: Vec<String>,
}

/// How many distinct warning texts [`RunStats`] keeps.
const MAX_WARNING_TEXTS: usize = 64;

/// Blueprints read so far: parsed GFFs (None when missing) by file type, then resref.
type BlueprintCache = HashMap<u32, HashMap<String, Option<Rc<Gff3>>>>;

/// A creature's gear as (slot, template): the worn items, then the other weapon set's (`World::gear_templates`).
pub(crate) type GearTemplates = (Vec<(u32, String)>, Vec<(u32, String)>);

/// The assist tags of a plot's steps: the plot's resref and, per flag with assists, (GUID, flag id, tags).
pub(crate) type AssistCache = (String, Vec<(String, i64, Vec<String>)>);

/// Plot definitions and each quest's starting step (`World::journal_at_load`).
pub(crate) type JournalAtLoad = (
    std::sync::Arc<Vec<crate::plot::Plot>>,
    std::collections::BTreeMap<String, crate::plot::JournalStep>,
);

/// The variable the area object keeps its ARE `NoRest` byte in (an internal name no script reads).
const AREA_NO_REST: &str = "__AREA_NO_REST";

/// The game state that scripts run against.
pub struct World {
    pub(crate) resources: Arc<ResMan>,
    /// The game whose scripts and campaign layout this world runs. See [`GameVariant`].
    pub(crate) variant: GameVariant,
    pub(crate) campaign_resource: String,
    pub(crate) campaign_areas: std::collections::BTreeSet<String>,
    pub(crate) area_lists: crate::save_snapshot::AreaLists,
    pub(crate) game_ini: crate::ini::GameIni,
    /// `GameOptions.ShowGore` (exe default 1): off leaves no blood pool under a corpse (see `World::set_show_gore`).
    pub(crate) show_gore: bool,
    /// Whether a placeable blueprint's `ItemList` holds anything, by resref (see `World::is_lootable`).
    pub(crate) loot_cache: std::cell::RefCell<HashMap<String, bool>>,
    pub(crate) campaign_content: crate::campaign::CampaignContent,
    pub(crate) objects: Arena<Object>,
    /// Object ids by tag, in creation order.
    tags: HashMap<String, Vec<ObjectId>>,
    /// The objects that searches see, in creation order (what [`World::objects_in_order`]
    /// returns). Kept as objects come and go, so a search does not sort the arena.
    searchable: Vec<ObjectId>,
    next_seq: u64,
    module: Option<ObjectId>,
    pub(crate) current_area: Option<ObjectId>,
    last_scripted_area_list: Option<String>,
    area_list_load_pending: bool,
    /// The tags of the current area's `SoundList` entries (the sound objects `PlaySoundObject` takes), in list
    /// order. They are not world objects (pass 575: making them objects shifted every later id); a script holds one
    /// through [`World::sound_object_handle`].
    pub(crate) sound_tags: Vec<String>,
    /// The current area's `SoundList` as save records (`save_area_sounds`), and the states `ActivateSoundByTag` gave its entries
    /// by lower-case tag.
    pub(crate) area_sounds: Vec<aurora::gff4_write::Record>,
    pub(crate) sound_states: HashMap<String, bool>,
    /// What the loaded area file says of each waypoint's map note (the save's waypoint records, `World::waypoint_records`).
    pub(crate) waypoint_notes: std::collections::HashMap<ObjectId, crate::waypoint::WaypointNote>,
    /// Script variables a loaded save puts on the next area object, before its Enter event.
    pub(crate) pending_area_vars: Vec<(String, nwscript::Variable)>,
    pub(crate) hero: Option<ObjectId>,
    pub(crate) clock: GameClock,
    /// Elapsed time with this party, including time spent paused.
    pub(crate) play_clock: GameClock,
    /// The world timer of the loaded save (its clock, in ms: `SavegameWorldTimerDay` and `Time`) and the port's clock at
    /// the load: the timer runs on from there (see [`World::world_timer_ms`]). None in a session no save started.
    pub(crate) world_timer_base: Option<(i64, std::time::Duration)>,
    pub(crate) queue: EventQueue,
    /// The saved object id -> the object it was restored to, for the save's event queue (see `save_events`).
    pub(crate) saved_ids: HashMap<u32, ObjectId>,
    /// The party's approval list as the loaded save held it, in its order (see `save_session::SavedApproval`). The next
    /// save writes the entries in this order, and keeps those of companions the party does not hold.
    pub(crate) approvals: Vec<crate::save_session::SavedApproval>,
    /// Parsed scripts by lowercase name.
    scripts: HashMap<String, Rc<Ncs>>,
    /// Parsed blueprints by file type, then resref. A blueprint is read from the resources on
    /// first use, since the perception and the object routines read the same ones every tick.
    blueprints: RefCell<BlueprintCache>,
    /// Seconds of the swing clips (`attk_v1..6`, `miss_v1..4`) of a combat tree by state name, by tree (lower case);
    /// empty when the tree has none. Read from the animation files on first use (see [`World::clip_attack_seconds`]).
    pub(crate) attack_clips: RefCell<HashMap<String, HashMap<String, f32>>>,
    /// The scripts currently running, innermost last.
    pub(crate) script_stack: Vec<String>,
    /// How many HandleEvent reroutes are running.
    pub(crate) reroute_depth: u32,
    /// How many event dispatches are running inside one another (see `World::as_fresh_event`).
    pub(crate) dispatch_depth: u32,
    /// State the script routines record: the log, party, UI, plots and 2DA registry.
    pub(crate) script: crate::script::funcs_misc::ScriptState,
    /// The rules state: stats, effects, items and combat, keyed by object.
    pub(crate) rules: crate::rules::Rules,
    /// Game-wide state the game-system routines record. See [`crate::game_state`].
    pub(crate) game: crate::game_state::GameState,
    /// The command queues and the navmesh the commands walk on.
    pub(crate) actions: crate::actions::ActionState,
    /// Object creation and destruction state. See [`crate::spawn`].
    pub(crate) creation: crate::spawn::SpawnState,
    /// Perception, threat, hostility, tactics, abilities, listeners and heartbeats. See [`crate::ai`].
    pub(crate) ai: crate::ai::AiState,
    /// The slots of the melee rings around the creatures being attacked. See [`crate::melee`].
    pub(crate) melee: crate::melee::MeleeState,
    /// The conversation lines whose faces are animated. See [`crate::facefx`].
    pub(crate) speaking: crate::facefx::SpeakingLines,
    pub(crate) abilities: crate::abilities::AbilityState,
    /// The ability cast whose scripts are running, if any (see [`crate::abilities::CastInFlight`]).
    pub(crate) casting: Option<crate::abilities::CastInFlight>,
    /// The visuals the scripts applied since the window last took them. See [`crate::effects_visual`].
    pub(crate) visuals: Vec<crate::effects_visual::VisualRequest>,
    /// The permanent visuals a restored save starts again (see `effects_visual::push_restored_visual`).
    pub(crate) restored_visuals: Vec<crate::effects_visual::VisualRequest>,
    /// The worn items' visuals that started or ended since the window last took them (see `effects_visual`).
    pub(crate) worn_visual_changes: Vec<crate::effects_visual::WornVisualChange>,
    pub(crate) instruction_limit: Option<u64>,
    /// The default values of local variables by object kind. See [`crate::var_defaults`].
    var_defaults: crate::var_defaults::VarDefaults,
    /// The footprints of the current area's triggers. See [`crate::trigger`].
    pub(crate) triggers: crate::trigger::TriggerState,
    /// The placeable traps of the current area. See [`crate::trap`].
    pub(crate) traps: crate::trap::TrapState,
    pub(crate) aoes: crate::aoe::State,
    pub(crate) projectiles: crate::projectile::State,
    pub(crate) frame_effects: crate::frame_effects::State,
    /// The party members that are dying (down, not dead) and the creatures that brought them down.
    pub(crate) death: crate::death::DeathState,
    /// The party pool: the companions that have been in the party or were added with `play pool`, in the
    /// order they were first added. Not the hero. See [`crate::party`].
    pub(crate) party_pool: Vec<ObjectId>,
    /// The followers the player put on hold (see [`World::hold_party`]). A held follower does not walk to its target in a
    /// fight whose command respects the hold (`commands` row 1, see `actions`).
    pub(crate) party_held: Vec<ObjectId>,
    /// The whole second of game time the traps were last scanned for (see `World::tick_traps`): the party's detection
    /// is `player_core`'s one-second heartbeat, not a per-tick check.
    pub(crate) trap_scan_second: u64,
    /// The summoned creatures of the party, by the summoner that made them (see [`crate::party`]). A summon is a
    /// follower but does not count toward the party's size.
    pub(crate) summoners: crate::det::HashMap<ObjectId, ObjectId>,
    /// The hero's look as the save holds it (head morph, gender, race), kept so that a save written
    /// from this session keeps it (see `save_snapshot`). Empty in a new game.
    pub hero_look: crate::save_snapshot::HeroLook,
    /// The records of the player, the party and each character as the loaded save held them, kept so that the next
    /// save carries the fields the port has no model of (`save_snapshot::over_base`). Empty in a new game.
    pub loaded: crate::save_snapshot::Loaded,
    /// The plots and the journal the plot flags gave at the load (`restore_plots_and_variables`), kept so that the next save
    /// can add the quests started and completed since (`plot::journal_changes`). A new game gets an empty baseline at its first
    /// save (`ensure_journal_baseline`), so all its quests are written.
    pub(crate) journal_at_load: Option<JournalAtLoad>,
    /// The worn items of the hero that the City Elf's house script destroyed: (blueprint resref, slot); see `World::note_stripped_kit`.
    pub(crate) stripped_kit: Vec<(String, u32)>,
    /// The followed quest's assist tags by step, read from its plot file once per quest (`screens_backend::areamap::plot_destinations`):
    /// (the plot's resref, [(plot GUID, flag, the tags of the flag's assists)]).
    pub(crate) plot_assists: std::cell::RefCell<Option<AssistCache>>,
    /// The player's full map zoom and legend toggle.
    pub area_map_view: crate::exploration::AreaMapView,
    /// Explored cell bits for each area's map, restored when first entered.
    pub(crate) exploration: HashMap<String, crate::exploration::ExplorationMap>,
    pub(crate) room_visibility: crate::rooms::RoomVisibility,
    /// Merchants and their stock at the time the area was left.
    pub(crate) visited_stores: std::collections::BTreeMap<String, Vec<aurora::gff4_write::Record>>,
    /// Original records for merchants and items that move between equipment, the backpack and stock.
    pub(crate) store_templates: std::collections::HashMap<ObjectId, aurora::gff4_write::Record>,
    pub(crate) visited_areas: std::collections::BTreeMap<String, crate::save_session::AreaObjects>,
    /// The population class that actually supplied the creatures in each visited area.
    pub(crate) visited_detail_classes: std::collections::BTreeMap<String, i32>,
    /// The areas of `visited_areas` whose records hold the save's own object ids: the areas a load put there, and that
    /// the session has not left since. Their ids are not the port's, so the next save matches them to the loaded
    /// records by those ids as they are (`save_snapshot`). Cleared with the module.
    pub(crate) saved_keyed_areas: std::collections::BTreeSet<String>,
    /// The gear (slot, template) of each restored area creature whose save record holds none: it wears its blueprint's, as
    /// the original does (Slot_2's Gorim holds no gear in the save, and his blueprint is armoured). The worn items, then the
    /// other set's weapons. The next save keeps the loaded (empty) list while the creature still holds these
    /// (`save_snapshot`). Cleared with the module.
    pub(crate) blueprint_gear: HashMap<ObjectId, GearTemplates>,
    /// The saved id of each object of an area the session left, by area resref and the object's port id as it was at the
    /// leave (`leave_area`). Saved objects only: an object the session made has no entry. An area entered again maps its
    /// cached records through these (`restore_visited_area`), so the save ids come back to the new objects.
    pub(crate) visited_saved_ids:
        std::collections::BTreeMap<String, std::collections::HashMap<u32, u32>>,
    /// The script variables (the area object's VarTable: AREA_DO_ONCE_A and the counters) of each area the session
    /// left, by area resref. An area entered again gets them back, so its do-once scripts do not replay.
    pub(crate) visited_area_vars:
        std::collections::BTreeMap<String, Vec<(String, nwscript::Variable)>>,
    /// The triggers' states (`Active`, and their locals) of each area the session left, by area resref. A trigger
    /// its script turned off stays off when the area is entered again (`restore_visited_area`).
    pub(crate) visited_triggers:
        std::collections::BTreeMap<String, Vec<crate::save_session::TriggerSave>>,
    /// Named entry points and map note states from the last time an area was left.
    pub(crate) visited_waypoints:
        std::collections::BTreeMap<String, Vec<aurora::gff4_write::Record>>,
    /// The sound records (with their `ActivateSoundByTag` states) of each area the session left, by area resref.
    pub(crate) visited_sounds: std::collections::BTreeMap<String, Vec<aurora::gff4_write::Record>>,
    /// The objects a cutscene's show-and-hide track hid (`set_cutscene_hidden`). The play does not
    /// draw them while they are in it.
    pub(crate) cutscene_hidden: HashSet<ObjectId>,
    /// Authored draw state of each hand while a cutscene controls the weapons (track 41).
    pub(crate) cutscene_weapons: HashMap<ObjectId, [bool; 2]>,
    /// The notification area's alerts (see `alerts`). Not saved: an alert lasts a few seconds.
    pub(crate) alerts: crate::alerts::AlertState,
    /// Events dispatched, in order, for the ordering tests.
    #[cfg(test)]
    pub(crate) dispatched: Vec<(ObjectId, crate::events::EventType)>,
    stats: RunStats,
}

impl World {
    /// The sizes of the main collections the world keeps, for `ORIGINS_MEM_LOG`: a growing one is
    /// the leak to find. Each name is what the collection holds.
    pub fn mem_counts(&self) -> Vec<(&'static str, usize)> {
        let blueprints: usize = self.blueprints.borrow().values().map(HashMap::len).sum();
        vec![
            ("objects", self.objects.len()),
            ("tags", self.tags.len()),
            ("queue", self.queue.len()),
            ("visuals", self.visuals.len()),
            ("script.log", self.script.log.len()),
            ("sounds", self.game.sounds.len()),
            ("placeable_changes", self.game.placeable_changes.len()),
            ("requests", self.game.requests.len()),
            ("ai.perceived", self.ai.perceived_len()),
            ("ai.cooldowns", self.ai.cooldowns_len()),
            ("actions.queues", self.actions.queues_len()),
            ("blueprints", blueprints),
            ("scripts", self.scripts.len()),
        ]
    }

    /// An empty Dragon Age: Origins world that loads its scripts and areas from `resources`.
    pub fn new(resources: Arc<ResMan>) -> World {
        World::with_variant(resources, GameVariant::Origins)
    }

    /// An empty world for `variant`, which picks the script routine table that events run with.
    pub fn with_variant(resources: Arc<ResMan>, variant: GameVariant) -> World {
        let rules = crate::rules::Rules::new(&resources);
        let game_ini = if variant == GameVariant::Origins {
            crate::ini::GameIni::from_install(resources.root())
        } else {
            Default::default()
        };
        World {
            game_ini,
            show_gore: true,
            loot_cache: Default::default(),
            area_lists: Default::default(),
            resources,
            variant,
            campaign_resource: variant.campaign_uid().to_ascii_lowercase(),
            campaign_areas: Default::default(),
            campaign_content: Default::default(),
            rules,
            game: Default::default(),
            actions: Default::default(),
            creation: Default::default(),
            ai: Default::default(),
            melee: Default::default(),
            speaking: Default::default(),
            abilities: Default::default(),
            casting: None,
            visuals: Vec::new(),
            restored_visuals: Vec::new(),
            worn_visual_changes: Vec::new(),
            instruction_limit: Some(nwscript::DEFAULT_INSTRUCTION_LIMIT),
            var_defaults: Default::default(),
            triggers: Default::default(),
            traps: Default::default(),
            aoes: Default::default(),
            projectiles: Default::default(),
            frame_effects: Default::default(),
            death: Default::default(),
            party_pool: Vec::new(),
            party_held: Vec::new(),
            trap_scan_second: u64::MAX,
            summoners: Default::default(),
            hero_look: Default::default(),
            loaded: Default::default(),
            area_map_view: Default::default(),
            exploration: Default::default(),
            room_visibility: Default::default(),
            visited_areas: Default::default(),
            visited_detail_classes: Default::default(),
            visited_stores: Default::default(),
            store_templates: Default::default(),
            visited_saved_ids: Default::default(),
            saved_keyed_areas: Default::default(),
            blueprint_gear: HashMap::default(),
            visited_area_vars: Default::default(),
            visited_triggers: Default::default(),
            visited_waypoints: Default::default(),
            visited_sounds: Default::default(),
            cutscene_hidden: HashSet::default(),
            cutscene_weapons: HashMap::default(),
            alerts: crate::alerts::AlertState::default(),
            #[cfg(test)]
            dispatched: Vec::new(),
            objects: Arena::default(),
            tags: HashMap::default(),
            searchable: Vec::new(),
            next_seq: 0,
            module: None,
            current_area: None,
            last_scripted_area_list: None,
            area_list_load_pending: false,
            sound_tags: Vec::new(),
            area_sounds: Vec::new(),
            sound_states: Default::default(),
            waypoint_notes: Default::default(),
            pending_area_vars: Vec::new(),
            journal_at_load: None,
            stripped_kit: Vec::new(),
            plot_assists: std::cell::RefCell::new(None),
            hero: None,
            clock: GameClock::default(),
            play_clock: GameClock::default(),
            world_timer_base: None,
            queue: EventQueue::default(),
            saved_ids: HashMap::default(),
            approvals: Vec::new(),
            scripts: HashMap::default(),
            blueprints: RefCell::new(HashMap::default()),
            attack_clips: RefCell::new(HashMap::default()),
            script_stack: Vec::new(),
            reroute_depth: 0,
            dispatch_depth: 0,
            script: Default::default(),
            stats: RunStats::default(),
        }
    }

    pub fn resources(&self) -> &ResMan {
        &self.resources
    }

    /// The 2DA table `name` (a GDA merged over the install's packages), or None. The screens read the
    /// ability, class and GUI-type tables through it, as the scripts do.
    pub fn twoda(&mut self, name: &str) -> Option<std::rc::Rc<aurora::gda::Table>> {
        let rm = self.resources.clone();
        self.script.twodas.merged(&rm, name)
    }

    pub fn object(&self, id: ObjectId) -> Option<&Object> {
        self.objects.get(id)
    }

    /// The object `id`, for the app to move or turn it (a player's hero, say).
    pub fn object_mut(&mut self, id: ObjectId) -> Option<&mut Object> {
        self.objects.get_mut(id)
    }

    /// The instance objects of the current area (waypoints, placeables and creatures), in
    /// creation order. Empty with no area.
    pub fn area_instances(&self) -> Vec<ObjectId> {
        let Some(area) = self.current_area else {
            return Vec::new();
        };
        self.objects_in_order()
            .into_iter()
            .filter(|&id| self.objects.get(id).is_some_and(|o| o.area == Some(area)))
            .collect()
    }

    /// Current script-visible game mode, including conversation and cinematic playback.
    pub fn game_mode(&self) -> i32 {
        if self.game.cutscene.is_some() {
            5
        } else if self.script.state.talking {
            4
        } else {
            self.script.state.game_mode
        }
    }

    /// Whether a conversation runs in the play layer (GetGameMode answers 4 while it runs). The app calls this when a
    /// talk starts and again when it ends.
    pub fn set_talk_running(&mut self, running: bool) {
        self.script.state.talking = running;
        if !running {
            self.script.state.dialogue_participants = None;
        }
    }

    /// Whether this creature is one of the foreground conversation's participants.
    pub fn is_dialogue_participant(&self, object: ObjectId) -> bool {
        self.script.state.talking && self.script.state.dialogue_participants
            .is_some_and(|actors| actors.contains(&object))
    }

    /// Begin the foreground conversation with the actors passed to BeginConversation.
    pub fn set_talk_participants(&mut self, parties: [ObjectId; 2]) {
        self.script.state.dialogue_participants = Some(parties);
        self.set_talk_running(true);
    }

    /// Take the conversations scripts began since the last call, oldest first.
    pub fn take_conversations(&mut self) -> Vec<crate::script::funcs_state::ConversationRequest> {
        std::mem::take(&mut self.script.state.conversations)
    }

    /// The creatures `ClearAmbientDialogs` named since the last call (`INVALID` for everyone): the play layer ends their
    /// ambient conversations.
    pub fn take_ambient_clears(&mut self) -> Vec<ObjectId> {
        std::mem::take(&mut self.script.state.ambient_clears)
    }

    /// Take a script's pending autosave (`DoAutoSave`) once its conversations are ready to save.
    /// A queued request or active foreground dialogue has no save representation.
    pub fn take_autosave(&mut self) -> bool {
        if self.script.state.talking || !self.script.state.conversations.is_empty() {
            return false;
        }
        std::mem::take(&mut self.script.state.autosave_due)
    }

    /// Whether a script called `SaveGamePostCampaign` (`epi100ar_coronation`, once, after the crowning) since the last call:
    /// the front end writes the post-campaign save (pass 749).
    pub fn take_post_campaign(&mut self) -> bool {
        std::mem::take(&mut self.script.state.post_campaign_due)
    }

    /// Whether a script called `TakeScreenshot` or `Screenshot` since the last call: the front end takes the shot the
    /// Print Screen key takes (pass 751). The routines' arguments (size, file name) are not honoured: GUESSED.
    pub fn take_screenshot_request(&mut self) -> bool {
        std::mem::take(&mut self.script.state.screenshot_due)
    }

    pub fn contains(&self, id: ObjectId) -> bool {
        self.objects.get(id).is_some()
    }

    /// Whether a fight is on: some living creature has its combat state set (party or not). The
    /// music follows this (`audio::AppAudio::apply`).
    pub fn party_in_combat(&self) -> bool {
        self.rules
            .creatures
            .iter()
            .any(|(&id, c)| c.combat_state != 0 && self.contains(id) && !self.is_down(id))
    }

    /// A module object with no campaign behind it, for the scripts that keep state on the module
    /// (`GetModule`). Headless runs and tests use it when no campaign is loaded.
    pub fn ensure_module(&mut self) -> ObjectId {
        if let Some(id) = self.module {
            return id;
        }
        let mut object = Object::new(object_type::MODULE, "module");
        object.enable_events(true);
        let id = self.insert(object);
        self.module = Some(id);
        id
    }

    /// The running module, if one is loaded.
    pub fn module(&self) -> Option<ObjectId> {
        self.module
    }

    /// The hero (the PC), if the module has been entered.
    pub fn hero(&self) -> Option<ObjectId> {
        self.hero
    }

    /// The appearance row a script gave a creature (`SetAppearanceType`, which a shape change calls), if it did. The
    /// creature's model is the row's: the play view builds it again when this changes.
    pub fn appearance_override(&self, id: ObjectId) -> Option<i32> {
        self.creation.appearance.get(&id).copied()
    }

    /// The creature's appearance row (`GetAppearanceType`): a script's override, else its blueprint's; -1 for none.
    pub fn appearance_type(&self, id: ObjectId) -> i32 {
        crate::script::funcs_state::appearance_of(self, id)
    }

    /// The sounds of a creature's appearance row (`apr_base`'s footstep column, unarmed weapon and default armour), if
    /// the row is in the table.
    pub fn creature_sounds(&self, id: ObjectId) -> Option<&crate::rules::tables::CreatureSounds> {
        self.rules
            .tables()
            .creature_sounds
            .get(&self.appearance_type(id))
    }

    /// The `sound_weapon_hits` row the weapon in `id`'s main hand asks for when it is an axe or a mace (see
    /// `Rules::weapon_sound_class`).
    pub fn weapon_sound_class(&self, id: ObjectId) -> Option<&'static str> {
        self.rules.weapon_sound_class(id)
    }

    /// The `sound_weapon_hits` column of `id`'s worn chest piece (see `Rules::chest_sound_column`).
    pub fn chest_sound_column(&self, id: ObjectId) -> Option<&'static str> {
        self.rules.chest_sound_column(id)
    }

    /// The area being played, if one is loaded.
    pub fn current_area(&self) -> Option<ObjectId> {
        self.current_area
    }

    /// Tell the scripts whether the conversation that is starting is ambient (`DialogIsAmbient`).
    pub fn set_dialog_ambient(&mut self, ambient: bool) {
        self.script.state.dialog_ambient = ambient;
    }

    /// Tell the scripts the `param` of the conversation condition or action about to run
    /// (`GetConversationEntryParameter`).
    pub fn set_conversation_entry_parameter(&mut self, param: i32) {
        self.script.state.conversation_param = param;
    }

    /// Game time elapsed through [`World::tick`].
    /// The world timer now, in ms (day * 86 400 000 + time of day): the loaded save's timer run on by the time played
    /// since the load, else the port's clock. A save writes it and the queue's due times on it, as the original does.
    pub(crate) fn world_timer_ms(&self) -> i64 {
        let now = self.clock.now();
        match self.world_timer_base {
            Some((ms, at)) => ms + now.saturating_sub(at).as_millis() as i64,
            None => now.as_millis() as i64,
        }
    }

    pub fn now(&self) -> std::time::Duration {
        self.clock.now()
    }

    pub fn played_seconds(&self) -> i64 {
        self.play_clock.now().as_secs_f64().round_ties_even() as i64
    }

    pub fn advance_play_time(&mut self, seconds: f32) {
        self.play_clock.advance(seconds);
    }

    /// Let `seconds` of game time pass without a frame (a trip on the world map takes time).
    pub fn advance_time(&mut self, seconds: f32) {
        self.clock.advance(seconds);
    }

    /// Events still waiting in the queue, signalled or delayed.
    pub fn pending_events(&self) -> usize {
        self.queue.len()
    }

    pub fn stats(&self) -> &RunStats {
        &self.stats
    }

    /// The plot flags the scripts have set, as (plot resref, flag). For the scripted runs' status.
    pub fn script_plot_flags(&self) -> Vec<(String, i64)> {
        self.script.plots.flags().set_flags()
    }

    /// Debug: set the journal flags of the plot file `resref`, so that its quest is in the journal (the play
    /// view's `flag` script op). Returns how many flags were set.
    pub fn debug_set_journal_flags(&mut self, resref: &str) -> usize {
        self.script.plots.set_journal_flags(&self.resources, resref)
    }

    pub(crate) fn readable_journal_quests(
        &self,
        plots: &[crate::plot::Plot],
    ) -> Vec<crate::plot::JournalQuest> {
        crate::plot::journal_quests_with_text(plots, self.script.plots.flags(), |id| {
            !self.loaded_string_is_empty(id)
        })
    }

    /// The quests of the journal: every plot of the install with a journal flag set, the completed ones
    /// marked (see [`crate::plot::journal_quests`]). Shares parsed definitions with the codex.
    pub fn journal_quests(&mut self) -> Vec<crate::plot::JournalQuest> {
        let plots = self.script.plots.all_plots(&self.resources);
        self.game.journal.include_installed_groups(&plots);
        self.load_talk_tables();
        let mut quests = self.readable_journal_quests(&plots);
        self.place_journal_quests(&mut quests);
        for quest in &mut quests {
            quest.completed |= self.game.journal.restored_completed.contains(&quest.resref)
                || self
                    .game
                    .journal
                    .closures
                    .iter()
                    .any(|c| c.resref == quest.resref && (c.mark_complete || c.archive));
            quest.updated = self.game.unread_plots.contains(&quest.resref);
            quest.active = quest.resref == self.game.active_plot;
            quest.group_state = self
                .game
                .journal
                .groups
                .iter()
                .find(|g| g.resref == quest.parent)
                .cloned();
        }
        quests
    }

    /// The journal movie writes these two expansion flags independently when a group is toggled.
    pub fn set_journal_group_expansion(&mut self, resref: &str, current: bool, completed: bool) {
        if let Some(group) = self
            .game
            .journal
            .groups
            .iter_mut()
            .find(|g| g.resref == resref)
        {
            group.expanded_current = current;
            group.expanded_completed = completed;
        }
    }

    /// The quest the journal follows (empty for none): the save's journal record names it, Make Active changes it.
    pub fn active_plot(&self) -> &str {
        &self.game.active_plot
    }

    /// The area tag of the followed quest's shown step (empty when no quest is followed): the world map marks the pin of
    /// that area (`Journal.ActivePlot.AreaTag`). Parses every `.plo` (see [`World::journal_quests`]).
    pub fn active_plot_area_tag(&mut self) -> String {
        if self.game.active_plot.is_empty() {
            return String::new();
        }
        let active = self.game.active_plot.clone();
        self.journal_quests()
            .into_iter()
            .find(|q| q.resref == active)
            .map_or_else(String::new, |q| q.area_tag)
    }

    /// `Journal.SetActiveQuest <resref>` (the journal's Make Active button): the quest the map and the journal mark
    /// as the one followed. The movie keeps its own star while it is open; the choice is fed back on the next opening
    /// (`Journal.ActivePlot.ResRef`).
    pub fn set_active_plot(&mut self, resref: &str) {
        self.game.active_plot = resref.to_string();
        self.game.journal.cleared_followed_quest = resref.is_empty();
    }

    /// The journal has been opened: the quests' news is looked at, so their `.Updated` is false from the next opening on.
    /// A codex entry stays updated until the movie sends `Journal.MarkCodexAsRead <resref>` (a click on the entry) or
    /// `Journal.MarkAllCodexAsRead` (the button): see [`World::mark_codex_read`]. (The quests' own read messages are not
    /// in the movie's sends, so the opening marks them.)
    pub fn mark_journal_read(&mut self) {
        self.game
            .unread_plots
            .retain(|resref| crate::plot::is_codex(resref));
    }

    /// `Journal.MarkCodexAsRead`: the codex entry `resref` has been looked at. True when it was unread.
    pub fn mark_codex_read(&mut self, resref: &str) -> bool {
        self.game.unread_plots.remove(resref)
    }

    /// `Journal.MarkAllCodexAsRead`: every codex entry has been looked at. Returns how many were unread.
    pub fn mark_all_codex_read(&mut self) -> usize {
        let before = self.game.unread_plots.len();
        self.game
            .unread_plots
            .retain(|resref| !crate::plot::is_codex(resref));
        before - self.game.unread_plots.len()
    }

    /// The codex entries of the plots, unlocked by the flags that are set (see [`crate::plot::codex_entries`]).
    /// Parses every `.plo` once per call, as [`World::journal_quests`] does.
    pub fn codex_entries(&mut self) -> Vec<crate::plot::CodexEntry> {
        let plots = self.script.plots.all_plots(&self.resources);
        let tables = self.rules.tables();
        let mut entries = crate::plot::codex_entries(&plots, self.script.plots.flags(), |t| {
            tables.plot_type_label(t)
        });
        // A `cod_*` plot of a type the `plottypes` table does not mark IsCodex (`cod_mgc_enchantment` is type 1,
        // "Plot") has no group to list under; it was an "Unnamed Group" of one locked entry
        entries.retain(|entry| tables.plot_type_is_codex(entry.group));
        for entry in &mut entries {
            entry.updated = !entry.locked && self.game.unread_plots.contains(&entry.resref);
        }
        entries
    }

    /// Count a call to a routine the host does not implement.
    pub(crate) fn note_unimplemented(&mut self, name: &str) {
        *self
            .stats
            .unimplemented
            .entry(name.to_string())
            .or_default() += 1;
    }

    /// Record a script error or a dropped event.
    pub(crate) fn note_error(&mut self, message: String) {
        self.stats.errors.push(message);
    }

    /// Count a fault the VM worked around.
    pub(crate) fn note_warning(&mut self) {
        self.stats.warnings += 1;
    }

    /// Count a fault the VM worked around, and keep its text.
    pub(crate) fn note_warning_text(&mut self, message: &str) {
        self.stats.warnings += 1;
        if self.stats.warning_texts.len() < MAX_WARNING_TEXTS
            && !self.stats.warning_texts.iter().any(|t| t == message)
        {
            self.stats.warning_texts.push(message.to_string());
        }
    }

    /// Cap the instructions one script run may execute (the default is the VM's, ten million).
    /// `None` removes the cap.
    pub fn set_instruction_limit(&mut self, limit: Option<u64>) {
        self.instruction_limit = limit;
    }

    /// Count a completed script run.
    pub(crate) fn note_run(&mut self, name: &str) {
        *self.stats.scripts.entry(name.to_string()).or_default() += 1;
    }

    /// The handle of the current area's sound object (a `SoundList` entry) with `tag`, for `GetObjectByTag`. The
    /// lookup is by exact tag; the first entry of the list wins.
    pub fn sound_object_handle(&self, tag: &str) -> Option<ObjectId> {
        let index = self
            .sound_tags
            .iter()
            .position(|t| !t.is_empty() && t == tag)?;
        Some(ObjectId(SOUND_HANDLE_BASE + index as u32))
    }

    /// Debug (the scripted input's `soundobject`): queue the request `PlaySoundObject` (`play`) or `StopSoundObject`
    /// makes for the sound object with `tag`, without a script.
    pub fn debug_sound_object(&mut self, tag: &str, play: bool) {
        let tag = tag.to_string();
        self.game.sounds.push(if play {
            crate::game_state::SoundRequest::PlayObject { tag }
        } else {
            crate::game_state::SoundRequest::StopObject { tag }
        });
    }

    /// The tag of the sound object a [`World::sound_object_handle`] stands for, if `id` is one.
    pub fn sound_object_tag(&self, id: ObjectId) -> Option<&str> {
        let index = usize::try_from(id.0.checked_sub(SOUND_HANDLE_BASE)?).ok()?;
        self.sound_tags.get(index).map(String::as_str)
    }

    /// Objects with this tag, in the order they were registered under it (creation order; the
    /// engine's tag table lists them newest first, which `GetObjectByTag` follows).
    pub fn objects_with_tag(&self, tag: &str) -> &[ObjectId] {
        self.tags.get(tag).map_or(&[], Vec::as_slice)
    }

    /// The object with this tag that the player means: one in the current area when there is one, else any, and of
    /// those the nearest to the hero. Tags repeat across areas (a creature of an area left behind keeps its tag), so
    /// the first registered object is not necessarily the one on screen (`play kill`/`play take` picked a stale copy).
    pub fn object_with_tag_in_play(&self, tag: &str) -> Option<ObjectId> {
        let area = self.current_area;
        let hero = self.hero.and_then(|h| self.object(h)).map(|o| o.position);
        let distance = |id: ObjectId| {
            let (Some(p), Some(h)) = (self.object(id).map(|o| o.position), hero) else {
                return f32::MAX;
            };
            (p[0] - h[0]).powi(2) + (p[1] - h[1]).powi(2)
        };
        let in_area =
            |id: ObjectId| area.is_some() && self.object(id).is_some_and(|o| o.area == area);
        let candidates = self.objects_with_tag(tag);
        candidates
            .iter()
            .copied()
            .filter(|&id| in_area(id))
            .min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
            })
    }

    /// The living creature with this tag that an attack order means: of the creatures in the current area the nearest
    /// to `from` (the hero), within `reach` metres when given. One tag can stand on several creatures of an area (the Darkspawn
    /// island has two `cir320cr_hurlock_1`, 40 m apart) and on the dead ones, so the first registered object is not the
    /// one in front of the hero (`play attack` found none until a load rebuilt the tracked list; pass 694).
    pub fn nearest_living_creature_with_tag(
        &self,
        tag: &str,
        from: [f32; 3],
        reach: Option<f32>,
    ) -> Option<ObjectId> {
        let distance = |id: ObjectId| {
            self.object(id).map_or(f32::MAX, |o| {
                (o.position[0] - from[0]).hypot(o.position[1] - from[1])
            })
        };
        self.objects_with_tag(tag)
            .iter()
            .copied()
            .filter(|&id| {
                self.object(id).is_some_and(|o| {
                    o.object_type & object_type::CREATURE != 0 && o.area == self.current_area
                }) && !self.is_dead(id)
                    && reach.is_none_or(|r| distance(id) <= r)
            })
            .min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
    }

    /// The objects that object searches see, in creation order. These are the instances and the
    /// PC. The module and the area are not in the C++ campaign container, so searches skip them.
    pub(crate) fn objects_in_order(&self) -> Vec<ObjectId> {
        self.searchable.clone()
    }

    /// The objects of [`World::objects_in_order`], borrowed: for a per-tick pass that only reads them.
    pub(crate) fn searchable_ids(&self) -> &[ObjectId] {
        &self.searchable
    }

    /// Add an object to the arena, and to the tag index if searches can find it. Returns its id.
    pub(crate) fn insert(&mut self, mut object: Object) -> ObjectId {
        object.seq = self.next_seq;
        self.next_seq += 1;
        if self.variant == GameVariant::Origins {
            for (name, value) in self
                .var_defaults
                .of(&self.resources, object.object_type)
                .iter()
            {
                if !object.vars.contains(name) {
                    object.vars.set(name.clone(), value.clone());
                    object.seeded.insert(name.clone(), value.clone());
                } else if matches!(object.object_type, object_type::MODULE | object_type::AREA)
                    && object
                        .vars
                        .get(name)
                        .is_some_and(|v| same_variable(v, value))
                {
                    // The campaign's and the area's own tables (the CIF and the ARE) hold every declared variable, and
                    // the saves hold only those set away from its default (pass 473).
                    object.seeded.insert(name.clone(), value.clone());
                }
            }
            // The values an area's or the module's file gave it (the ARE's and the CIF's VarTables) are the seeds too, whatever
            // they are. The original's saves hold them only once a script or a restore sets them: the port kept 34 area and
            // 84 campaign entries of them over the 21 saves (pass 476). A trigger's blueprint values are seeded where its
            // instance is made (`trigger_object`); the instance's own values are saved, as the original's saves hold them.
            if matches!(object.object_type, object_type::MODULE | object_type::AREA) {
                let made_with: Vec<(String, Variable)> = object
                    .vars
                    .entries()
                    .into_iter()
                    .map(|(name, value)| (name.to_string(), value.clone()))
                    .collect();
                for (name, value) in made_with {
                    object.seeded.entry(name).or_insert(value);
                }
            }
        }
        let tag = object.tag.clone();
        let searchable = is_searchable(object.object_type);
        let id = self.objects.insert(object);
        if searchable {
            self.tags.entry(tag).or_default().push(id);
            self.searchable.push(id);
        }
        id
    }

    /// Change an object's tag and register it again under the new tag, as the newest. False if the
    /// object is missing.
    pub(crate) fn set_tag(&mut self, id: ObjectId, tag: &str) -> bool {
        let Some(object) = self.objects.get(id) else {
            return false;
        };
        if object.tag == tag {
            return true;
        }
        let old = object.tag.clone();
        let searchable = is_searchable(object.object_type);
        if searchable {
            if let Some(list) = self.tags.get_mut(&old) {
                list.retain(|&other| other != id);
                if list.is_empty() {
                    self.tags.remove(&old);
                }
            }

            // The engine registers the object again under the new tag (FUN_00602650), so it
            // counts as the newest object with that tag.
            self.tags.entry(tag.to_string()).or_default().push(id);
        }
        if let Some(object) = self.objects.get_mut(id) {
            object.tag = tag.to_string();
        }
        true
    }

    /// Remove an object from the arena and the tag index, and clear any role it had.
    pub(crate) fn remove(&mut self, id: ObjectId) -> Option<Object> {
        if !self.prepare_aoe_removal(id) {
            return None;
        }
        let object = self.objects.remove(id)?;
        self.aoes.forget_member(id);
        if is_searchable(object.object_type) {
            self.searchable.retain(|&other| other != id);
        }
        self.script.state.forget(id);
        self.triggers.forget(id);
        self.store_templates.remove(&id);
        self.game.forget(id);
        self.rules.forget(id);
        self.actions.forget(id);
        self.creation.forget(id);
        self.ai.forget(id);
        self.melee.forget(id);
        if let Some(list) = self.tags.get_mut(&object.tag) {
            list.retain(|&other| other != id);
            if list.is_empty() {
                self.tags.remove(&object.tag);
            }
        }
        if self.module == Some(id) {
            self.module = None;
        }
        if self.hero == Some(id) {
            self.hero = None;
        }
        if self.current_area == Some(id) {
            self.current_area = None;
        }
        Some(object)
    }

    /// Remove every object and clear the module, area, hero and event queue.
    fn clear_game(&mut self) {
        let ids: Vec<ObjectId> = self.objects.ids().collect();
        for id in ids {
            self.remove(id);
        }
        self.module = None;
        self.campaign_areas.clear();
        self.current_area = None;
        self.last_scripted_area_list = None;
        self.area_list_load_pending = false;
        self.hero = None;
        self.exploration.clear();
        self.room_visibility = Default::default();
        self.script.ui.world_map = Default::default();
        self.game.minimap_links.clear();
        self.area_map_view = Default::default();
        self.loaded = Default::default();
        self.visited_areas.clear();
        self.visited_detail_classes.clear();
        self.visited_stores.clear();
        self.store_templates.clear();
        self.visited_saved_ids.clear();
        self.approvals.clear();
        self.saved_keyed_areas.clear();
        self.blueprint_gear.clear();
        self.visited_area_vars.clear();
        self.visited_triggers.clear();
        self.visited_waypoints.clear();
        self.visited_sounds.clear();
        self.queue.clear();
    }

    /// Load the module of `campaign` (`Campaign::load`). Replaces any module already loaded.
    /// The module's script is the CIF entry script, or the client script if there is none.
    pub fn load_module(&mut self, campaign: &Campaign) -> Result<ObjectId> {
        let vars = read_cif_vars(&campaign.cif_path)?;
        self.clear_game();
        self.campaign_resource = campaign.uid.to_ascii_lowercase();
        self.campaign_areas = campaign
            .areas()
            .iter()
            .map(|node| node.area.to_ascii_lowercase())
            .collect();
        self.campaign_content.clone_from(&campaign.content);
        self.script.plots.initialize_campaign_flags(&self.resources);
        self.initialize_plot_actions();

        let mut module = Object::new(object_type::MODULE, &campaign.tag);
        // GetName's module branch (0x66bc26) uses the module's internal name.
        // It is the case-sensitive campaign UID used by the shipped scripts.
        module.name.clone_from(&campaign.uid);
        let script = if campaign.entry_script.is_empty() {
            &campaign.entry_client_script
        } else {
            &campaign.entry_script
        };
        module.script = non_empty(script);
        module.vars = vars;
        module.enable_events(true);

        let id = self.insert(module);
        self.module = Some(id);
        Ok(id)
    }

    /// Create the fake player character (`Creature::createFakePC`). It is not yet the hero;
    /// [`World::enter_module`] makes it one.
    pub fn create_fake_pc(&mut self) -> ObjectId {
        let mut pc = Object::new(object_type::CREATURE, &format!("[PC: {FAKE_PC_NAME}]"));
        pc.name = FAKE_PC_NAME.to_string();
        self.insert(pc)
    }

    /// Whether `id` is the player character: the hero, or the stand-in the creation and a loaded game make for it
    /// ([`World::create_fake_pc`]). Its class is set by the character creation, not by its blueprint's package.
    pub(crate) fn is_player_character(&self, id: ObjectId) -> bool {
        self.hero == Some(id) || self.object(id).is_some_and(|o| o.tag.starts_with("[PC: "))
    }

    /// Make `pc` the hero without entering the module (the scripts of the module start are not run).
    #[cfg(test)]
    pub(crate) fn set_hero_for_tests(&mut self, pc: ObjectId) {
        self.hero = Some(pc);
    }

    /// Start the module with `pc` as the hero: ModuleLoad, ModuleStart and GameObjectsLoaded run first,
    /// then the module's Enter event with the PC as the triggerer (`Campaign::enter`).
    pub fn enter_module(&mut self, pc: ObjectId) {
        if let Some(module) = self.module {
            if self.variant == GameVariant::Origins
                && self
                    .campaign_resource
                    .eq_ignore_ascii_case(self.variant.campaign_uid())
            {
                self.script.ui.world_map.register_base_maps(&self.resources);
            }
            // 0x60562d sends MODULE_LOAD from the module to itself before MODULE_START.
            self.fire(module, EventType::MODULE_LOAD, module);
            self.fire(module, EventType::MODULE_START, ObjectId::INVALID);
            self.fire(module, EventType::GAME_OBJECTS_LOADED, ObjectId::INVALID);
        }
        self.hero = self.contains(pc).then_some(pc);
        if let Some(module) = self.module {
            self.fire(
                module,
                EventType::ENTER,
                self.hero.unwrap_or(ObjectId::INVALID),
            );
        }
    }

    /// Loading an existing game dispatches ModuleLoad (including registration of linked maps).
    /// ModuleStart runs only for a new game and plays the intro.
    pub fn enter_module_from_save(&mut self, pc: ObjectId) {
        self.hero = self.contains(pc).then_some(pc);
        if let Some(module) = self.module {
            self.fire(module, EventType::MODULE_LOAD, module);
        }
    }

    /// Leave the module: the exit events for the area and the module, then unload everything
    /// (`Campaign::leave` and `Campaign::unloadArea`).
    pub fn leave_module(&mut self) {
        self.leave_area();
        if let (Some(module), Some(hero)) = (self.module, self.hero) {
            self.fire(module, EventType::EXIT, hero);
        }
        self.clear_game();
    }

    /// Enter `area` on a save load: as [`World::enter_area`], but the area load events are the save's
    /// (42, 41, 43, [`AREA_LOAD_SAVE_ORDER`]) instead of the first entry's (38, 40, 39). A save's area
    /// is not entered for the first time, so the first-entry setup (such as the village's SIEGE_BEGINS
    /// reset) does not run again on a load. The save's queue and objects are restored after this.
    pub fn enter_area_from_save(&mut self, area: &Area) -> Result<ObjectId> {
        self.last_scripted_area_list = None;
        let id = self.enter_area_with(area, &AREA_LOAD_SAVE_ORDER)?;
        // The picker status is UI state, not in the save. A first entry sets it from the area's locals
        // (area_core's SPECIAL block, see `area_picker_status`); the save's events do not, so it is set here.
        let status = self.area_picker_status(id);
        self.set_party_picker_status(status);
        Ok(id)
    }

    /// The party picker status the area's own locals give (`area_core.ncs`, the block at 0x1391 that runs on
    /// AREA_LOAD_SPECIAL and PARTY_PICKER_CLOSED): USE (2) when PARTY_PICKER_ENABLED or AREA_DEBUG is 1,
    /// otherwise NO_USE (0). The camp areas carry PARTY_PICKER_ENABLED = 1 in their ARE.
    pub fn area_picker_status(&self, area: ObjectId) -> i32 {
        let flag = |name: &str| {
            matches!(
                self.object(area).and_then(|o| o.vars.get(name)),
                Some(Variable::Int(1))
            )
        };
        if flag("PARTY_PICKER_ENABLED") || flag("AREA_DEBUG") {
            2
        } else {
            0
        }
    }

    /// Enter `area`: leave the current one, load its objects, then run the area's Enter event
    /// with the hero as the triggerer, followed by the three area load events
    /// (`Campaign::enterArea`). Returns the area object.
    pub fn enter_area(&mut self, area: &Area) -> Result<ObjectId> {
        self.triggers.expect_arrival();
        let entered = self.enter_area_with(area, &AREA_LOAD_ORDER);
        self.drop_stale_modals();
        if area.resref.eq_ignore_ascii_case("pre100ar_kings_camp") && entered.is_ok() {
            self.restore_stripped_kit();
        }
        if entered.is_ok() {
            self.put_dream_companion_to_sleep(&area.resref);
        }
        entered
    }

    /// A modal ability recorded active whose effects an area change lost (the golem form on the Burning Tower arrival:
    /// `modal [100080]` with no appearance, so the first use toggled the form off) is made inactive on arrival, so the
    /// next use turns it on. Only an ability with no active effect of its own is dropped. Pass 734, GUESSED: whether the
    /// exe's area-entry script clears the flag was not checked.
    fn drop_stale_modals(&mut self) {
        for (owner, ability) in self.ai.modals() {
            if !self.ensure_creature(owner) {
                continue;
            }
            let carried = self.rules.creatures.get(&owner).is_some_and(|c| {
                c.effects
                    .active()
                    .iter()
                    .any(|e| e.spec.ability_id == ability)
            });
            if !carried {
                self.ai.set_modal(owner, ability, false);
            }
        }
    }

    fn enter_area_with(&mut self, area: &Area, load_order: &[EventType]) -> Result<ObjectId> {
        self.leave_area();
        self.clear_frame_effects();
        let id = self.load_area(area)?;
        self.script
            .ui
            .world_map
            .entered_area(&area.resref, &self.resources);
        let pending = std::mem::take(&mut self.pending_area_vars);
        if let Some(object) = self.object_mut(id) {
            for (name, value) in pending {
                object.set_var(name, value);
            }
        }
        // An area visited before keeps the state it was left in (kills, moves, opened containers). Done
        // before its Enter and load events, so they see the objects as they were left, not as the ARE has them.
        for warning in self.restore_visited_area() {
            eprintln!("warning: {warning}");
        }
        self.fire(id, EventType::ENTER, self.hero.unwrap_or(ObjectId::INVALID));
        let hero = self.hero.unwrap_or(ObjectId::INVALID);
        for &event in load_order {
            self.fire(id, event, hero);
        }
        // AREALIST_POSTLOAD (80): the creatures of the area hear that the area list is in (42 creature scripts handle it). The exe's
        // sender is a computed send (not read): after the area's own load events, to each creature, the area as the creator,
        // is GUESSED.
        for creature in self.area_creatures() {
            self.fire(creature, EventType::AREA_LIST_POST_LOAD, id);
        }
        self.run_guessed_area_entry(&area.resref);
        self.area_list_load_pending = true;
        Ok(id)
    }

    /// Dispatch the installed campaign's area-list scripts when play resumes. A loaded save
    /// supplies the controlled creature, backpack and plot bits before the scripts see them.
    /// 0x6fba00 selects PRCSCR_ rows. 0x6fa480 runs them as the main controlled creature.
    pub fn resume_area_list(&mut self) {
        if !std::mem::take(&mut self.area_list_load_pending) || self.variant != GameVariant::Origins
        {
            return;
        }
        let Some(rows) = self.twoda("prcscr_") else {
            return;
        };
        let Some(area) = self.current_area.and_then(|id| self.object(id)) else {
            return;
        };
        let list = self.area_list_of(&area.resref);
        if self.last_scripted_area_list.as_ref() == Some(&list) {
            return;
        }
        self.last_scripted_area_list = Some(list.clone());
        let owner = self
            .selected_members()
            .first()
            .copied()
            .unwrap_or(ObjectId::INVALID);
        let event =
            crate::events::Event::new(EventType::INVALID, ObjectId::INVALID, owner).into_value();
        for index in 0..rows.row_count() {
            let Some(row) = rows.row(index) else { continue };
            let filter = row.string("AreaListName");
            let script = row.string("Script");
            if (filter.eq_ignore_ascii_case("any") || filter.eq_ignore_ascii_case(&list))
                && (!script.eq_ignore_ascii_case("mem000_additem")
                    || self.campaign_resource.eq_ignore_ascii_case("Single Player"))
            {
                self.as_fresh_event(|world| world.run_script(script, &event));
            }
        }
    }

    /// Leave the current area: its Exit event with the hero as the triggerer, then unload its
    /// objects (`Campaign::leaveArea` and `Campaign::unloadArea`). Does nothing with no area.
    pub fn leave_area(&mut self) {
        let Some(area) = self.current_area else {
            return;
        };
        if let Some(hero) = self.hero {
            self.fire(area, EventType::EXIT, hero);
        }
        // The atmosphere object belongs to the area (`0x664e80` reloads the area's own): the next one starts from its data
        self.game.atmosphere.clear();
        // Persistent AOE records are not serialized yet. Tear down their script-owned buffs
        // before capturing the visited area, rather than saving buffs with a missing creator.
        self.clear_area_aoes(area);
        // The area's object state as the Exit event left it, kept for the save before the objects go
        let resref = self
            .object(area)
            .map(|o| o.resref.clone())
            .unwrap_or_default();
        if !resref.is_empty() {
            let stores = self.stores_on_leaving();
            self.visited_stores.insert(resref.clone(), stores);
            let objects = self.area_save_objects();
            let triggers = self.area_save_triggers();
            self.visited_triggers.insert(resref.clone(), triggers);
            let waypoints = self.waypoint_records();
            let sounds = self.current_sound_records();
            self.visited_sounds.insert(resref.clone(), sounds);
            let vars: Vec<(String, nwscript::Variable)> = self
                .object(area)
                .map(|o| {
                    o.saved_vars()
                        .entries()
                        .into_iter()
                        .map(|(n, v)| (n.to_string(), v.clone()))
                        .collect()
                })
                .unwrap_or_default();
            self.visited_area_vars.insert(resref.clone(), vars);
            // The area's records are the port's ids from now on (the objects it left), not the save's
            self.saved_keyed_areas.remove(&resref);
            // The saved ids of the objects left, by their port ids now (`visited_saved_ids`): an object the session made has
            // none, and gets no id back on an entry. Made here, while the ids are current, not on the next entry.
            let saved_of: std::collections::HashMap<u32, u32> = self
                .saved_ids
                .iter()
                .map(|(&saved, id)| (id.0, saved))
                .collect();
            let ids: std::collections::HashMap<u32, u32> = objects
                .0
                .iter()
                .map(|p| p.id)
                .chain(objects.1.iter().map(|c| c.id))
                .chain(waypoints.iter().filter_map(|r| {
                    r.get(crate::save_session::OBJECT_ID)
                        .and_then(crate::save_session::int_of)
                        .map(|id| id as u32)
                }))
                .filter_map(|id| saved_of.get(&id).map(|&saved| (id, saved)))
                .collect();
            self.visited_saved_ids.insert(resref.clone(), ids);
            self.visited_waypoints.insert(resref.clone(), waypoints);
            if let Some(class) = self.game.int_set(area, "LoadedCreatureDetail") {
                self.visited_detail_classes.insert(resref.clone(), class);
            }
            self.visited_areas.insert(resref, objects);
        }
        let owned: Vec<ObjectId> = self
            .objects
            .ids()
            .filter(|&id| self.objects.get(id).is_some_and(|o| o.area == Some(area)))
            .collect();
        // A camp's companions (the party's members, and the ones the camp left) are not the camp's. They lose the
        // area and stay in the world, as the party does across an area change, so the party picker can take them back.
        let followers = self.followers();
        // A pool member (a companion who left the party, such as Jowan after the phylactery) is kept the same way: the
        // party picker and GetPartyPoolList still answer him, so his object must survive the area.
        let pooled = self.pool_members();
        let kept = kept_on_leaving(&owned, &followers, &pooled, self.in_camp(), |id| {
            self.is_camp_companion(id)
        });
        for &id in &kept {
            if let Some(object) = self.objects.get_mut(id) {
                object.area = None;
            }
        }
        let owned: Vec<ObjectId> = owned.into_iter().filter(|id| !kept.contains(id)).collect();
        // An item that a creature staying in the world carries (the hero's sword, bought or given in
        // the last area) is not the area's: it leaves with its holder. It is cleared from the area
        // here, so the removal below keeps it and its rules record. Before this the hero's gear was
        // removed with the area and the inventory kept dangling ids (the sword gave no damage).
        // The party backpack is the same: an item in it is the party's, so it is kept too (a potion
        // given in the village was lost at the night transition, because the backpack kept its id).
        for &id in &owned {
            let carried_by_stayer = self.in_backpack(id)
                || self
                    .owner_of(id)
                    .is_some_and(|owner| !owned.contains(&owner));
            if carried_by_stayer {
                if let Some(object) = self.objects.get_mut(id) {
                    if object.object_type & object_type::ITEM != 0 {
                        object.area = None;
                    }
                }
            }
        }
        // A party member that stays keeps its objects, not its orders: a follower has no area, so it is not removed
        // with this one, and a walk it had (to its formation slot in the area left) would go on in the next area.
        // Its orders are cancelled, and its follow retry starts again.
        for id in self.party_members() {
            if !owned.contains(&id) {
                self.clear_commands(id, true);
                self.ai.follow_retry.remove(&id);
            }
        }
        for id in owned {
            if self.objects.get(id).is_some_and(|o| o.area == Some(area)) {
                self.remove(id);
            }
        }
        self.remove(area);
        // The saved ids of the objects removed with the area go with them: a port id is reused by a later object, and
        // a save would map that object to a saved id it never had.
        let gone: Vec<u32> = self
            .saved_ids
            .iter()
            .filter(|(_, id)| {
                !self.contains(**id)
                    && crate::world_map::map_tag_of_handle(**id).is_none()
                    && !crate::world_map::pin_index_of_handle(**id)
                        .is_some_and(|i| self.ui().world_map.pin_at(i).is_some())
            })
            .map(|(&saved, _)| saved)
            .collect();
        for saved in gone {
            self.saved_ids.remove(&saved);
        }
        // The party carries over into the next area, but its queued commands were made for this one (a walk to a
        // point of the area just left, which Alistair kept after the tower stairs). They are cancelled with
        // ClearAllCommands semantics (static commands stay). Unverified: whether the engine's area unload does this.
        for owner in self.actions.queue_owners() {
            self.clear_commands(owner, true);
        }
    }

    /// Whether the current area's ARE sets `NoRest` (read by the loader 0x682a70; the exe's consumers of the byte are not found,
    /// and the original has no rest action, so nothing in the port asks it yet). Pass 734.
    pub fn area_no_rest(&self) -> bool {
        self.current_area()
            .and_then(|a| self.object(a))
            .is_some_and(|a| a.vars.contains(AREA_NO_REST))
    }

    /// Build the area object and its instance objects, and make the area current. The VARS
    /// tables are read from the ARE again, since [`Area`] does not keep them. Everything is
    /// read before anything is added, so a failed load leaves the world unchanged.
    fn load_area(&mut self, area: &Area) -> Result<ObjectId> {
        let data = self.resources.get(&area.resref, file_type("are"))?;
        let gff = Gff3::parse_expecting(&data, ARE_TYPE)?;
        let top = gff.top();

        let mut object = Object::new(object_type::AREA, &area.tag);
        object.resref = area.resref.clone();
        object.loc_name = area.name.clone();
        object.script = area.script.clone().and_then(|s| non_empty(&s));
        object.event_scripts = area_event_scripts(&area.event_scripts);
        object.vars = read_vars(&top)?;
        if area.no_rest {
            object.set_var(AREA_NO_REST.to_string(), Variable::Int(1));
        }
        object.enable_events(true);

        let sound_tags: Vec<String> = top.list("SoundList").map_or_else(
            |_| Vec::new(),
            |list| {
                list.iter()
                    .map(|e| e.get_string("Tag").ok().flatten().unwrap_or_default())
                    .collect()
            },
        );
        let area_sounds = crate::save_area_sounds::sound_records(&top);
        let mut instances = Vec::new();
        // The creatures' instance ranks, by their index in `instances` (set once each is inserted).
        let mut instance_ranks = std::collections::BTreeMap::new();
        // The creatures placed with `WeaponsDrawn`, by their index in `instances`.
        let mut instance_drawn = std::collections::BTreeSet::new();
        let waypoints = instance_structs(&top, "WaypointList", area.waypoints.len())?;
        for (waypoint, gff) in area.waypoints.iter().zip(&waypoints) {
            let mut o = Object::new(object_type::WAYPOINT, &waypoint.tag);
            o.position = waypoint.position;
            o.orientation = waypoint.orientation;
            o.script = waypoint.script.clone().and_then(|s| non_empty(&s));
            o.vars = read_vars(gff)?;
            instances.push(o);
        }

        let placeables = instance_structs(&top, "PlaceableList", area.placeables.len())?;
        for (placeable, gff) in area.placeables.iter().zip(&placeables) {
            let mut o = Object::new(object_type::PLACEABLE, &placeable.tag);
            o.resref = placeable.template_resref.clone();
            o.loc_name = placeable.name.clone();
            o.active = placeable.active;
            o.usable = placeable.usable;
            o.team = placeable.team_id.map(|t| t as i32);
            o.position = placeable.position;
            o.orientation = placeable.orientation;
            o.script = placeable.script.clone().and_then(|s| non_empty(&s));
            o.conversation = placeable.conversation.clone();
            // The instance's InitialState is the placeable's state from the start (1 when locked).
            o.overrides.placeable_state = placeable.initial_state;
            o.overrides.placeable_fields = placeable.fields.clone();
            let utp = self.blueprint(&placeable.template_resref, "utp", b"UTP ");
            o.vars = blueprint_vars(utp.as_ref(), gff)?;
            seed_blueprint_vars(&mut o, utp.as_ref(), gff)?;
            o.enable_events(true);
            instances.push(o);
        }

        let creatures = instance_structs(&top, "CreatureList", area.creatures.len())?;
        for (index, (creature, gff)) in area.creatures.iter().zip(&creatures).enumerate() {
            let importance = gff.get_sint("Importance")?.map(|value| value as i32);
            if let (Some(class), Some(importance)) = (self.creature_detail_class(), importance) {
                if importance > class {
                    continue;
                }
            }
            let mut o = Object::new(object_type::CREATURE, &creature.tag);
            o.importance = importance;
            o.are_index = Some(index);
            o.resref = creature.template_resref.clone();
            let utc = self.cached_blueprint(&creature.template_resref, "utc", b"UTC ");
            o.loc_name = creature.name.clone();
            if o.loc_name.str_ref == aurora::locstring::STRREF_INVALID
                && o.loc_name.strings.is_empty()
            {
                if let Some(utc) = &utc {
                    o.loc_name = crate::object::locstring(&utc.top(), "LocName");
                }
            }
            o.active = creature.active;
            o.static_creature = !creature.active;
            o.position = creature.position;
            o.orientation = creature.orientation;
            o.script = creature
                .script
                .clone()
                .and_then(|s| non_empty(&s))
                .or_else(|| {
                    // The instance carries no script of its own: the blueprint's (creature_core).
                    crate::object::script(&utc.as_ref()?.top()).ok().flatten()
                });
            o.conversation = creature_conversation(&creature.dialog_resref, || {
                utc.as_ref()?
                    .top()
                    .get_string("DialogResRef")
                    .ok()
                    .flatten()
            });
            o.team = creature.team_id.map(|t| t as i32);
            // The blueprint's VarTable under the instance's: `Creature::load` reads the blueprint's, then the instance's.
            o.vars = blueprint_vars(utc.as_deref(), gff)?;
            seed_blueprint_vars(&mut o, utc.as_deref(), gff)?;
            o.enable_events(true);
            if creature.weapons_drawn {
                instance_drawn.insert(instances.len());
            }
            if let Some(rank) = creature.rank {
                // The instance's rank overrides the blueprint's (pass 421): set before the spawn script reads it.
                instance_ranks.insert(instances.len(), rank as i32);
            }
            instances.push(o);
        }

        let triggers = instance_structs(&top, "TriggerList", area.triggers.len())?;
        let mut volumes = Vec::with_capacity(area.triggers.len());
        for (trigger, gff) in area.triggers.iter().zip(&triggers) {
            let blueprint = self.blueprint(&trigger.template_resref, "utt", b"UTT ");
            let (o, volume) = World::trigger_object(trigger, blueprint.as_ref(), gff)?;
            instances.push(o);
            volumes.push(volume);
        }

        let mut store_instances = Vec::new();
        if top.has_field("StoreList") {
            for entry in top
                .list("StoreList")?
                .iter()
                .filter(|entry| entry.id() == 11)
            {
                store_instances.push((
                    entry.get_string("TemplateResRef")?.unwrap_or_default(),
                    entry.get_string("Tag")?.unwrap_or_default(),
                    crate::object::position(&entry)?,
                    crate::object::orientation(&entry)?,
                    entry.get_sint_or("Active", 1)? != 0,
                    read_vars(&entry)?,
                ));
            }
        }
        let id = self.insert(object);
        if let Some(class) = self.creature_detail_class() {
            self.game.set_int(id, "LoadedCreatureDetail", class);
        }
        self.current_area = Some(id);
        self.enter_exploration_map(area);
        self.enter_room_layout(area);
        self.sound_tags = sound_tags;
        self.area_sounds = area_sounds;
        self.sound_states.clear();
        self.actions.set_area_source(id, area.clone());
        let mut spawned = Vec::new();
        let mut volumes = volumes.into_iter();
        for (index, mut o) in instances.into_iter().enumerate() {
            o.area = Some(id);
            let creature = o.object_type & object_type::CREATURE != 0;
            let placed_equipment = o.are_index
                .and_then(|index| area.creatures.get(index))
                .map_or(&[][..], |creature| creature.equipped.as_slice());
            let placeable = o.object_type & object_type::PLACEABLE != 0;
            let is_trigger = o.object_type & object_type::TRIGGER != 0;
            let oid = self.insert(o);
            if placeable {
                if let Some(gff) = index
                    .checked_sub(area.waypoints.len())
                    .and_then(|i| placeables.get(i))
                {
                    let a = gff.get_sint_or("RoomID1", -1)? as i32;
                    let b = gff.get_sint_or("RoomID2", -1)? as i32;
                    if a >= 0 && b >= 0 && a != b {
                        self.register_room_portal(oid, a, b);
                    }
                }
            }
            // The waypoints come first among the instances, in the area file's order
            if let Some(waypoint) = area.waypoints.get(index) {
                self.waypoint_notes.insert(oid, waypoint.note());
            }
            if creature {
                if let Some(&rank) = instance_ranks.get(&index) {
                    self.game.set_int(oid, "Rank", rank);
                }
                self.ensure_creature_with_equipment(oid, placed_equipment);
                if instance_drawn.contains(&index) {
                    // The record's byte +10 and the drawn state: the creature stands with its weapons out
                    self.set_weapons_unsheathed(oid, true);
                    if let Some(record) = self.rules.creatures.get_mut(&oid) {
                        record.kept_drawn = true;
                    }
                }
            }
            if creature || placeable {
                spawned.push(oid);
            }
            if is_trigger {
                // Triggers were pushed in the order of their volumes.
                if let Some(volume) = volumes.next() {
                    self.triggers.add(oid, volume);
                }
            }
        }
        // The first update after this records who stands in each trigger, and fires nothing.
        self.triggers.expect_seed();
        let saved_stores = self.visited_stores.remove(&area.resref).or_else(|| {
            self.loaded
                .tree
                .as_ref()
                .and_then(|root| crate::save_session::area_store_records(root, &area.resref))
        });
        if let Some(records) = saved_stores {
            self.restore_store_records(records);
        } else {
            for (template, tag, position, orientation, active, vars) in store_instances {
                if let Some(store) = self.open_store(&template) {
                    if !tag.is_empty() {
                        self.set_tag(store, &tag);
                    }
                    let object = self.object_mut(store).expect("new store");
                    object.position = position;
                    object.orientation = orientation;
                    object.active = active;
                    object.vars = vars;
                }
            }
        }
        self.spawn_events(&spawned);
        Ok(id)
    }

    /// The engine spawns the area's creatures and placeables like the ones scripts create: SPAWN
    /// runs their script (`creature_core`, and `placeable_core`, which generates a container's
    /// treasure once; unverified for placed objects). That is all the area load sends. The ambient
    /// chain starts from the creature's own SPAWN script when its `AMBIENT_SYSTEM_STATE` has bit 1
    /// (`Ambient_SpawnStart`, `creature_core` 0x11F35), and nothing else starts it: DAOrigins.exe
    /// has no literal event 1026 (AMBIENT_CONTINUE) at any code address except two unrelated
    /// `mov` immediates (pass 347), so the port sends none at spawn either.
    ///
    /// A creature whose blueprint sets `CREATURE_SPAWN_DEAD` 1 (the Taig's `bdn200cr_dead_genlock` bodies) spawns dead:
    /// `creature_core` sets its gore level and returns before `rules_core`, so no script kills it. The real saves hold
    /// such bodies dead with the death effect and no health entry (pass 130), the state of a dead-on-load record; the
    /// exe's native reader of the variable (`0x4e85c0`'s list) is not traced, so the death is the load's, with no events.
    /// Mode 2 instead carries the simulated death effect (1045), which encounter scripts remove
    /// after clearing the variable. These actors never run a real death or body-bag sequence.
    pub(crate) fn spawn_events(&mut self, spawned: &[ObjectId]) {
        for &id in spawned {
            self.fire(id, EventType::SPAWN, ObjectId::INVALID);
            match self.spawn_death_mode(id) {
                1 => {
                    self.script.state.mark_dead(id, true);
                    self.rules.restore_current(id, crate::rules::tables::HEALTH, 0.0);
                }
                2 => {
                    use crate::rules::effects::{DurationType, EffectSpec, SIMULATE_DEATH};
                    if !self.rules.creature_has_effect(id, SIMULATE_DEATH) {
                        self.apply_effect(id, EffectSpec::new(
                            SIMULATE_DEATH, DurationType::Permanent, 0.0, ObjectId::INVALID,
                        ));
                    }
                }
                _ => {}
            }
        }
    }

    /// [`World::blueprint`], parsed once and kept: the same blueprint is read on every perception
    /// update and every object routine, and a blueprint does not change during a game.
    pub(crate) fn cached_blueprint(
        &self,
        resref: &str,
        ext: &str,
        magic: &[u8; 4],
    ) -> Option<Rc<Gff3>> {
        let file_type = u32::from_be_bytes(*magic);
        if let Some(found) = self
            .blueprints
            .borrow()
            .get(&file_type)
            .and_then(|by_name| by_name.get(resref))
        {
            return found.clone();
        }
        let gff = self.blueprint(resref, ext, magic).map(Rc::new);
        self.blueprints
            .borrow_mut()
            .entry(file_type)
            .or_default()
            .insert(resref.to_string(), gff.clone());
        gff
    }

    /// The parsed script `name`, loaded from the resources on first use.
    pub(crate) fn load_script(&mut self, name: &str) -> std::result::Result<Rc<Ncs>, String> {
        // Scripts name each other bare, with `.nss` and with `.ncs`, and C++ resolves them all to
        // the same resource (`TypeMan.setFileType`). Drop any such extensions, repeatedly, so
        // "bdcar_core.nss.ncs" finds "bdcar_core".
        let mut base = name;
        loop {
            let stripped = [".ncs", ".nss"].iter().find_map(|ext| {
                base.len()
                    .checked_sub(ext.len())
                    .filter(|&at| base.is_char_boundary(at) && base[at..].eq_ignore_ascii_case(ext))
                    .map(|at| &base[..at])
            });
            match stripped {
                Some(rest) => base = rest,
                None => break,
            }
        }
        let key = base.to_ascii_lowercase();
        if let Some(script) = self.scripts.get(&key) {
            return Ok(script.clone());
        }
        let bytes = self
            .resources
            .get(base, file_type("ncs"))
            .map_err(|e| e.to_string())?;
        let script = Rc::new(Ncs::parse(&bytes).map_err(|e| e.to_string())?);
        self.scripts.insert(key, script.clone());
        Ok(script)
    }

    /// Make `script` available under `name` without reading it from the resources.
    #[cfg(test)]
    pub(crate) fn insert_script(&mut self, name: &str, script: Ncs) {
        self.scripts
            .insert(name.to_ascii_lowercase(), Rc::new(script));
    }
}

/// Whether object searches see an object of this type. The module and the area are not in the
/// C++ campaign container, so they are not found by tag or by distance.
/// The objects of the area being left that stay in the world with no area: the party's followers (they leave
/// with the party, as the hero does, so their object, tag and state survive), the pool members (companions
/// who left the party but are still recruited), and in a camp the companions the camp keeps
/// (`is_camp_companion`). A follower that the area owned used to be removed with it and respawned from its
/// resref on the next area, which lost its tag (a Merrill that was not found by tag).
fn kept_on_leaving(
    owned: &[ObjectId],
    followers: &[ObjectId],
    pooled: &[ObjectId],
    in_camp: bool,
    is_camp_companion: impl Fn(ObjectId) -> bool,
) -> Vec<ObjectId> {
    owned
        .iter()
        .copied()
        .filter(|id| {
            followers.contains(id) || pooled.contains(id) || (in_camp && is_camp_companion(*id))
        })
        .collect()
}

fn is_searchable(object_type: u32) -> bool {
    object_type & (object_type::MODULE | object_type::AREA) == 0
}

fn file_type(ext: &str) -> u16 {
    filetype::from_extension(ext).expect("known file type")
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// A creature's own conversation, the `DialogResRef` that `BeginConversation` with an empty
/// resref runs (the C++ `Creature` reads it from the UTC, the instance's value over the
/// blueprint's). `blueprint` is asked only when the instance sets none.
fn creature_conversation(instance: &str, blueprint: impl FnOnce() -> Option<String>) -> String {
    non_empty(instance).or_else(blueprint).unwrap_or_default()
}

/// The structs of an ARE instance list. `expected` is the number the area reader found; a
/// mismatch means the two readers disagree, and is reported rather than guessed around.
fn instance_structs<'a>(
    top: &Gff3Struct<'a>,
    label: &str,
    expected: usize,
) -> Result<Vec<Gff3Struct<'a>>> {
    let structs: Vec<Gff3Struct<'a>> = if top.has_field(label) {
        top.list(label)?.iter().collect()
    } else {
        Vec::new()
    };
    if structs.len() != expected {
        return format_err(format!(
            "{label} has {} entries, the area reader found {expected}",
            structs.len()
        ));
    }
    Ok(structs)
}

/// Read a GFF3 VarTable. Entries with no name are skipped. Like `Object::readVarTable`, an
/// unknown type is an error.
pub(crate) fn read_vars(gff: &Gff3Struct<'_>) -> Result<VariableContainer> {
    let mut vars = VariableContainer::default();
    read_var_table_into(&mut vars, gff)?;
    Ok(vars)
}

/// The blueprint's locals the instance does not override are seeds (pass 479). A creature's or placeable's blueprint holds the
/// declared default of every local (a UTC holds all 97 of `var_creature`), and the original's saves hold a value only once a
/// script or a load sets it (pass 473). The instance's own values are not seeds: they are saved, as a trigger's are
/// (`trigger_object`).
fn seed_blueprint_vars(
    object: &mut Object,
    blueprint: Option<&Gff3>,
    instance: &Gff3Struct<'_>,
) -> Result<()> {
    let Some(blueprint) = blueprint else {
        return Ok(());
    };
    let mut from_blueprint = VariableContainer::default();
    read_var_table_into(&mut from_blueprint, &blueprint.top())?;
    let mut from_instance = VariableContainer::default();
    read_var_table_into(&mut from_instance, instance)?;
    for (name, value) in from_blueprint.entries() {
        if !from_instance.contains(name) {
            object.seeded.insert(name.to_string(), value.clone());
        }
    }
    Ok(())
}

/// Whether two variables hold the same value of the same type (a seeded default against the object's current value).
fn same_variable(a: &Variable, b: &Variable) -> bool {
    match (a, b) {
        (Variable::Int(x), Variable::Int(y)) => x == y,
        (Variable::Float(x), Variable::Float(y)) => x == y,
        (Variable::String(x), Variable::String(y)) => x == y,
        (Variable::Object(x), Variable::Object(y)) => x == y,
        _ => false,
    }
}

/// The variables of a placeable or a creature: its blueprint's VarTable, overridden by the instance's. A placeable's
/// (a door's `PLC_AT_DEST_AREA_TAG`, say) is read by its transition script, so both must be here. A creature's:
/// the exe's creature loader (`FUN_0069aad0`, pass 341) reads the blueprint's VarTable and then the instance's, and
/// its setter overwrites a local that is already there, so the instance wins a clash (NOTES, Pass 341).
fn blueprint_vars(
    blueprint: Option<&Gff3>,
    instance: &Gff3Struct<'_>,
) -> Result<VariableContainer> {
    let mut vars = VariableContainer::default();
    if let Some(utp) = blueprint {
        read_var_table_into(&mut vars, &utp.top())?;
    }
    read_var_table_into(&mut vars, instance)?;
    Ok(vars)
}

/// Read the VarTable of `gff` into `vars`, setting over any entry already there. See [`read_vars`].
pub(crate) fn read_var_table_into(
    vars: &mut VariableContainer,
    gff: &Gff3Struct<'_>,
) -> Result<()> {
    if !gff.has_field("VarTable") {
        return Ok(());
    }
    for entry in gff.list("VarTable")?.iter() {
        let name = entry.get_string("Name")?.unwrap_or_default();
        let ty = entry.get_uint("Type")?.unwrap_or(0);
        if name.is_empty() {
            continue;
        }
        let (array, value) = match ty {
            // FUN_00704240 has no case for type 0: the entry sets nothing.
            0 => continue,
            // Type 4 is an object local, set to OBJECT_INVALID (FUN_00703e70 stores 0xffffffff in the object
            // array): the `AI_*` entries of a creature blueprint. It is not a void value in no array.
            4 => (slot::OBJECT, Variable::Object(ObjectId::INVALID)),
            1 => (
                slot::INT,
                Variable::Int(entry.get_sint("Value")?.unwrap_or(0) as i32),
            ),
            2 => (
                slot::FLOAT,
                Variable::Float(entry.get_double("Value")?.unwrap_or(0.0) as f32),
            ),
            3 => (
                slot::STRING,
                Variable::String(entry.get_string("Value")?.unwrap_or_default()),
            ),
            // A resource (a resref, such as a trigger's TRIG_TALK_DIALOG_OVERRIDE) has a record array of its own:
            // GetLocalResource reads it there, not in the string array.
            12 => (
                slot::RESOURCE,
                Variable::String(entry.get_string("Value")?.unwrap_or_default()),
            ),
            _ => return format_err(format!("Unknown variable type {ty} (\"{name}\")")),
        };
        vars.set_in(array, name, value);
    }
    Ok(())
}

/// Read the VARS entries of a campaign CIF (GFF4). As in `Object::readVarTable`, an entry is
/// skipped unless it has a name, a type other than 0, and a value field.
fn read_cif_vars(path: &Path) -> Result<VariableContainer> {
    cif_vars(std::fs::read(path)?)
}

fn cif_vars(data: Vec<u8>) -> Result<VariableContainer> {
    let gff = Gff4::parse_with_type(data, CIF_TYPE)?;
    let top = gff.top_level();

    let mut vars = VariableContainer::default();
    let entries = top
        .get_struct_list(GFF4_SCRIPT_VAR_TABLE)?
        .unwrap_or_default();
    for entry in entries.into_iter().flatten() {
        if entry.label() != VARS_LABEL {
            continue;
        }
        if let Some((slot, name, value)) = read_gff4_var(&entry)? {
            vars.set_in(slot, name, value);
        }
    }
    Ok(vars)
}

/// The slot a CIF variable of this type goes in (`None` for a type the engine has no array for). A type-12 resource
/// (`PARTY_BANTER_DIALOG_FILE`, `PARTY_TRIGGER_DIALOG_FILE`, `PARTY_OVERRIDE_DIALOG`) goes in the resource slot that
/// `GetLocalResource` reads, not the string slot.
fn cif_var_slot(ty: u64) -> Option<u8> {
    match ty {
        4 => Some(0),
        1 => Some(slot::INT),
        2 => Some(slot::FLOAT),
        3 => Some(slot::STRING),
        12 => Some(slot::RESOURCE),
        _ => None,
    }
}

fn read_gff4_var(entry: &Gff4Struct<'_>) -> Result<Option<(u8, String, Variable)>> {
    let name = entry.get_string(GFF4_VAR_NAME)?.unwrap_or_default();
    let ty = entry.get_uint(GFF4_VAR_TYPE)?.unwrap_or(0);
    let value = match entry.get_generic(GFF4_VAR_VALUE)? {
        Some(value) if !name.is_empty() && ty != 0 && value.field(0)?.is_some() => value,
        _ => return Ok(None),
    };
    let Some(slot) = cif_var_slot(ty) else {
        return format_err(format!("Unknown variable type {ty} (\"{name}\")"));
    };
    let variable = match ty {
        4 => Variable::Void,
        1 => Variable::Int(value.get_sint(0)?.unwrap_or(0) as i32),
        2 => Variable::Float(value.get_f64(0)?.unwrap_or(0.0) as f32),
        _ => Variable::String(value.get_string(0)?.unwrap_or_default()),
    };
    Ok(Some((slot, name, variable)))
}

/// Pass 473: the variables a save writes for an object leave out the declared defaults the object was seeded with and
/// still holds (the original's saves hold only what was set), and keep every other variable.
#[cfg(test)]
mod saved_vars_tests {
    use super::*;

    #[test]
    fn a_seeded_default_the_object_still_holds_is_not_saved() {
        let mut object = Object::new(object_type::AREA, "ar");
        // A declared default, seeded and not changed: not saved.
        object.vars.set("AREA_COUNTER_1", Variable::Int(0));
        object
            .seeded
            .insert("AREA_COUNTER_1".into(), Variable::Int(0));
        // A declared default a script changed: saved with its new value.
        object.vars.set("AREA_COUNTER_2", Variable::Int(0));
        object
            .seeded
            .insert("AREA_COUNTER_2".into(), Variable::Int(0));
        object.vars.set("AREA_COUNTER_2", Variable::Int(5));
        // A variable nothing seeded (a script set it, or a blueprint): saved even at 0.
        object
            .vars
            .set("ENTERED_FOR_THE_FIRST_TIME", Variable::Int(0));
        // A seeded string the object changed to a different type: saved.
        object.vars.set("CODEX_PLOT_NAME_1", Variable::Int(0));
        object
            .seeded
            .insert("CODEX_PLOT_NAME_1".into(), Variable::String(String::new()));

        let saved = object.saved_vars();
        let mut names: Vec<(String, Variable)> = saved
            .entries()
            .into_iter()
            .map(|(n, v)| (n.to_string(), v.clone()))
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        let names: Vec<&str> = names.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "AREA_COUNTER_2",
                "CODEX_PLOT_NAME_1",
                "ENTERED_FOR_THE_FIRST_TIME"
            ]
        );
    }

    /// Pass 476: the values an area or the module is made with (its file's VarTable: the ARE, the CIF) are not in the
    /// original's saves until a script or a restore sets them; the port's save held them (AREA_ID, PARTY_PICKER_ENABLED,
    /// 34 area and 84 campaign entries over the 21 saves). A trigger's blueprint value is seeded, its instance's is not.
    /// A script's write of one is saved.
    #[test]
    fn a_file_value_an_area_module_or_trigger_is_made_with_is_not_saved_until_it_is_set() {
        let mut world = test_world();
        let mut area = Object::new(object_type::AREA, "ar");
        area.vars.set("AREA_ID", Variable::Int(1810));
        area.vars.set("PARTY_PICKER_ENABLED", Variable::Int(1));
        let area = world.insert(area);
        // A trigger's blueprint value (seeded where the instance is made) and the instance's own value (not seeded).
        let mut trigger = Object::new(object_type::TRIGGER, "tr");
        trigger
            .vars
            .set("TRIG_TALK_SPEAKER", Variable::String("NONE".into()));
        trigger
            .seeded
            .insert("TRIG_TALK_SPEAKER".into(), Variable::String("NONE".into()));
        trigger.vars.set(
            "TRIG_TALK_LISTENER",
            Variable::String("den200cr_habren_servant".into()),
        );
        let trigger = world.insert(trigger);
        let mut module = Object::new(object_type::MODULE, "module");
        module.vars.set(
            "PARTY_TRIGGER_DIALOG_FILE",
            Variable::String("party_barks.dlg".into()),
        );
        let module = world.insert(module);

        for id in [area, module] {
            let saved = world.object(id).expect("inserted").saved_vars();
            assert_eq!(
                saved.entries().len(),
                0,
                "a file value the object holds unchanged is not saved"
            );
        }
        let saved: Vec<String> = world
            .object(trigger)
            .expect("inserted")
            .saved_vars()
            .entries()
            .into_iter()
            .map(|(n, _)| n.to_string())
            .collect();
        assert_eq!(
            saved,
            ["TRIG_TALK_LISTENER"],
            "a trigger's blueprint value is not saved, its instance's value is"
        );
        world
            .object_mut(area)
            .expect("inserted")
            .set_var("AREA_ID", Variable::Int(1810));
        let saved = world.object(area).expect("inserted").saved_vars();
        assert_eq!(
            saved
                .entries()
                .into_iter()
                .map(|(n, _)| n.to_string())
                .collect::<Vec<_>>(),
            ["AREA_ID"],
            "a value a script or a restore set is saved, even at the file's value"
        );
    }
}

#[cfg(test)]
pub(crate) fn test_world() -> World {
    World::new(Arc::new(ResMan::new(aurora::hash::HashAlgo::Fnv64)))
}

/// The area's per-event scripts, keyed by the event type that runs each one. `OnEnter` and
/// `OnExit` take ENTER and EXIT, the event types of the same names. `OnHeartbeat` takes
/// HEARTBEAT2, which only fires for an object whose heartbeat was started, so an area's
/// heartbeat script does not run unless something starts it. `OnUserDefined` has no event type
/// mapped yet and is not kept. All of these mappings are unverified against the binary.
fn area_event_scripts(scripts: &crate::area::AreaScripts) -> Vec<(EventType, String)> {
    [
        (EventType::ENTER, &scripts.on_enter),
        (EventType::EXIT, &scripts.on_exit),
        (EventType::HEARTBEAT2, &scripts.on_heartbeat),
    ]
    .into_iter()
    .filter_map(|(event, script)| script.clone().map(|s| (event, s)))
    .collect()
}

/// The area load events, in the order an area fires them after its ENTER: PRE_LOAD_EXIT (38), then
/// SPECIAL (40), then POST_LOAD_EXIT (39). Settled from the install's area scripts, not the exe: an
/// after-siege block guarded by AREA_DO_ONCE_A runs in SPECIAL and is skipped when POST_LOAD_EXIT
/// sets that local first (`bhn200ar_castle_after_siege`, see NOTES, "Area load order"). The C++
/// reference fires 38, 39, 40 (`campaign.cpp` 406-411); the exe has not been read for this.
pub(crate) const AREA_LOAD_ORDER: [EventType; 3] = [
    EventType::AREA_LOAD_PRE_LOAD_EXIT,
    EventType::AREA_LOAD_SPECIAL,
    EventType::AREA_LOAD_POST_LOAD_EXIT,
];

/// The area load events of a save load (`enter_area_from_save`): AREA_LOAD_SAVE_PRE_LOAD_EXIT (42),
/// AREA_LOAD_SAVE_SPECIAL (41), AREA_LOAD_SAVE_POST_LOAD_EXIT (43). The order is inferred by analogy with
/// the first entry's 38, 40, 39 and is not read from the exe. The install's area scripts handle 41 to 43 in
/// 11 areas (census, `scratchpad/area_census/eq_summary.txt`), and the 43 branch of
/// `pre100ar_kings_camp_night` checks a plot and then runs the party's setup: restore-only work. ENTER (8)
/// still fires first on a load (a guess).
pub(crate) const AREA_LOAD_SAVE_ORDER: [EventType; 3] = [
    EventType::AREA_LOAD_SAVE_PRE_LOAD_EXIT,
    EventType::AREA_LOAD_SAVE_SPECIAL,
    EventType::AREA_LOAD_SAVE_POST_LOAD_EXIT,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_autosave_waits_for_unprocessed_and_foreground_conversations() {
        use crate::script::funcs_state::ConversationRequest;

        let mut world = test_world();
        world.script.state.autosave_due = true;
        assert!(world.take_autosave());
        assert!(!world.take_autosave());

        let speaker = world.create_fake_pc();
        world.script.state.autosave_due = true;
        world.script.state.conversations.push(ConversationRequest {
            speaker,
            listener: speaker,
            resref: "test_conversation".to_string(),
        });
        assert!(!world.take_autosave());
        assert_eq!(world.take_conversations().len(), 1);

        world.set_talk_running(true);
        assert!(!world.take_autosave());
        world.set_talk_running(false);
        assert!(world.take_autosave());
        assert!(!world.take_autosave());
    }

    /// Pass 767: the module CIF's type-12 resource locals (the party banter files) go in the resource slot that
    /// `GetLocalResource` reads, and a string local stays in the string slot. (The GFF4 writer cannot write a string
    /// inside a generic yet, so the slot choice is tested on its own.)
    #[test]
    fn a_cif_resource_local_is_read_into_the_resource_slot() {
        assert_eq!(cif_var_slot(12), Some(slot::RESOURCE));
        assert_eq!(cif_var_slot(3), Some(slot::STRING));
        assert_eq!(cif_var_slot(1), Some(slot::INT));
        assert_eq!(cif_var_slot(7), None);
    }

    #[test]
    fn a_party_follower_leaves_the_area_with_the_party() {
        // Merrill followed the party out of the camp: her object (and so her tag) must stay, not be respawned.
        let owned = [ObjectId(10), ObjectId(11), ObjectId(12)];
        let followers = [ObjectId(10)];
        assert_eq!(
            kept_on_leaving(&owned, &followers, &[], false, |_| false),
            vec![ObjectId(10)],
            "outside a camp only the followers stay"
        );
        assert_eq!(
            kept_on_leaving(&owned, &followers, &[], true, |id| id == ObjectId(11)),
            vec![ObjectId(10), ObjectId(11)],
            "in a camp the camp's companions stay too"
        );
        assert!(kept_on_leaving(&owned, &[], &[], false, |_| true).is_empty());
    }

    #[test]
    fn a_pool_member_left_by_the_party_stays_in_the_area_it_left() {
        // Jowan left the party when the phylactery fired him: he is in the pool, not in the party, and his object
        // stays (GetPartyPoolList answers him; the confrontation's trigger looks him up there).
        let owned = [ObjectId(10), ObjectId(11)];
        assert_eq!(
            kept_on_leaving(&owned, &[], &[ObjectId(11)], false, |_| false),
            vec![ObjectId(11)],
            "a pool member stays, a plain area creature does not"
        );
    }

    /// Enter the area `resref` the way a transition does once the old one is left: the next area is the current one
    /// (`enter_area` also loads its ARE, which a test has no data for).
    fn enter_next_area(world: &mut World, resref: &str) -> ObjectId {
        let next = world.insert(Object::new(object_type::AREA, resref));
        world.current_area = Some(next);
        next
    }

    #[test]
    fn the_hero_keeps_its_object_id_and_its_abilities_and_xp_across_an_area_change() {
        // The hero belongs to no area, so leaving one does not remove him: his id, his script-added abilities and his
        // experience go on into the next area (the form of Round 102 was the plot's own removal, not this).
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let area = enter_next_area(&mut world, "cir330ar_fade_mage_asunder");
        world.grant_ability(hero, 10003);
        world.set_experience(hero, 31445.0);

        world.leave_area();
        assert!(world.contains(hero), "the hero stays in the world");
        assert_eq!(world.object(hero).and_then(|o| o.area), None);
        assert!(!world.contains(area), "the area it left is unloaded");
        enter_next_area(&mut world, "cir340ar_fade_templar_night");

        assert_eq!(world.hero(), Some(hero), "the hero's id is unchanged");
        assert!(world.creature_ability_list(hero).contains(&10003));
        assert_eq!(
            world.creature_property(hero, crate::rules::tables::EXPERIENCE, 3),
            31445.0
        );
    }

    /// Pass 694: the Darkspawn island has two creatures tagged `cir320cr_hurlock_1`, 40 m apart. The attack order of
    /// the play harness took the first registered one, found it out of reach and reported no creature, while the
    /// one in front of the hero stood a metre away. It takes the nearest living one of the current area.
    #[test]
    fn an_attack_order_finds_the_nearest_living_creature_of_a_shared_tag() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        enter_next_area(&mut world, "cir320ar_fade_darkspawn_inv");
        let place = |world: &mut World, x: f32| {
            let mut c = Object::new(object_type::CREATURE, "cir320cr_hurlock_1");
            c.position = [x, 0.0, 0.0];
            c.area = world.current_area;
            world.insert(c)
        };
        let far = place(&mut world, 40.0);
        let near = place(&mut world, 1.0);
        let dead = place(&mut world, 0.5);
        world.script.state.mark_dead(dead, true);
        assert_eq!(world.objects_with_tag("cir320cr_hurlock_1")[0], far);
        assert_eq!(
            world.nearest_living_creature_with_tag("cir320cr_hurlock_1", [0.0; 3], Some(30.0)),
            Some(near),
            "the near one, not the first registered, and not the dead one"
        );
        assert_eq!(
            world.nearest_living_creature_with_tag("cir320cr_hurlock_1", [0.0; 3], Some(0.7)),
            None,
            "nothing living within 0.7 m"
        );
        assert_eq!(
            world.nearest_living_creature_with_tag("cir320cr_hurlock_1", [0.0; 3], None),
            Some(near)
        );
    }

    #[test]
    fn an_effect_on_the_hero_stays_across_an_area_change() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        enter_next_area(&mut world, "cir330ar_fade_mage_asunder");
        let spec = crate::rules::effects::EffectSpec::new(
            1004,
            crate::rules::effects::DurationType::Permanent,
            0.0,
            hero,
        );
        world.apply_effect(hero, spec);

        world.leave_area();
        enter_next_area(&mut world, "cir340ar_fade_templar_night");

        assert_eq!(world.hero(), Some(hero), "the hero's id is unchanged");
        assert!(
            world
                .rules
                .creatures
                .get(&hero)
                .is_some_and(|c| c.effects.has_kind(1004)),
            "the effect is still on the hero"
        );
    }

    #[test]
    fn the_delayed_gm_change_event_is_enabled_on_every_object_with_events() {
        // The scripts DelayEvent 2000 to the module (module_core's handler) and to the creatures; with the event
        // disabled the dispatch drops it. The enabled set is the default for the module and the areas' objects.
        let mut module = Object::new(object_type::MODULE, "module");
        module.enable_events(true);
        assert!(module.event_enabled(EventType::DELAYED_GM_CHANGE));
        assert!(module.event_enabled(EventType::PERCEPTION_DISAPPEAR));
        assert!(module.event_enabled(EventType::AUTOPAUSE));
        assert!(
            !module.event_enabled(EventType(2002)),
            "only 2000 and 2001 are added"
        );
    }

    #[test]
    fn area_load_runs_pre_then_special_then_post() {
        assert_eq!(
            AREA_LOAD_ORDER,
            [
                EventType::AREA_LOAD_PRE_LOAD_EXIT,
                EventType::AREA_LOAD_SPECIAL,
                EventType::AREA_LOAD_POST_LOAD_EXIT,
            ]
        );
    }

    #[test]
    fn a_trigger_resource_variable_is_read_in_the_resource_array() {
        // The first door's trigger (bhm700tr_first_door) names its talk in a type 12 VarTable entry. The conversation
        // reads it with GetLocalResource, which searches the resource array, so the entry must be stored there.
        let mut utt = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"UTT "),
            u32::from_be_bytes(*b"V3.2"),
        );
        let entry = utt.top().add_list("VarTable").add_struct(0);
        entry.add_exostring("Name", "TRIG_TALK_DIALOG_OVERRIDE");
        entry.add_uint32("Type", 12);
        entry.add_resref("Value", "bhm700_firstdoor.dlg");
        let gff = Gff3::parse(&utt.to_bytes()).unwrap();
        let vars = read_vars(&gff.top()).unwrap();
        assert_eq!(
            vars.get_in(slot::RESOURCE, "TRIG_TALK_DIALOG_OVERRIDE")
                .and_then(|v| v.as_str().ok()),
            Some("bhm700_firstdoor.dlg")
        );
        assert!(vars
            .get_in(slot::STRING, "TRIG_TALK_DIALOG_OVERRIDE")
            .is_none());
    }

    #[test]
    fn a_blueprint_local_the_instance_does_not_override_is_a_seed_not_saved_until_set() {
        // Pass 479: a UTP holds its locals' declared defaults; the instance overrides one. The blueprint's value the instance
        // does not override is not saved while it is unchanged; the instance's own value, and one a script sets, are.
        let mut utp = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"UTP "),
            u32::from_be_bytes(*b"V3.2"),
        );
        let entry = utp.top().add_list("VarTable").add_struct(0);
        entry.add_exostring("Name", "PLC_DO_ONCE_A");
        entry.add_uint32("Type", 1);
        entry.add_sint32("Value", 0);
        let entry = utp.top().add_list("VarTable").add_struct(1);
        entry.add_exostring("Name", "PLC_AT_DEST_TAG");
        entry.add_uint32("Type", 3);
        entry.add_exostring("Value", "none");
        let blueprint =
            Gff3::parse_expecting(&utp.to_bytes(), u32::from_be_bytes(*b"UTP ")).unwrap();

        let mut git = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"GIT "),
            u32::from_be_bytes(*b"V3.2"),
        );
        let entry = git.top().add_list("VarTable").add_struct(0);
        entry.add_exostring("Name", "PLC_AT_DEST_TAG");
        entry.add_uint32("Type", 3);
        entry.add_exostring("Value", "bec100wp_from_home");
        let instance =
            Gff3::parse_expecting(&git.to_bytes(), u32::from_be_bytes(*b"GIT ")).unwrap();

        let mut object = Object::new(object_type::PLACEABLE, "door");
        object.vars = blueprint_vars(Some(&blueprint), &instance.top()).unwrap();
        seed_blueprint_vars(&mut object, Some(&blueprint), &instance.top()).unwrap();
        let names = |object: &Object| -> Vec<String> {
            object
                .saved_vars()
                .entries()
                .into_iter()
                .map(|(n, _)| n.to_string())
                .collect()
        };
        assert_eq!(
            names(&object),
            ["PLC_AT_DEST_TAG"],
            "the instance's own value is saved; the blueprint's unchanged local is not"
        );
        object.set_var("PLC_DO_ONCE_A", nwscript::Variable::Int(1));
        assert_eq!(
            names(&object),
            ["PLC_AT_DEST_TAG", "PLC_DO_ONCE_A"],
            "a local a script sets is saved, even at a blueprint value's"
        );
    }

    #[test]
    fn a_placeable_has_its_blueprint_variables_and_the_instance_overrides_them() {
        // A door's destination is in its UTP VarTable (the area's instance has none): a transition
        // script that reads PLC_AT_DEST_AREA_TAG gets it from the blueprint, not "none".
        let mut utp = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"UTP "),
            u32::from_be_bytes(*b"V3.2"),
        );
        let entry = utp.top().add_list("VarTable").add_struct(0);
        entry.add_exostring("Name", "PLC_AT_DEST_AREA_TAG");
        entry.add_uint32("Type", 3);
        entry.add_exostring("Value", "bec100ar_elven_alienage");
        let blueprint =
            Gff3::parse_expecting(&utp.to_bytes(), u32::from_be_bytes(*b"UTP ")).unwrap();

        let mut git = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"GIT "),
            u32::from_be_bytes(*b"V3.2"),
        );
        let entry = git.top().add_list("VarTable").add_struct(0);
        entry.add_exostring("Name", "PLC_AT_DEST_TAG");
        entry.add_uint32("Type", 3);
        entry.add_exostring("Value", "bec100wp_from_home");
        let instance =
            Gff3::parse_expecting(&git.to_bytes(), u32::from_be_bytes(*b"GIT ")).unwrap();

        let vars = blueprint_vars(Some(&blueprint), &instance.top()).unwrap();
        assert_eq!(
            vars.get("PLC_AT_DEST_AREA_TAG"),
            Some(&nwscript::Variable::String(
                "bec100ar_elven_alienage".into()
            ))
        );
        assert_eq!(
            vars.get("PLC_AT_DEST_TAG"),
            Some(&nwscript::Variable::String("bec100wp_from_home".into()))
        );
        // Without a blueprint, the instance alone
        let alone = blueprint_vars(None, &instance.top()).unwrap();
        assert!(alone.get("PLC_AT_DEST_AREA_TAG").is_none());
    }

    #[test]
    fn a_type_4_var_table_entry_is_an_object_local_set_to_invalid() {
        // DAOrigins.exe FUN_00704240 reads VarTable type 4 (a creature blueprint's AI_THREAT_TARGET and the
        // like, which carry no Value) with FUN_00703e70: an entry of the object array holding 0xffffffff
        // (OBJECT_INVALID). It is not a void value, and type 0 has no case at all.
        let mut utc = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"UTC "),
            u32::from_be_bytes(*b"V3.2"),
        );
        let list = utc.top().add_list("VarTable");
        let entry = list.add_struct(0);
        entry.add_exostring("Name", "AI_THREAT_TARGET");
        entry.add_uint32("Type", 4);
        let entry = list.add_struct(1);
        entry.add_exostring("Name", "NOTHING");
        entry.add_uint32("Type", 0);
        let blueprint =
            Gff3::parse_expecting(&utc.to_bytes(), u32::from_be_bytes(*b"UTC ")).unwrap();
        let instance = Gff3::parse_expecting(
            &aurora::gff3::Gff3Writer::new(
                u32::from_be_bytes(*b"GIT "),
                u32::from_be_bytes(*b"V3.2"),
            )
            .to_bytes(),
            u32::from_be_bytes(*b"GIT "),
        )
        .unwrap();
        let vars = blueprint_vars(Some(&blueprint), &instance.top()).unwrap();
        assert_eq!(
            vars.get_in(slot::OBJECT, "AI_THREAT_TARGET"),
            Some(&Variable::Object(ObjectId::INVALID))
        );
        assert!(!vars.contains("NOTHING"));
    }

    #[test]
    fn arena_ids_are_never_zero_or_invalid_and_stale_ids_fail() {
        let mut arena: Arena<&str> = Arena::default();
        let a = arena.insert("a");
        assert_ne!(a.0, 0);
        assert_ne!(a, ObjectId::INVALID);
        assert_eq!(arena.get(a), Some(&"a"));

        assert_eq!(arena.remove(a), Some("a"));
        assert_eq!(arena.get(a), None);
        assert_eq!(arena.remove(a), None);

        // The slot is reused under a new generation, so the old id stays dead.
        let b = arena.insert("b");
        assert_ne!(a, b);
        assert_eq!(arena.get(a), None);
        assert_eq!(arena.get(b), Some(&"b"));
        assert_eq!(arena.ids().collect::<Vec<_>>(), vec![b]);
    }

    #[test]
    fn arena_ids_stay_clear_of_the_invalid_range() {
        let mut arena: Arena<u32> = Arena::default();
        // Churn one slot through every generation and check each id.
        for i in 0..300u32 {
            let id = arena.insert(i);
            assert!(id.0 < 0x7F00_0000, "generation overflowed into 0x7F");
            arena.remove(id);
        }
    }

    #[test]
    fn creation_order_is_kept_across_slot_reuse() {
        let mut world = test_world();
        let first = world.insert(Object::new(object_type::WAYPOINT, "one"));
        let second = world.insert(Object::new(object_type::WAYPOINT, "two"));
        world.remove(first);
        let third = world.insert(Object::new(object_type::WAYPOINT, "three"));
        assert_eq!(world.objects_in_order(), vec![second, third]);
    }

    #[test]
    fn tag_index_follows_insert_and_remove() {
        let mut world = test_world();
        let a = world.insert(Object::new(object_type::WAYPOINT, "wp"));
        let b = world.insert(Object::new(object_type::WAYPOINT, "wp"));
        assert_eq!(world.objects_with_tag("wp"), &[a, b]);
        world.remove(a);
        assert_eq!(world.objects_with_tag("wp"), &[b]);
        world.remove(b);
        assert!(world.objects_with_tag("wp").is_empty());
    }

    #[test]
    fn module_and_area_are_not_found_by_tag_or_search() {
        let mut world = test_world();
        let module = world.insert(Object::new(object_type::MODULE, "mod"));
        let area = world.insert(Object::new(object_type::AREA, "ar"));
        let wp = world.insert(Object::new(object_type::WAYPOINT, "wp"));
        assert!(world.objects_with_tag("mod").is_empty());
        assert!(world.objects_with_tag("ar").is_empty());
        assert_eq!(world.objects_in_order(), vec![wp]);
        // They are still objects: the ids resolve.
        assert!(world.contains(module) && world.contains(area));
    }

    #[test]
    fn an_object_named_only_by_reference_is_not_named_by_its_tag() {
        let mut world = test_world();
        let id = world.insert(Object::new(object_type::PLACEABLE, "urn230ip_corpse"));
        // A blueprint whose LocName is a string reference with no English text in the file: the name is
        // not the tag. The test world has no string tables, so the reference resolves to nothing.
        world.object_mut(id).unwrap().loc_name.str_ref = 230;
        assert_eq!(world.object_name_text(id), "");
        // SetName takes priority over the localized name
        world.object_mut(id).unwrap().name = "Corpse".into();
        assert_eq!(world.object_name_text(id), "Corpse");
        assert_eq!(world.object_name_text(ObjectId::INVALID), "");
    }

    #[test]
    fn fake_pc_is_named_as_the_c_engine_names_it() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let object = world.object(pc).unwrap();
        assert_eq!(object.tag, "[PC: Fakoo McFakeston]");
        assert_eq!(object.display_name(), "Fakoo McFakeston");
        assert_eq!(object.object_type, object_type::CREATURE);
        assert_eq!(world.hero(), None);
    }

    #[test]
    fn events_enabled_follow_the_c_ranges() {
        let mut object = Object::new(object_type::CREATURE, "c");
        object.enable_events(true);
        assert!(object.event_enabled(EventType::SPELL_CAST_AT));
        assert!(object.event_enabled(EventType::MODULE_START));
        assert!(object.event_enabled(EventType::TRAINING_BEGIN));
        assert!(!object.event_enabled(EventType::INVALID));
        assert!(!object.event_enabled(EventType::PARTY_PICKER_INIT));
        assert!(!object.event_enabled(EventType::TRAINING_MOVEMENT_COMMAND_ISSUED));
        // The script-defined events below the training ones (ambient continue, heartbeat).
        assert!(
            object.event_enabled(EventType(50009)),
            "a user event of the 50000 range"
        );
        assert!(object.event_enabled(EventType::AMBIENT_CONTINUE));
        assert!(object.event_enabled(EventType::HEARTBEAT));
        object.enable_events(false);
        assert!(!object.event_enabled(EventType::MODULE_START));
    }

    #[test]
    fn an_event_script_takes_its_event_and_the_object_script_is_the_fallback() {
        let mut object = Object::new(object_type::AREA, "a");
        object.script = Some("fallback".to_string());
        object.event_scripts = area_event_scripts(&crate::area::AreaScripts {
            on_enter: Some("enter".to_string()),
            on_exit: None,
            on_heartbeat: Some("beat".to_string()),
            on_user_defined: Some("user".to_string()),
        });
        assert_eq!(object.script_for(EventType::ENTER), Some("enter"));
        assert_eq!(object.script_for(EventType::HEARTBEAT2), Some("beat"));
        assert_eq!(object.script_for(EventType::EXIT), Some("fallback"));
        assert_eq!(object.script_for(EventType::MODULE_START), Some("fallback"));
        assert_eq!(area_event_scripts(&Default::default()).len(), 0);
    }

    #[test]
    fn entering_an_area_that_is_not_on_disk_fails_and_changes_nothing() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let area = Area {
            resref: "nosuch".into(),
            environment: String::new(),
            environment_id: -1,
            environment_name: String::new(),
            skydome: String::new(),
            start_point: String::new(),
            layout: String::new(),
            chunked: false,
            rooms: Vec::new(),
            minimap: None,
            tag: "t".into(),
            name: LocString::new(),
            script: None,
            event_scripts: Default::default(),
            north: 0,
            stages: Vec::new(),
            no_rest: false,
            waypoints: Vec::new(),
            placeables: Vec::new(),
            creatures: Vec::new(),
            triggers: Vec::new(),
        };
        assert!(world.enter_area(&area).is_err());
        assert_eq!(world.current_area(), None);
        assert!(world.contains(pc));
    }

    #[test]
    fn spawning_an_area_starts_no_ambient_chain_the_spawn_script_did_not_start() {
        // Pass 347: DAOrigins.exe sends AMBIENT_CONTINUE at no area load, so the port sends none. A
        // creature with bit 0 and no command waits for its own script; a creature whose SPAWN starts the
        // chain (state 7, bit 1) gets its SPAWN and no second start from the world.
        let mut world = test_world();
        let mut waiting = Object::new(object_type::CREATURE, "waiting");
        waiting.vars.set("AMBIENT_SYSTEM_STATE", Variable::Int(1));
        let waiting = world.insert(waiting);
        let mut started = Object::new(object_type::CREATURE, "started");
        started.vars.set("AMBIENT_SYSTEM_STATE", Variable::Int(7));
        let started = world.insert(started);
        world.spawn_events(&[waiting, started]);
        assert!(world.dispatched.contains(&(waiting, EventType::SPAWN)));
        assert!(world.dispatched.contains(&(started, EventType::SPAWN)));
        assert!(
            !world
                .dispatched
                .iter()
                .any(|&(_, event)| event == EventType::AMBIENT_CONTINUE),
            "no AMBIENT_CONTINUE at area load"
        );
    }

    #[test]
    fn an_ambient_creature_near_the_party_gets_1026_every_period() {
        // Pass 370, DAOrigins.exe 0x6be4b0: bit 0 of AMBIENT_SYSTEM_STATE starts a 3000 ms accumulator (strict:
        // the first frame above it sends and resets it). A creature 5 m from the party gets 1026 each period
        // (0.1 s frames: sends at 3.2, 6.3 and 9.4 s); one 200 m away gets none; bit 0x40 suppresses the send.
        let mut world = test_world();
        world.set_perception(false);
        let pc = world.create_fake_pc();
        world.set_party(vec![pc]);
        let creature = |world: &mut World, name: &str, at: [f32; 3], state: i32| {
            let mut o = Object::new(object_type::CREATURE, name);
            o.vars.set("AMBIENT_SYSTEM_STATE", Variable::Int(state));
            o.position = at;
            world.insert(o)
        };
        let near = creature(&mut world, "near", [5.0, 0.0, 0.0], 1);
        let far = creature(&mut world, "far", [200.0, 0.0, 0.0], 1);
        let suppressed = creature(&mut world, "suppressed", [5.0, 0.0, 0.0], 0x41);
        let sent = |world: &World, id: ObjectId| {
            world
                .dispatched
                .iter()
                .filter(|&&(r, e)| r == id && e == EventType::AMBIENT_CONTINUE)
                .count()
        };
        for _ in 0..100 {
            world.tick(0.1);
        }
        assert_eq!(
            sent(&world, near),
            3,
            "one 1026 per 3 s period, ten seconds"
        );
        assert_eq!(sent(&world, far), 0, "no party member within 50 m");
        assert_eq!(sent(&world, suppressed), 0, "bit 0x40 suppresses the send");
    }

    /// Real data: load the Single Player campaign, enter its entry area, and run the
    /// module and area events through the real scripts. Prints what ran and what did not.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn singleplayer_entry_events_run_the_real_scripts() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node(&campaign.entry_area)
            .expect("entry area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("entry area");

        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.enter_area(&area).expect("enter area");
        for _ in 0..100 {
            world.tick(0.1);
        }

        eprintln!(
            "module script: {:?}, area \"{}\" script: {:?}",
            campaign.entry_script, area.resref, area.script
        );
        print_coverage(&world);
    }

    /// Real data: after the entry area, enter the next 24 areas of the Single Player campaign,
    /// one world, and run their scripts. Prints the coverage over all 25 areas.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn singleplayer_24_more_areas_run_the_real_scripts() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");

        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);

        let others: Vec<_> = campaign
            .areas()
            .into_iter()
            .filter(|node| !node.area.eq_ignore_ascii_case(&campaign.entry_area))
            .take(24)
            .collect();
        for node in others {
            match load_area(&rm, &node.area, &node.environment) {
                Ok(area) => {
                    eprintln!("entering area \"{}\"", node.area);
                    world.enter_area(&area).expect("enter area");
                    for _ in 0..100 {
                        world.tick(0.1);
                    }
                }
                Err(e) => eprintln!("skipping area \"{}\": {e}", node.area),
            }
        }
        print_coverage(&world);
    }

    /// Pass 676: the area creatures whose instance sets `WeaponsDrawn` (787 of the install's 6332) stand with their
    /// weapons out: the first area of the campaign with the field set to 1 loads them drawn and kept so, the others
    /// sheathed. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn area_creatures_placed_with_weapons_drawn_stand_with_them_out() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found.campaign("Single Player").expect("single player");
        // The first area of the campaign with a creature placed drawn
        let area = campaign
            .areas()
            .into_iter()
            .filter_map(|node| load_area(&rm, &node.area, &node.environment).ok())
            .find(|area| area.creatures.iter().any(|c| c.weapons_drawn))
            .expect("an area with creatures placed drawn");
        let placed_drawn = area.creatures.iter().filter(|c| c.weapons_drawn).count();
        let mut world = World::new(rm);
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.enter_area(&area).expect("enter area");
        let kept = world
            .rules
            .creatures
            .values()
            .filter(|c| c.kept_drawn && c.weapons_drawn)
            .count();
        eprintln!("DRAWN {} has {placed_drawn} of {} area creatures placed drawn, {kept} kept drawn after the load", area.resref, area.creatures.len());
        assert_eq!(kept, placed_drawn);
    }

    /// Real data (pass 341): an area creature gets its blueprint's whole VarTable, not only the surrender locals. The
    /// genlocks of Ostagar's tower level 2 (`pre420ar_tower_level_2`) have a blueprint local that the instance lacks
    /// (`SHOUTS_DIALOG_OVERRIDE`, a resource; `AI_THREAT_TARGET`, an object). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_area_creature_has_its_blueprints_whole_vartable() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .areas()
            .into_iter()
            .find(|node| node.area.eq_ignore_ascii_case("pre420ar_tower_level_2"))
            .expect("Ostagar's tower level 2");
        let area = load_area(&rm, &node.area, &node.environment).expect("area");
        let mut world = World::new(rm);
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.enter_area(&area).expect("enter area");

        let genlock = world
            .object_with_tag_in_play("genlock_axe")
            .expect("a genlock");
        let vars = &world.object(genlock).unwrap().vars;
        assert!(
            vars.get_in(slot::RESOURCE, "SHOUTS_DIALOG_OVERRIDE")
                .is_some(),
            "the blueprint's resource local"
        );
        assert!(
            vars.get_in(slot::OBJECT, "AI_THREAT_TARGET").is_some(),
            "the blueprint's object local (a type 4 entry, an object local since pass 343)"
        );
    }

    /// Real data (pass 338): the templar dreamer of the Burning Tower arms its own surrender through its blueprint's
    /// VarTable (`SURR_SURRENDER_ENABLED` 1, `SURR_PLOT_NAME` the dream plot, `SURR_PLOT_FLAG` 3); the area's instance has
    /// only the `TS_OVERRIDE_*` locals. `Creature::load` reads the blueprint's VarTable and then the instance's, so the
    /// area's creature has the surrender locals. Before the fix the port read the instance's alone and the dreamer was
    /// never armed (the burning man was never given). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_area_creature_has_its_blueprints_surrender_locals() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .areas()
            .into_iter()
            .find(|node| {
                node.area
                    .eq_ignore_ascii_case("cir310ar_fade_burning_tower")
            })
            .expect("the Burning Tower area");
        let area = load_area(&rm, &node.area, &node.environment).expect("area");
        let mut world = World::new(rm);
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.enter_area(&area).expect("enter area");

        let dreamer = world
            .object_with_tag_in_play("cir310cr_templar_dreamer")
            .expect("the templar dreamer");
        let vars = &world.object(dreamer).unwrap().vars;
        assert_eq!(
            vars.get_in(slot::INT, "SURR_SURRENDER_ENABLED"),
            Some(&nwscript::Variable::Int(1)),
            "armed by the blueprint"
        );
        assert_eq!(
            vars.get_in(slot::STRING, "SURR_PLOT_NAME"),
            Some(&nwscript::Variable::String(
                "40A59C8D00F74655B7D5F93021E53EF6".into()
            ))
        );
        assert_eq!(
            vars.get_in(slot::INT, "SURR_PLOT_FLAG"),
            Some(&nwscript::Variable::Int(3)),
            "SURRENDERS"
        );
        // The instance's own locals are kept over the blueprint's
        assert_eq!(
            vars.get_in(slot::INT, "TS_OVERRIDE_MONEY"),
            Some(&nwscript::Variable::Int(-1))
        );
    }

    /// Print the scripts a run executed, its errors, and the unimplemented routines by call count.
    fn print_coverage(world: &World) {
        let stats = world.stats();
        eprintln!("scripts run ({}):", stats.scripts.len());
        for (name, count) in &stats.scripts {
            eprintln!("  {name} x{count}");
        }
        eprintln!("VM warnings worked around: {}", stats.warnings);
        eprintln!("VM and load errors ({}):", stats.errors.len());
        for error in &stats.errors {
            eprintln!("  {error}");
        }
        let total: u64 = stats.unimplemented.values().sum();
        let mut ranked: Vec<(&String, &u64)> = stats.unimplemented.iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        eprintln!(
            "unimplemented routines: {} names, {total} calls",
            stats.unimplemented.len()
        );
        for (name, count) in ranked.iter().take(60) {
            eprintln!("  {count:>6}  {name}");
        }
        eprintln!("script log lines: {}", world.script_log().len());
    }

    /// Seeded: a creature's conversation is the instance's DialogResRef when it sets one, else
    /// the blueprint's, and the blueprint is not read when the instance sets one.
    #[test]
    fn a_creature_talks_with_its_dialog_resref_unless_the_instance_overrides_it() {
        assert_eq!(
            creature_conversation("", || Some("bhn100cr_cook".to_string())),
            "bhn100cr_cook",
            "the blueprint's conversation"
        );
        assert_eq!(
            creature_conversation("override_talk", || panic!("the blueprint is not needed")),
            "override_talk",
            "the instance's conversation"
        );
        assert_eq!(
            creature_conversation("", || None),
            "",
            "no conversation at all"
        );
    }
}
