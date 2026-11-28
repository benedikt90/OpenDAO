//! Script events: the event value scripts see, the queue of signalled and delayed events, and
//! how an event reaches a script.
//!
//! Dispatch is ported from `src/engines/dragonage/script/container.cpp` (`runScript`) and
//! `src/engines/dragonage/script/functions_event.cpp` (`HandleEvent`). The queue is new: the
//! C++ has no SignalEvent or DelayEvent, so a queued event here is delivered by [`World::tick`].
//! SignalEvent queues the event for the target's own script, and checks that the target
//! handles the event type, as a direct event does. DelayEvent's optional fourth argument, when
//! set, names the script to run instead; that is an assumption, since the C++ leaves it unused.

use std::cell::RefCell;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::time::Duration;

use nwscript::{Engine, ObjectId, Variable, VariableContainer, Vm};

use crate::script::host::DaHost;
use crate::world::World;

/// The game-event script of the Ostagar tutorial (a `genev_` script: the engine runs it, no object names it).
const TRAINING_SCRIPT: &str = "genev_tutorial";

/// The GUI id GUI_OPENED (84) carries for the screen whose movie is `movie`. `module_core` tests ids 8, 9, 15, 16, 22,
/// 23, 32, 37 and 38 (pass 751); which id is which screen is GUESSED, by the order of the book's pages. None for a
/// screen with no tutorial id.
pub fn gui_screen_id(movie: &str) -> Option<i32> {
    Some(match movie {
        "inventory" => 8,
        "characterrecord" => 9,
        "journal" => 15,
        "map" => 16,
        "codex" => 22,
        "tactics" => 23,
        "abilities" => 32,
        "worldmap" => 37,
        "partypicker" => 38,
        _ => return None,
    })
}

/// Script event types, from `src/engines/dragonage/types.h` (`EventType`). The constants are
/// generated from that file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventType(pub i32);

impl EventType {
    pub const INVALID: EventType = EventType(0);
    pub const SPELL_CAST_AT: EventType = EventType(1);
    pub const DAMAGED: EventType = EventType(2);
    pub const SPAWN: EventType = EventType(3);
    pub const DEATH: EventType = EventType(4);
    pub const MELEE_ATTACK_START: EventType = EventType(5);
    pub const INVENTORY_ADDED: EventType = EventType(6);
    pub const INVENTORY_REMOVED: EventType = EventType(7);
    pub const ENTER: EventType = EventType(8);
    pub const EXIT: EventType = EventType(9);
    pub const BLOCKED: EventType = EventType(10);
    pub const EQUIP: EventType = EventType(11);
    pub const UNEQUIP: EventType = EventType(12);
    pub const FAIL_TO_OPEN: EventType = EventType(13);
    pub const USE: EventType = EventType(14);
    pub const CLICK: EventType = EventType(15);
    pub const TRAP_TRIGGERED: EventType = EventType(16);
    pub const TRAP_DISARMED: EventType = EventType(17);
    pub const DIALOGUE: EventType = EventType(18);
    pub const MODULE_START: EventType = EventType(19);
    pub const MODULE_LOAD: EventType = EventType(20);
    pub const LISTENER: EventType = EventType(21);
    pub const LOCKED: EventType = EventType(22);
    pub const UNLOCKED: EventType = EventType(23);
    pub const PLAYER_LEVEL_UP: EventType = EventType(24);
    pub const MODULE_GET_CHAR_STAGE: EventType = EventType(63);
    pub const PERCEPTION_APPEAR: EventType = EventType(25);
    pub const PERCEPTION_DISAPPEAR: EventType = EventType(26);
    pub const SET_PLOT: EventType = EventType(27);
    pub const GET_PLOT: EventType = EventType(28);
    pub const ATTACK_IMPACT: EventType = EventType(29);
    pub const COMBAT_INITIATED: EventType = EventType(30);
    pub const ABILITY_CAST_IMPACT: EventType = EventType(31);
    pub const ABILITY_CAST_START: EventType = EventType(32);
    pub const APPLY_EFFECT: EventType = EventType(33);
    pub const REMOVE_EFFECT: EventType = EventType(34);
    pub const COMMAND_PENDING: EventType = EventType(35);
    pub const COMMAND_COMPLETE: EventType = EventType(36);
    pub const GAME_OBJECTS_LOADED: EventType = EventType(37);
    pub const AREA_LOAD_PRE_LOAD_EXIT: EventType = EventType(38);
    pub const AREA_LOAD_POST_LOAD_EXIT: EventType = EventType(39);
    pub const AREA_LOAD_SPECIAL: EventType = EventType(40);
    pub const AREA_LOAD_SAVE_SPECIAL: EventType = EventType(41);
    pub const AREA_LOAD_SAVE_PRE_LOAD_EXIT: EventType = EventType(42);
    pub const AREA_LOAD_SAVE_POST_LOAD_EXIT: EventType = EventType(43);
    pub const CHARGEN_START: EventType = EventType(44);
    pub const CHARGEN_SCREEN_ENTERED: EventType = EventType(45);
    pub const CHARGEN_SELECT_RACE: EventType = EventType(46);
    pub const CHARGEN_SELECT_CLASS: EventType = EventType(47);
    pub const CHARGEN_SELECT_SOUNDSET: EventType = EventType(48);
    pub const CHARGEN_SELECT_NAME: EventType = EventType(49);
    pub const CHARGEN_ASSIGN_ATTRIBUTES: EventType = EventType(50);
    pub const CHARGEN_ASSIGN_ABILITIES: EventType = EventType(51);
    pub const CHARGEN_SELECT_LEVEL_UP_CLASS: EventType = EventType(52);
    pub const CHARGEN_IMPORT_HERO: EventType = EventType(53);
    pub const CHARGEN_SELECT_GENDER: EventType = EventType(54);
    pub const CHARGEN_SELECT_BACKGROUND: EventType = EventType(55);
    pub const CHARGEN_END: EventType = EventType(59);
    /// The autolevel of a companion (`sys_chargen`'s branch 56, which spends its points): see
    /// `World::autolevel_companion`.
    pub const AUTOLEVEL: EventType = EventType(56);
    pub const GAME_MODE_CHANGE: EventType = EventType(60);
    pub const DEATH_RES_PARTY: EventType = EventType(61);
    pub const MODULE_PRE_SAVE: EventType = EventType(62);
    pub const MANA_STAM_DEPLETED: EventType = EventType(64);
    pub const ITEM_ON_HIT: EventType = EventType(65);
    pub const PARTY_MEMBER_ADDED: EventType = EventType(66);
    pub const PARTY_MEMBER_DROPPED: EventType = EventType(67);
    pub const USE_PLOT_ACTION: EventType = EventType(68);
    pub const CHANTERS_DONATION: EventType = EventType(69);
    pub const ITEM_ON_TEST_USABLE: EventType = EventType(70);
    pub const PARTY_PICKER_CLOSED: EventType = EventType(71);
    pub const LEVEL_OF_THE_WEEK: EventType = EventType(72);
    pub const ABILITY_ACQUIRED: EventType = EventType(73);
    pub const AOE_HEARTBEAT: EventType = EventType(74);
    pub const WORLD_MAP_CLOSED: EventType = EventType(75);
    pub const POPUP_RESULT: EventType = EventType(76);
    pub const PLACEABLE_COLLISION: EventType = EventType(77);
    pub const PLACEABLE_ONCLICK: EventType = EventType(78);
    pub const REACHED_WAYPOINT: EventType = EventType(79);
    pub const AREA_LIST_POST_LOAD: EventType = EventType(80);
    pub const HEARTBEAT2: EventType = EventType(81);
    pub const GIFT_ITEM: EventType = EventType(82);
    pub const LOAD_TACTICS_PRESET: EventType = EventType(83);
    pub const GUI_OPENED: EventType = EventType(84);
    pub const INVENTORY_FULL: EventType = EventType(85);
    pub const CREATURE_ENTERS_DIALOGUE: EventType = EventType(86);
    pub const RUBBER_BAND: EventType = EventType(87);
    pub const GIVE_UP: EventType = EventType(88);
    pub const ON_SELECT: EventType = EventType(89);
    pub const ON_ORDER_RECEIVED: EventType = EventType(90);
    pub const BEGIN_TRAVEL: EventType = EventType(91);
    pub const WORLDMAP_PRE_TRANSITION: EventType = EventType(92);
    pub const ABILITY_PROJECTILE_LAUNCHED: EventType = EventType(93);
    pub const PLAYER_COMMAND_ADDED: EventType = EventType(94);
    pub const CHAR_RECORD_OPENED: EventType = EventType(95);
    pub const OPTIONS_CHANGED: EventType = EventType(96);
    pub const ROAM_DIST_EXCEEDED: EventType = EventType(97);
    pub const PLOT_COMPLETED: EventType = EventType(98);
    pub const PARTY_MONEY_CHANGED: EventType = EventType(99);
    pub const CODEX_CHANGED: EventType = EventType(100);
    pub const USE_ABILITY_IMMEDIATE: EventType = EventType(101);
    pub const CRAFT_ITEM: EventType = EventType(102);
    pub const WORLDMAP_POST_TRANSITION: EventType = EventType(103);
    pub const PARTY_PICKER_INIT: EventType = EventType(104);
    /// `engineevents.gda` 2000, EVENT_TYPE_DELAYED_GM_CHANGE (verified in the install's table). The scripts send it to
    /// themselves with DelayEvent (`player_core` and `creature_core` on PERCEPTION_DISAPPEAR for a follower; `module_core`
    /// on its own 2000 with the party not perceiving hostiles, 0xB26). The module's script handles it.
    pub const DELAYED_GM_CHANGE: EventType = EventType(2000);
    /// `engineevents.gda` 2001, EVENT_TYPE_AUTOPAUSE (pass 656, row 135 of the install's table). `module_core` delays it to
    /// itself by 0.5 s when a fight starts with the AutoPauseCombat option on; its handler calls `ToggleGamePause(1)`.
    pub const AUTOPAUSE: EventType = EventType(2001);
    /// `engineevents.gda` rows (verified): 1018 EVENT_TYPE_HEARTBEAT, 1025 AMBIENT_PAUSE, 1026
    /// AMBIENT_CONTINUE (the ambient library's `Ambient_DoSomething` entry in `creature_core`).
    pub const HEARTBEAT: EventType = EventType(1018);
    /// The death sequence (`creature_core` and `player_core` branch on them): DYING when health runs out,
    /// AFTER_DEATH once the death animation is over, or, for a party member, when it gets up after combat.
    pub const AFTER_DEATH: EventType = EventType(1013);
    pub const DYING: EventType = EventType(1023);
    /// EVENT_TYPE_COMBAT_END (`engineevents.gda` 1022): signalled by the scripts after they end a creature's combat
    /// (creature_core's DISAPPEAR path, 0x9AB5). Handled by `creature_core` (the surrender branch, case 0x16D8).
    pub const COMBAT_END: EventType = EventType(1022);
    pub const AMBIENT_PAUSE: EventType = EventType(1025);
    pub const AMBIENT_CONTINUE: EventType = EventType(1026);
    pub const TRAINING_BEGIN: EventType = EventType(1059);
    pub const TRAINING_FOLLOWER_SELECTED: EventType = EventType(1060);
    pub const TRAINING_GUI_TACTICS_OPENED: EventType = EventType(1061);
    pub const TRAINING_GUI_LEVLUP_OPENED: EventType = EventType(1062);
    pub const TRAINING_GUI_INVENTORY_OPENED: EventType = EventType(1063);
    pub const TRAINING_QBAR_ITEM_EQUIPPED: EventType = EventType(1064);
    pub const TRAINING_MAXIMUM_ZOOM_IN: EventType = EventType(1065);
    pub const TRAINING_WEAPON_EQUIPPED: EventType = EventType(1067);
    pub const TRAINING_DELAYED_NOACTION: EventType = EventType(1068);
    pub const TRAINING_UNPAUSE: EventType = EventType(1069);
    pub const TRAINING_ITEM_UNEQUIPPED: EventType = EventType(1070);
    pub const TRAINING_ITEM_EQUIPPED: EventType = EventType(1071);
    pub const TRAINING_TACTIC_PRESET_SELECTED: EventType = EventType(1072);
    pub const TRAINING_MOVEMENT_COMMAND_ISSUED: EventType = EventType(1073);
}

/// The reroute depth limit of HandleEvent: "The maximum level of event rerouteing is 8", as the
/// C++ TODO quotes from the Dragon Age wiki. The C++ does not enforce it.
pub const MAX_REROUTE_DEPTH: u32 = 8;

/// Most dispatches nested in one another (an event dispatched by the engine while a script of another event runs), a guard
/// of the port: each starts its own reroute level, so this is what ends a loop of scripts that keep raising events.
const MAX_DISPATCH_DEPTH: u32 = 8;

/// Most scripts running inside one another, a guard of the port: a SET_PLOT handler that sets its own flag with notify
/// (`den200pt_thief_pick3`, flag 6 set to 0 while its creature stands outside the trigger) runs itself again at once
/// (`0x75f7e0` calls `0x75bea0` with no recursion test), and nothing else ends the loop; the port stops it with a VM
/// error instead of overflowing the native stack. The cap is a guess above what the reroute and dispatch limits (8 each) allow.
const MAX_SCRIPT_DEPTH: usize = 64;

/// Most events one tick dispatches, so a script that keeps signalling itself cannot hang the game.
const MAX_EVENTS_PER_TICK: usize = 100_000;

/// A scripting event, as scripts see it through an engine value.
#[derive(Clone, Debug)]
pub struct Event {
    pub event_type: EventType,
    /// The object that caused the event. It is the script's triggerer.
    pub creator: ObjectId,
    /// The caller the save names for a queued event (16633). It is the creator for an event the port makes; a loaded
    /// event keeps the save's (a zone's pulse is called by the object it hits, not by the zone that made it).
    pub caller: ObjectId,
    /// The object the event is for. It is the script's OBJECT_SELF.
    pub target: ObjectId,
    /// The object SignalEvent aimed the event at, when that is not the event's own target. The engine keeps the two
    /// apart: the event's target field (event+0x28, what GetEventTarget reads) is set by whoever makes the event,
    /// and SignalEvent only queues the event for another object without changing it (handler 0x657e40). A
    /// PLACEABLE_ONCLICK event has the placeable as its target and goes to the creature that clicked.
    /// OBJECT_INVALID means the event goes to its target.
    pub receiver: ObjectId,
    /// True when the object parameter list is known, including a list restored from a save. The events this port fires itself have no object list
    /// in the engine's layout that is decoded, so GetEventObject stands in for it with the creator and the target
    /// (see `funcs_misc::get_event_object`); a script's own events have an empty list until SetEventObject.
    pub(crate) object_array_known: bool,
    /// Event class (16635). SignalEvent and DelayEvent both use 10 for a script event.
    pub(crate) queue_class: u32,
    /// Native parameter quaternions have no NWScript variable type.
    pub orientations: Vec<[f32; 4]>,
    /// The event's own variables.
    pub variables: VariableContainer,
}

impl Event {
    pub fn new(event_type: EventType, creator: ObjectId, target: ObjectId) -> Event {
        Event {
            event_type,
            creator,
            caller: creator,
            target,
            receiver: ObjectId::INVALID,
            object_array_known: false,
            queue_class: 10,
            orientations: Vec::new(),
            variables: VariableContainer::default(),
        }
    }

    /// The object the event is delivered to, and whose script runs for it: the receiver SignalEvent chose, else the
    /// event's target.
    pub fn recipient(&self) -> ObjectId {
        if self.receiver == ObjectId::INVALID {
            self.target
        } else {
            self.receiver
        }
    }

    /// The same event, delivered to `receiver` while its target stays what it is.
    pub fn delivered_to(mut self, receiver: ObjectId) -> Event {
        self.receiver = receiver;
        self
    }

    /// Put `object` in the event's object list at `index` (what GetEventObject reads).
    pub fn set_object(&mut self, index: i32, object: ObjectId) {
        self.variables
            .set(format!("event:o:{index}"), Variable::Object(object));
    }

    /// Put `value` in the event's integer list at `index` (what GetEventInteger reads).
    pub fn set_int(&mut self, index: i32, value: i32) {
        self.variables
            .set(format!("event:i:{index}"), Variable::Int(value));
    }

    /// Put `value` in the event's float list at `index` (what GetEventFloat reads).
    pub fn set_float(&mut self, index: i32, value: f32) {
        self.variables
            .set(format!("event:f:{index}"), Variable::Float(value));
    }

    /// Put a point in the event's location list at `index` (what GetEventLocation reads).
    pub fn set_location(&mut self, index: i32, point: [f32; 3]) {
        self.variables
            .set(format!("location:{index}"), Variable::Vector(point));
    }

    /// The event a script gets when it passes none (`Event invalidEvent` in C++).
    pub fn invalid() -> Event {
        Event::new(EventType::INVALID, ObjectId::INVALID, ObjectId::INVALID)
    }

    /// The event as a script engine value. Copies of the value share the event, as C++ passes
    /// the event by pointer, so SetEventType on one copy shows through the others.
    pub fn into_value(self) -> Engine {
        Engine::new(RefCell::new(self))
    }
}

/// The event held by a script value, if the value is an event.
pub fn event_cell(value: &Variable) -> Option<&RefCell<Event>> {
    match value {
        Variable::EngineType(Some(engine)) => engine.downcast_ref::<RefCell<Event>>(),
        _ => None,
    }
}

/// Game time. [`World::tick`] advances it, and delayed events are due against it.
#[derive(Debug, Default, Clone, Copy)]
pub struct GameClock {
    now: Duration,
}

impl GameClock {
    pub(crate) fn from_seconds(seconds: i64) -> Self {
        Self {
            now: Duration::from_secs(seconds.max(0) as u64),
        }
    }

    pub fn now(&self) -> Duration {
        self.now
    }

    pub fn advance(&mut self, dt: f32) {
        self.now = self.now.saturating_add(seconds_to_duration(dt));
    }
}

/// Seconds as a duration. Negative and NaN values count as zero, and values too large to
/// represent saturate.
/// Debugging: `DAO_NCS_SCRIPT=<script>` with `DAO_NCS_PC=<lo>-<hi>` (hex byte offsets) prints every instruction of that
/// script in the range, with the top stack slots (see `nwscript::Vm::set_pc_trace`).
fn ncs_pc_trace(name: &str) -> Option<(usize, usize)> {
    let script = std::env::var("DAO_NCS_SCRIPT").ok()?;
    if !name
        .trim_end_matches(".ncs")
        .eq_ignore_ascii_case(script.trim_end_matches(".ncs"))
    {
        return None;
    }
    let range = std::env::var("DAO_NCS_PC").ok()?;
    let (lo, hi) = range.split_once('-')?;
    Some((
        usize::from_str_radix(lo.trim_start_matches("0x"), 16).ok()?,
        usize::from_str_radix(hi.trim_start_matches("0x"), 16).ok()?,
    ))
}

/// `DAO_EVENT_LOG`: one line per script run for an event, `[handler] <script> event <type>` (what
/// `scripts/handler_table.py --ran` reads).
fn log_handler(script: &str, event_type: EventType) {
    static LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *LOG.get_or_init(|| std::env::var_os("DAO_EVENT_LOG").is_some()) {
        eprintln!("[handler] {script} event {}", event_type.0);
    }
}

fn seconds_to_duration(seconds: f32) -> Duration {
    if seconds.is_nan() || seconds <= 0.0 {
        return Duration::ZERO;
    }
    Duration::try_from_secs_f32(seconds).unwrap_or(Duration::MAX)
}

/// An event waiting in the queue, and the script to run it in. None means the target's own
/// script, checked against the events the target handles.
#[derive(Clone, Debug)]
pub struct PendingEvent {
    pub event: Event,
    pub script: Option<String>,
}

/// Signalled events, in the order they were signalled, and delayed events in due order.
#[derive(Debug, Default)]
pub struct EventQueue {
    ready_through: Duration,
    entries: BinaryHeap<Reverse<Delayed>>,
    next_seq: u64,
}

/// A delayed event. Ties in due time keep the order they were delayed in.
#[derive(Debug)]
struct Delayed {
    due: Duration,
    seq: u64,
    event: PendingEvent,
}

impl PartialEq for Delayed {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Delayed {}

impl PartialOrd for Delayed {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Delayed {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.due, self.seq).cmp(&(other.due, other.seq))
    }
}

impl EventQueue {
    /// A deferred signal and DelayEvent(0) share the native time-ordered queue.
    pub fn signal(&mut self, event: PendingEvent) {
        self.push_delayed(self.ready_through, event);
    }

    pub fn delay(&mut self, now: Duration, seconds: f32, event: PendingEvent) {
        self.push_delayed(now.saturating_add(seconds_to_duration(seconds)), event);
    }

    /// Advance the dispatch boundary without removing anything that a save must retain.
    pub fn release_due(&mut self, now: Duration) {
        self.ready_through = now;
    }

    pub fn pop_signal(&mut self) -> Option<PendingEvent> {
        if self.entries.peek()?.0.due > self.ready_through {
            return None;
        }
        self.entries.pop().map(|Reverse(entry)| entry.event)
    }

    /// Pending entries in delivery order, including signals whose handlers have not run yet.
    pub fn delayed_entries(&self) -> Vec<(Duration, &PendingEvent)> {
        let mut entries: Vec<_> = self.entries.iter().map(|Reverse(entry)| entry).collect();
        entries.sort();
        entries
            .into_iter()
            .map(|entry| (entry.due, &entry.event))
            .collect()
    }

    /// Queue a delayed event due at `due` on the game clock (a loaded save's event, re-queued).
    pub fn push_delayed(&mut self, due: Duration, event: PendingEvent) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries.push(Reverse(Delayed { due, seq, event }));
    }

    /// Signalled and delayed events together.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.ready_through = Duration::ZERO;
    }

    pub(crate) fn forget_receiver(&mut self, receiver: ObjectId) {
        self.entries
            .retain(|Reverse(delayed)| delayed.event.event.recipient() != receiver);
    }
}

impl World {
    /// `ScriptContainer::runScript(EventType, owner, triggerer)`: fire `event_type` at `target`,
    /// with `creator` as the triggerer. Returns false if the script failed or returned zero.
    pub fn fire(&mut self, target: ObjectId, event_type: EventType, creator: ObjectId) -> bool {
        self.dispatch(Event::new(event_type, creator, target))
    }

    /// The Ostagar tutorial (pass 749). `genev_tutorial` is a game-event script: each case of its switch reads the step
    /// from `GetEventInteger(0)` and the event from `GetEventType()`, starts the step with `BeginTrainingStep(step,
    /// awaited event, 0)` on TRAINING_BEGIN (1059) and moves on (`SetTrainingMode(step + 1)`) when the awaited event
    /// arrives. So the engine side is: `SetTrainingMode(n)` sends TRAINING_BEGIN with `n`, and the awaited event of
    /// `BeginTrainingStep` runs the script again with the step. GUESSED from that script's shape (`ncs-dis
    /// genev_tutorial`); the exe's sender was not traced, and no script read names the first `SetTrainingMode(1)`.
    pub fn begin_training(&mut self, step: i32) {
        let hero = self.hero().unwrap_or(ObjectId::INVALID);
        let mut event = Event::new(EventType::TRAINING_BEGIN, hero, hero);
        event.set_int(0, step);
        self.signal_event(event, Some(TRAINING_SCRIPT.to_string()));
    }

    /// The tutorial hint for the condition that is currently waiting for player input.
    pub fn training_step(&self) -> Option<i32> {
        self.script.state.training_wait.map(|(step, _)| step)
    }

    /// A tutorial event happened (a screen opened, an item equipped, a move ordered ...): when `BeginTrainingStep`
    /// waits for it, `genev_tutorial` hears it with the step. Other events are ignored, as the original's wait is.
    pub fn training_event(&mut self, event_type: EventType) {
        let Some((step, awaited)) = self.script.state.training_wait else {
            return;
        };
        if awaited != event_type.0 {
            return;
        }
        self.script.state.training_wait = None;
        let hero = self.hero().unwrap_or(ObjectId::INVALID);
        let mut event = Event::new(event_type, hero, hero);
        event.set_int(0, step);
        self.signal_event(event, Some(TRAINING_SCRIPT.to_string()));
    }

    /// The module hears a GUI event (pass 751): the creator is the hero, `int0` the event's integer 0 when it has one.
    /// `module_core` handles 84, 85, 95 and 96. Nothing is sent without a module.
    fn module_gui_event(&mut self, event_type: EventType, int0: Option<i32>) {
        let Some(module) = self.module() else {
            return;
        };
        let hero = self.hero().unwrap_or(ObjectId::INVALID);
        let mut event = Event::new(event_type, hero, module);
        if let Some(value) = int0 {
            event.set_int(0, value);
        }
        self.dispatch(event);
    }

    /// A screen opened: GUI_OPENED (84) to the module, the screen's id as integer 0. `module_core` (case 84, 0x1C63)
    /// compares the id with 8, 9, 15, 16, 22, 23, 32, 37 and 38 and calls the plot routine at 0x3062 with a GUID, the
    /// tutorial popup of that screen's first opening. Pass 751. GUESSED: which id is which screen ([`gui_screen_id`]); the
    /// exe's sender (0x60b00a) was not traced.
    pub fn gui_opened(&mut self, screen_id: i32) {
        self.module_gui_event(EventType::GUI_OPENED, Some(screen_id));
    }

    /// A pickup did not fit the backpack: INVENTORY_FULL (85) to the module (`module_core` case 85 calls the plot routine
    /// of the GUID "E56FB507..." — the tutorial popup). Pass 751, GUESSED sender (the exe's is 0x631059, behind a flag
    /// test not traced).
    pub fn inventory_full(&mut self) {
        self.module_gui_event(EventType::INVENTORY_FULL, None);
    }

    /// The character record opened: CHAR_RECORD_OPENED (95) to the module. `module_core` (case 95, 0x5D5) shows popup 255
    /// when event object 0 is valid; the port sends none, so the handler does nothing (the exe's sender, 0x60f06b, and
    /// its object were not traced). Pass 751, GUESSED.
    pub fn char_record_opened(&mut self) {
        self.module_gui_event(EventType::CHAR_RECORD_OPENED, None);
    }

    /// The options screen closed: OPTIONS_CHANGED (96) to the module. `module_core`'s case is empty (0x3FD jumps to the
    /// exit), so it changes nothing. Pass 751, GUESSED sender (the exe's is 0x5e6be6).
    pub fn options_changed(&mut self) {
        self.module_gui_event(EventType::OPTIONS_CHANGED, None);
    }

    /// `ScriptContainer::runScript(Event&)`: run the target's script for the event, if the
    /// target handles that event type. Returns true when nothing needs to run, so a missing
    /// script is not a failure.
    pub fn dispatch(&mut self, event: Event) -> bool {
        #[cfg(test)]
        self.dispatched.push((event.recipient(), event.event_type));
        if crate::profile::names_enabled() {
            crate::profile::count_named(&format!("event type {}", event.event_type.0), 1);
        }
        self.notify_listeners(&event);
        let script = match self.object(event.recipient()) {
            Some(object) if object.event_enabled(event.event_type) => {
                object.script_for(event.event_type).map(str::to_string)
            }
            _ => return true,
        };
        match script {
            Some(script) => {
                let value = event.into_value();
                self.as_fresh_event(|world| world.run_script(&script, &value))
            }
            None => true,
        }
    }

    /// Run `f` as the handling of a new event: the reroute level is the event's own ("the maximum level of event rerouteing
    /// is 8"), so an event the engine dispatches while a script runs (an APPLY_EFFECT from `Engine_ApplyEffectOnObject`
    /// inside `talent_modal`, whose chain `ds_attacker` > `army_ds` > `creature_core` > `rules_core` > `ability_core` is
    /// already 4 deep) starts at level 0 and the outer event's level comes back after. Before, the level ran on across
    /// the dispatch and the army fight's effect events hit the limit (`cli000cr_army_ds.ncs: reroute depth limit of 8
    /// reached`). Unverified in the exe (HandleEvent's counter was not read); the nesting of dispatches is capped here
    /// instead so a script loop still ends ([`MAX_DISPATCH_DEPTH`]).
    pub(crate) fn as_fresh_event(&mut self, f: impl FnOnce(&mut World) -> bool) -> bool {
        if self.dispatch_depth >= MAX_DISPATCH_DEPTH {
            self.note_error(format!(
                "event dispatch nested {MAX_DISPATCH_DEPTH} deep ({})",
                self.script_stack.join(" > ")
            ));
            return false;
        }
        let outer = std::mem::replace(&mut self.reroute_depth, 0);
        self.dispatch_depth += 1;
        let result = f(self);
        self.dispatch_depth -= 1;
        self.reroute_depth = outer;
        result
    }

    /// `ScriptContainer::runScript(script, Event&)`. The script runs with the event's target as
    /// OBJECT_SELF and its creator as the triggerer, and sees the event as `Event`. Returns false
    /// on a load or VM error, or when the script returns zero.
    pub fn run_script(&mut self, name: &str, event: &Engine) -> bool {
        let owner = event
            .downcast_ref::<RefCell<Event>>()
            .map_or(ObjectId::INVALID, |cell| cell.borrow().recipient());
        self.run_script_on(name, event, owner)
    }

    fn run_script_on(&mut self, name: &str, event: &Engine, owner: ObjectId) -> bool {
        if name.is_empty() {
            return true;
        }
        let triggerer = event
            .downcast_ref::<RefCell<Event>>()
            .map_or(ObjectId::INVALID, |cell| cell.borrow().creator);

        // A `.nsc` is a client script. The server has no bytecode for it, so reaching one runs
        // nothing and is not an error. The event does nothing, as if the script returned zero.
        if name.to_ascii_lowercase().ends_with(".nsc") {
            return false;
        }
        // Every run goes through here: an object's own script, and the core script it calls with HandleEvent.
        if let Some(cell) = event.downcast_ref::<RefCell<Event>>() {
            log_handler(name, cell.borrow().event_type);
        }

        if self.script_stack.len() >= MAX_SCRIPT_DEPTH {
            self.note_error(format!(
                "{name}: scripts nested {MAX_SCRIPT_DEPTH} deep ({})",
                self.script_stack[self.script_stack.len() - 4..].join(" > ")
            ));
            return false;
        }
        let script = match self.load_script(name) {
            Ok(script) => script,
            Err(message) => {
                self.note_error(format!("{name}: {message}"));
                return false;
            }
        };

        // Each run has its own environment, as a fresh NCSFile does in C++.
        self.script_stack.push(name.to_string());
        if crate::script::host::trace_enabled() {
            let kind = event
                .downcast_ref::<RefCell<Event>>()
                .map(|cell| cell.borrow().event_type.0);
            eprintln!("RUN {name} event {kind:?} owner {owner:?}");
        }
        crate::profile::count("script runs", 1);
        if std::env::var_os("DAO_PLOT_LOG").is_some() && !name.starts_with("gen00") {
            let kind = event
                .downcast_ref::<RefCell<Event>>()
                .map(|cell| cell.borrow().event_type.0);
            eprintln!("[script] RUN {name} event {kind:?} owner {owner:?}");
        }
        let profiling_on = crate::profile::names_enabled();
        if profiling_on {
            crate::profile::count_named(&format!("script {name}"), 1);
        }
        let result = {
            let limit = self.instruction_limit;
            let host_started = std::time::Instant::now();
            let host = DaHost::for_variant(self.variant, self);
            crate::profile::add("script host build", host_started.elapsed());
            let mut vm = Vm::new(host);
            vm.set_instruction_limit(limit);
            vm.set_pc_trace(ncs_pc_trace(name));
            vm.environment_mut()
                .set("Event", Variable::EngineType(Some(event.clone())));
            crate::profile::time("script vm run (incl. nested)", || {
                vm.run(&script, owner, triggerer)
            })
        };
        self.script_stack.pop();

        match result {
            Ok(value) => {
                self.note_run(name);
                match value {
                    Variable::Int(v) => v != 0,
                    Variable::Float(v) => v != 0.0,
                    _ => true,
                }
            }
            Err(err) => {
                self.note_error(format!("{name}: {err}"));
                false
            }
        }
    }

    /// HandleEvent: run `script` with `event`, where a null event becomes the invalid event.
    /// Reroutes can nest up to [`MAX_REROUTE_DEPTH`] deep. A reroute past that is dropped
    /// and recorded as an error.
    pub fn reroute(&mut self, event: Option<Engine>, script: &str) -> bool {
        let owner = event
            .as_ref()
            .and_then(|e| e.downcast_ref::<RefCell<Event>>())
            .map_or(ObjectId::INVALID, |cell| cell.borrow().recipient());
        self.reroute_on(event, script, owner)
    }

    /// HandleEvent dispatches through the current script owner's component (0x6587bb)
    /// even when the supplied event has a different target or no target at all.
    pub(crate) fn reroute_on(
        &mut self,
        event: Option<Engine>,
        script: &str,
        owner: ObjectId,
    ) -> bool {
        if script.is_empty() {
            return true;
        }
        let event = event.unwrap_or_else(|| Event::invalid().into_value());
        if self.reroute_depth >= MAX_REROUTE_DEPTH {
            self.note_error(format!(
                "{script}: reroute depth limit of {MAX_REROUTE_DEPTH} reached ({})",
                self.script_stack.join(" > ")
            ));
            return false;
        }
        self.reroute_depth += 1;
        let result = self.run_script_on(script, &event, owner);
        self.reroute_depth -= 1;
        result
    }

    /// SignalEvent: queue `event` for the next tick. The caller sets the event's target.
    pub fn signal_event(&mut self, event: Event, script: Option<String>) {
        if std::env::var_os("DAO_PLOT_LOG").is_some() {
            eprintln!(
                "[event] SignalEvent {:?} creator {:?} target {:?}",
                event.event_type, event.creator, event.target
            );
        }
        self.note_placeable_signal(&event);
        self.queue.release_due(self.clock.now());
        self.queue.signal(PendingEvent { event, script });
    }

    pub(crate) fn note_placeable_signal(&mut self, event: &Event) {
        if matches!(event.event_type, EventType::DAMAGED | EventType::DEATH)
            && self
                .object(event.recipient())
                .is_some_and(|o| o.object_type & crate::world::object_type::PLACEABLE != 0)
        {
            crate::script::funcs_query::note_placeable_blow(
                self,
                event.recipient(),
                event.creator,
                event.event_type == EventType::DEATH,
            );
        }
    }

    /// DelayEvent: queue `event` for `seconds` of game time from now.
    pub fn delay_event(&mut self, seconds: f32, event: Event, script: Option<String>) {
        if std::env::var_os("DAO_PLOT_LOG").is_some() {
            eprintln!(
                "[event] DelayEvent {:?} in {seconds}s target {:?}",
                event.event_type, event.target
            );
        }
        let now = self.clock.now();
        self.queue
            .delay(now, seconds, PendingEvent { event, script });
    }

    /// Advance game time by `dt` seconds, then dispatch what is due: delayed events whose time
    /// has come, followed by the signalled queue in order. Events signalled while dispatching
    /// are dispatched in the same tick. Returns how many were dispatched.
    pub fn tick(&mut self, dt: f32) -> usize {
        self.resume_area_list();
        self.advance_play_time(dt);
        self.tick_simulation(dt)
    }

    /// Step the simulation when the player frame has already advanced the independent play clock.
    pub fn tick_simulation(&mut self, dt: f32) -> usize {
        crate::profile::count("world ticks", 1);
        self.clock.advance(dt);
        self.tick_plot_actions(dt);
        crate::profile::time("tick rules", || self.tick_rules(dt));
        crate::profile::time("tick death", || self.tick_death(dt));
        crate::profile::time("tick regeneration", || self.tick_regeneration(dt));
        self.tick_game_mode();
        crate::profile::time("tick actions", || self.tick_actions(dt));
        crate::profile::time("tick spawn", || self.tick_spawn());
        // A cutscene suspends the AI (perception, following, roaming): its participants stand as the cutscene plays them.
        if self.game.cutscene.is_none() {
            crate::profile::time("tick ai", || self.tick_ai());
        }
        // The creature update's ambient tick is not under the cutscene gate (DAOrigins.exe 0x6be4b0 has no such test).
        let now = self.clock.now();
        crate::profile::time("tick ambient", || self.tick_ambient(now));
        crate::profile::time("tick idle", || self.tick_idle(now));
        crate::profile::time("tick triggers", || self.tick_triggers());
        crate::profile::time("tick traps", || self.tick_traps());
        self.settle_camp_companions();
        self.tick_placeable_collisions();
        crate::profile::time("tick aoes", || self.tick_aoes());
        self.tick_projectiles(dt);
        // `rules_core` ends the creature's sustained abilities that need the pool (their upkeep effects, 1016).
        for id in std::mem::take(&mut self.rules.depleted) {
            self.fire(id, EventType::MANA_STAM_DEPLETED, id);
        }
        self.queue.release_due(now);
        let dispatched = self.dispatch_signalled();
        self.visit_controlled_map_position();
        dispatched
    }

    /// Deliver queued script notifications without advancing the simulation.
    pub(crate) fn dispatch_signalled(&mut self) -> usize {
        let mut dispatched = 0;
        let dispatch_started = std::time::Instant::now();
        let profiling = crate::profile::enabled();
        while dispatched < MAX_EVENTS_PER_TICK {
            let Some(pending) = self.queue.pop_signal() else {
                break;
            };
            match pending.script {
                Some(script) => {
                    crate::profile::count("events dispatched (script)", 1);
                    self.run_script(&script, &pending.event.into_value());
                }
                None => {
                    crate::profile::count("events dispatched (native)", 1);
                    self.dispatch(pending.event);
                }
            }
            dispatched += 1;
        }
        if dispatched == MAX_EVENTS_PER_TICK && !self.queue.is_empty() {
            self.note_error(format!(
                "tick dispatched {MAX_EVENTS_PER_TICK} events; the rest wait for the next tick"
            ));
        }
        if profiling {
            crate::profile::add("dispatch queue", dispatch_started.elapsed());
        }
        dispatched
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pass 749: `SetTrainingMode(n)` starts step n of the tutorial, and the event `BeginTrainingStep` waits for runs
    /// `genev_tutorial` again with that step; any other event is ignored, and a wait answers once.
    #[test]
    fn the_tutorial_waits_for_the_event_a_training_step_names() {
        use crate::script::host::testing::invoke;
        use crate::script::host::DaHost;
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetTrainingMode", vec![Variable::Int(3)]);
        }
        let begin = world.queue.pop_signal().expect("TRAINING_BEGIN is sent");
        assert_eq!(begin.event.event_type, EventType::TRAINING_BEGIN);
        assert_eq!(begin.script.as_deref(), Some("genev_tutorial"));
        assert_eq!(
            begin
                .event
                .variables
                .get("event:i:0")
                .and_then(|v| v.as_int().ok()),
            Some(3)
        );
        world.script.state.training_wait = Some((3, EventType::TRAINING_GUI_TACTICS_OPENED.0));
        world.training_event(EventType::TRAINING_GUI_INVENTORY_OPENED);
        assert!(
            world.queue.pop_signal().is_none(),
            "another event is ignored"
        );
        world.training_event(EventType::TRAINING_GUI_TACTICS_OPENED);
        let next = world.queue.pop_signal().expect("the awaited event is sent");
        assert_eq!(
            next.event.event_type,
            EventType::TRAINING_GUI_TACTICS_OPENED
        );
        world.training_event(EventType::TRAINING_GUI_TACTICS_OPENED);
        assert!(world.queue.pop_signal().is_none(), "the wait answered once");
    }

    /// Pass 751: the screens' events reach the module, GUI_OPENED with the screen's id as integer 0.
    #[test]
    fn the_modules_gui_events_are_sent_to_the_module() {
        let mut world = crate::world::test_world();
        world.gui_opened(8);
        assert!(world.dispatched.is_empty(), "no module, no event");
        let module = world.ensure_module();
        world.gui_opened(gui_screen_id("inventory").unwrap());
        world.char_record_opened();
        world.options_changed();
        world.inventory_full();
        assert_eq!(
            world.dispatched,
            [
                (module, EventType::GUI_OPENED),
                (module, EventType::CHAR_RECORD_OPENED),
                (module, EventType::OPTIONS_CHANGED),
                (module, EventType::INVENTORY_FULL),
            ]
        );
        assert_eq!(gui_screen_id("inventory"), Some(8));
        assert_eq!(gui_screen_id("navbar"), None);
    }

    /// Ids that the shipped scripts compare `GetEventType()` against, with the name the script
    /// itself uses in its debug strings (`tools ncs-dis`; see NOTES.md, "Event type ids").
    #[test]
    fn event_ids_match_the_shipped_scripts() {
        for (ty, id) in [
            (EventType::DAMAGED, 2),
            (EventType::SPAWN, 3),
            (EventType::DEATH, 4),
            (EventType::ENTER, 8),
            (EventType::EXIT, 9),
            (EventType::USE, 14),
            (EventType::MODULE_START, 19),
            (EventType::MODULE_LOAD, 20),
            (EventType::PERCEPTION_DISAPPEAR, 26),
            (EventType::ABILITY_CAST_IMPACT, 31),
            (EventType::APPLY_EFFECT, 33),
            (EventType::COMMAND_PENDING, 35),
            (EventType::AREA_LOAD_POST_LOAD_EXIT, 39),
            (EventType::CHARGEN_START, 44),
            (EventType::MODULE_PRE_SAVE, 62),
            (EventType::PARTY_MEMBER_ADDED, 66),
            (EventType::PARTY_MEMBER_DROPPED, 67),
            (EventType::USE_PLOT_ACTION, 68),
            (EventType::PARTY_PICKER_CLOSED, 71),
            (EventType::WORLD_MAP_CLOSED, 75),
            (EventType::CREATURE_ENTERS_DIALOGUE, 86),
            (EventType::BEGIN_TRAVEL, 91),
            (EventType::WORLDMAP_PRE_TRANSITION, 92),
            (EventType::WORLDMAP_POST_TRANSITION, 103),
        ] {
            assert_eq!(ty.0, id);
        }
    }

    fn pending(tag: i32) -> PendingEvent {
        PendingEvent {
            event: Event::new(EventType(tag), ObjectId::INVALID, ObjectId::INVALID),
            script: None,
        }
    }

    fn tag_of(p: &PendingEvent) -> i32 {
        p.event.event_type.0
    }

    #[test]
    fn signalled_events_dispatch_in_order() {
        let mut queue = EventQueue::default();
        queue.signal(pending(1));
        queue.signal(pending(2));
        queue.signal(pending(3));
        let order: Vec<i32> = std::iter::from_fn(|| queue.pop_signal())
            .map(|p| tag_of(&p))
            .collect();
        assert_eq!(order, vec![1, 2, 3]);
        assert!(queue.is_empty());
    }

    #[test]
    fn delayed_events_come_due_in_time_order_then_insertion_order() {
        let mut queue = EventQueue::default();
        let t0 = Duration::ZERO;
        queue.delay(t0, 3.0, pending(30));
        queue.delay(t0, 1.0, pending(10));
        queue.delay(t0, 1.0, pending(11));
        queue.delay(t0, 2.0, pending(20));
        assert_eq!(queue.len(), 4);

        queue.release_due(Duration::from_secs_f32(0.5));
        assert!(queue.pop_signal().is_none());

        queue.release_due(Duration::from_secs_f32(2.0));
        let first_batch: Vec<i32> = std::iter::from_fn(|| queue.pop_signal())
            .map(|p| tag_of(&p))
            .collect();
        assert_eq!(first_batch, vec![10, 11, 20]);

        queue.release_due(Duration::from_secs_f32(3.0));
        assert_eq!(queue.pop_signal().map(|p| tag_of(&p)), Some(30));
    }

    #[test]
    fn a_delay_of_zero_is_due_at_once_and_negative_delays_are_zero() {
        let mut queue = EventQueue::default();
        queue.delay(Duration::from_secs(5), 0.0, pending(1));
        queue.delay(Duration::from_secs(5), -4.0, pending(2));
        queue.delay(Duration::from_secs(5), f32::NAN, pending(3));
        queue.release_due(Duration::from_secs(5));
        let order: Vec<i32> = std::iter::from_fn(|| queue.pop_signal())
            .map(|p| tag_of(&p))
            .collect();
        assert_eq!(order, vec![1, 2, 3]);
    }

    #[test]
    fn clock_only_moves_forward() {
        let mut clock = GameClock::default();
        clock.advance(0.25);
        clock.advance(-10.0);
        clock.advance(0.25);
        assert_eq!(clock.now(), Duration::from_millis(500));
    }

    #[test]
    fn tick_dispatches_only_what_is_due() {
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        world.delay_event(
            2.0,
            Event::new(EventType::DAMAGED, ObjectId::INVALID, target),
            None,
        );
        world.signal_event(
            Event::new(EventType::SPAWN, ObjectId::INVALID, target),
            None,
        );

        assert_eq!(world.tick(1.0), 1, "the signal goes out, the delay waits");
        assert_eq!(world.pending_events(), 1);
        assert_eq!(world.tick(0.5), 0);
        assert_eq!(world.tick(0.5), 1, "the delay is due at two seconds");
        assert_eq!(world.pending_events(), 0);
        assert_eq!(world.now(), Duration::from_secs(2));
    }

    #[test]
    fn tick_drains_every_signalled_event() {
        // Events with no script dispatch to nothing, so this checks only the count and that
        // the queue is empty afterwards.
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        for _ in 0..3 {
            world.signal_event(
                Event::new(EventType::HEARTBEAT2, ObjectId::INVALID, target),
                None,
            );
        }
        assert_eq!(world.tick(0.0), 3);
        assert_eq!(world.pending_events(), 0);
    }

    #[test]
    fn reroute_stops_at_the_depth_limit_without_running_the_script() {
        let mut world = crate::world::test_world();
        world.reroute_depth = MAX_REROUTE_DEPTH;
        let ran_before = world.stats().scripts.len();
        assert!(!world.reroute(None, "nosuchscript"));
        let errors = &world.stats().errors;
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("depth limit"), "{errors:?}");
        assert_eq!(world.stats().scripts.len(), ran_before);
        assert_eq!(world.reroute_depth, MAX_REROUTE_DEPTH);
    }

    #[test]
    fn a_dispatched_event_starts_its_own_reroute_level() {
        let mut world = crate::world::test_world();
        world.reroute_depth = MAX_REROUTE_DEPTH;
        let ran = world.as_fresh_event(|w| {
            assert_eq!(w.reroute_depth, 0);
            // below the limit again: the reroute is tried (and fails to load), not refused for its depth
            assert!(!w.reroute(None, "nosuchscript"));
            true
        });
        assert!(ran);
        assert_eq!(
            world.reroute_depth, MAX_REROUTE_DEPTH,
            "the outer level is restored"
        );
        assert!(!world
            .stats()
            .errors
            .iter()
            .any(|e| e.contains("depth limit")));
    }

    #[test]
    fn scripts_nested_too_deep_are_refused() {
        let mut world = crate::world::test_world();
        world.script_stack = vec!["outer".to_string(); MAX_SCRIPT_DEPTH];
        assert!(!world.run_script("nosuchscript", &Event::invalid().into_value()));
        let errors = &world.stats().errors;
        assert!(errors[0].contains("nested 64 deep"), "{errors:?}");
        assert_eq!(world.script_stack.len(), MAX_SCRIPT_DEPTH, "nothing pushed");
    }

    #[test]
    fn dispatches_nested_too_deep_are_refused() {
        let mut world = crate::world::test_world();
        world.dispatch_depth = MAX_DISPATCH_DEPTH;
        assert!(!world.as_fresh_event(|_| panic!("must not run")));
        assert!(world.stats().errors[0].contains("nested"));
    }

    #[test]
    fn reroute_below_the_limit_tries_the_script() {
        let mut world = crate::world::test_world();
        world.reroute_depth = MAX_REROUTE_DEPTH - 1;
        assert!(!world.reroute(None, "nosuchscript"));
        let errors = &world.stats().errors;
        assert_eq!(errors.len(), 1);
        assert!(!errors[0].contains("depth limit"), "{errors:?}");
        assert_eq!(
            world.reroute_depth,
            MAX_REROUTE_DEPTH - 1,
            "depth is restored"
        );
    }

    #[test]
    fn an_empty_reroute_runs_nothing() {
        let mut world = crate::world::test_world();
        world.reroute_depth = MAX_REROUTE_DEPTH;
        assert!(world.reroute(None, ""));
        assert!(world.stats().errors.is_empty());
    }

    #[test]
    fn events_reach_a_handling_object_only_when_it_handles_the_type() {
        // An object with no script never runs one, so count the script run instead.
        let mut world = crate::world::test_world();
        let module = world.create_fake_pc();
        world.object_mut(module).unwrap().script = Some("noop".into());
        // Not enabled: nothing runs and nothing is an error.
        assert!(world.fire(module, EventType::MODULE_START, ObjectId::INVALID));
        assert!(world.stats().errors.is_empty());
        assert!(world.stats().scripts.is_empty());

        world.object_mut(module).unwrap().enable_events(true);
        // Enabled, but the script is not in the resources: a load error, reported as false.
        assert!(!world.fire(module, EventType::MODULE_START, ObjectId::INVALID));
        assert_eq!(world.stats().errors.len(), 1);
    }

    #[test]
    fn a_script_that_returns_at_once_counts_as_run() {
        // RETN at the entry point: the 13-byte header, then one two-byte instruction
        // (opcode and type).
        let mut bytes = b"NCS V1.0".to_vec();
        bytes.push(0x42);
        bytes.extend_from_slice(&15u32.to_be_bytes());
        bytes.extend_from_slice(&[0x20, 0x00]);
        let script = nwscript::Ncs::parse(&bytes).expect("minimal script");

        let mut world = crate::world::test_world();
        world.insert_script("noop", script);
        let target = world.create_fake_pc();
        let event = Event::new(EventType::INVALID, ObjectId::INVALID, target);
        let ran = world.run_script("noop", &event.into_value());
        assert!(ran, "{:?}", world.stats().errors);
        assert_eq!(world.stats().scripts.get("noop"), Some(&1));
        assert!(world.stats().errors.is_empty());
    }
}
