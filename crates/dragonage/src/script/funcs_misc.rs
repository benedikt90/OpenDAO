//! Routines with no single home: ToString, the print and log routines, the party, the game UI
//! and load state, faction hostility, and the event object. Creature properties are in `funcs_rules`.
//!
//! The C++ left most of these unimplemented, so their behaviour is inferred from the real scripts
//! and noted per routine. Their state lives in [`ScriptState`] on the world. Nothing in the engine
//! sets most of it yet, so it is recorded for the code that will read it later.
//!
//! Left out: `ReadIniEntry` returns an empty string, since no INI reader is ported.

use crate::det::HashMap;
use nwscript::{new_array, Error, FunctionContext, ObjectId, Variable};

use super::funcs_effect;
use super::funcs_m2da;
use super::funcs_m2da::TwoDaRegistry;
use super::funcs_object::object_param;
use super::funcs_plot;
use super::funcs_state;
use super::host::{DaHost, WorldRoutineFn};
use crate::events::event_cell;
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("GetHasAchievementByID", get_has_achievement_by_id),
    (
        "ShowAreaUnlockedNotification",
        show_area_unlocked_notification,
    ),
    ("ToString", to_string),
    ("ObjectToString", object_to_string),
    ("PrintInteger", print_integer),
    ("PrintFloat", print_float),
    ("PrintString", print_string),
    ("PrintObject", print_object),
    ("PrintVector", print_vector),
    ("PrintResource", print_resource),
    ("PrintToLog", print_to_log),
    ("PrintToLogAndFlush", print_to_log),
    ("PrintToLogWindow", print_to_log_window),
    ("LogTrace", log_trace),
    ("GetParty", get_party),
    ("GetPartyList", get_party_list),
    ("AddToParty", add_to_party),
    ("RemoveFromParty", remove_from_party),
    ("GetPartySize", get_party_size),
    ("GetPartyPoolList", get_party_pool_list),
    ("GetPartyLeader", get_party_leader),
    ("IsFollower", is_follower),
    ("GetEventObject", get_event_object),
    ("GetLowResTimer", get_low_res_timer),
    ("SetGroupHostility", set_group_hostility),
    ("SetPartyPickerGUIStatus", set_party_picker_gui_status),
    ("SetWorldMapGuiStatus", set_world_map_gui_status),
    ("SetWorldMapPrimary", set_world_map_primary),
    ("SetWorldMapSecondary", set_world_map_secondary),
    ("SetLoadHint", set_load_hint),
    (
        "SetCreaturesGlobalMaxTimeBeforeDecay",
        set_creatures_max_decay,
    ),
    ("PreloadCharGen", preload_char_gen),
    ("PlayMusic", play_music),
    ("LoadCutscene", load_cutscene),
    ("ReadIniEntry", read_ini_entry),
    ("SendToRunDatabase", send_to_run_database),
    ("SendGameEventRunDatabase", send_game_event_run_database),
];

/// Register every routine in this module, and in the modules whose state it shares, with `host`.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
    funcs_m2da::register(host);
    funcs_plot::register(host);
    funcs_effect::register(host);
}

/// The script-side state of the world. The world owns one; see [`World::script`].
/// How many print and log lines are kept: the newest, the oldest half is dropped when the log is
/// full. A fight writes thousands of lines (LogTrace in the plot and combat scripts, every frame),
/// and the log grew without bound (about 1 GB in a few minutes).
const SCRIPT_LOG_CAP: usize = 4096;

#[derive(Default)]
pub struct ScriptState {
    /// Lines written by the print and log routines, oldest first (the newest `SCRIPT_LOG_CAP`).
    pub(crate) log: Vec<String>,
    /// Lines dropped from the front of `log` so far.
    pub(crate) log_dropped: usize,
    /// The party, when the script set one. Empty means the hero is the party.
    pub(crate) party: Vec<ObjectId>,
    /// The leader cell written by SetPartyLeader (0x661320 -> 0x636180 stores creatures only). It is
    /// kept apart from the party order; GetPartyLeader reads it back.
    pub(crate) party_leader: Option<ObjectId>,
    /// Hostility between groups, keyed by the group pair with the smaller id first.
    pub(crate) factions: HashMap<(i32, i32), i32>,
    /// Game UI and load state the scripts set.
    pub(crate) ui: UiState,
    pub(crate) plots: funcs_plot::PlotState,
    pub(crate) state: funcs_state::StateStore,
    pub(crate) twodas: TwoDaRegistry,
}

/// One line of a recorded conversation: the speaker's name string and the line's, both talk-table ids (the movie
/// calls `GetTlkString` on them), and whether the player said it (`Journal.Conversations.<i>.ConversationLines.<j>`).
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationLine {
    pub speaker: u32,
    pub line: u32,
    pub player: bool,
}

/// The most conversations the history keeps: every one of the 21 retail saves holds exactly 25 (pass 783).
pub const MAX_CONVERSATIONS: usize = 25;

/// What the scripts set on the game UI and the loader. Nothing draws it yet.
#[derive(Default, Debug)]
pub struct UiState {
    pub party_picker_gui: bool,
    /// The party picker's status as the script set it: 0 no use, 1 read only, 2 use (`PartyPicker` movie).
    pub party_picker_status: i32,
    /// The backpack's order (`Party.BackpackSort`, set by `<screen>.SetBackpackSort`): 0 by type, 1 alphabetically,
    /// 2 newest first. GUESSED: the exe's handlers (0xc0b198, 0xc0a0c0) are not read; the picker's three labels name them.
    pub backpack_sort: u8,
    /// The quickbar's lock (`Party.QuickbarLocked`, save label 16292): the player's toggle on the bar.
    pub quickbar_locked: bool,
    /// The ability that waits for a target (the play's targeting mode): its quickslot shows `.PendingActivation`.
    pub pending_ability: Option<i32>,
    /// The conversations the party held, oldest first, each as its lines (the journal's Conversation History). Only the
    /// lines with a talk-table string are kept: the movie reads each as a string id.
    pub conversations: Vec<Vec<ConversationLine>>,
    pub world_map_gui: bool,
    pub world_map_primary: Option<ObjectId>,
    /// The world map's pins and their states as the scripts set them (see `world_map`).
    pub world_map: crate::world_map::WorldMapState,
    /// The last SetLoadHint: the hint and its second argument.
    pub load_hint: Option<(i32, i32)>,
    pub creatures_max_decay: Option<i32>,
    pub char_gen_preloaded: bool,
    pub music: Option<String>,
    pub cutscenes: Vec<String>,
    /// Strings sent with SendToRunDatabase, and the game events sent with
    /// SendGameEventRunDatabase, formatted.
    pub run_database: Vec<String>,
}

impl ScriptState {
    /// The hostility stored for the pair of groups by SetGroupHostility, if any.
    pub(crate) fn group_hostility(&self, a: i32, b: i32) -> Option<i32> {
        self.factions.get(&(a.min(b), a.max(b))).copied()
    }
}

impl ScriptState {
    /// Write one line to the log, dropping the oldest half when the log is full.
    pub(crate) fn push_log(&mut self, line: String) {
        // DAO_SCRIPT_LOG=1 echoes each line to stderr as it is written (a debug aid for the headless runs).
        if std::env::var_os("DAO_SCRIPT_LOG").is_some() {
            eprintln!("[script-log] {line}");
        }
        if self.log.len() >= SCRIPT_LOG_CAP {
            let drop = SCRIPT_LOG_CAP / 2;
            self.log.drain(..drop);
            self.log_dropped += drop;
        }
        self.log.push(line);
    }
}

impl World {
    /// The lines the print and log routines wrote, oldest first (the newest that are kept).
    pub fn script_log(&self) -> &[String] {
        &self.script.log
    }

    /// The number of lines written so far, dropped or kept. Mark it before a run of scripts, then
    /// read what they wrote with [`World::script_log_since`].
    pub fn script_log_total(&self) -> usize {
        self.script.log_dropped + self.script.log.len()
    }

    /// The lines written after the mark `total` (a [`World::script_log_total`] value), oldest first.
    /// Lines dropped since the mark are not there.
    pub fn script_log_since(&self, total: usize) -> Vec<String> {
        let kept_from = self.script.log_dropped;
        let start = total.saturating_sub(kept_from).min(self.script.log.len());
        self.script.log[start..].to_vec()
    }

    /// The script-side UI and load state.
    pub fn ui(&self) -> &UiState {
        &self.script.ui
    }

    /// Record a load hint as `SetLoadHint(row, sheet)` does (the play view's debug op `loadhint` uses it).
    pub fn set_load_hint(&mut self, row: i32, sheet: i32) {
        self.script.ui.load_hint = Some((row, sheet));
    }

    /// The ability the player is choosing a target for, if any (the quickslot's pending light).
    pub fn set_pending_ability(&mut self, ability: Option<i32>) {
        self.script.ui.pending_ability = ability;
    }

    /// A conversation begins: the history opens a new record.
    pub fn begin_conversation_record(&mut self) {
        let list = &mut self.script.ui.conversations;
        list.push(Vec::new());
        if list.len() > MAX_CONVERSATIONS {
            list.remove(0);
        }
    }

    /// A line was said in the conversation that is running. A line with no talk-table string (`line` 0) is not kept.
    pub fn record_conversation_line(&mut self, speaker: u32, line: u32, player: bool) {
        if line == 0 {
            return;
        }
        if let Some(record) = self.script.ui.conversations.last_mut() {
            record.push(ConversationLine {
                speaker,
                line,
                player,
            });
        }
    }

    /// The sort picker's choice (`SetBackpackSort`): 0 by type, 1 alphabetically, 2 newest; another number is ignored.
    pub fn set_backpack_sort(&mut self, sort: i64) {
        if (0..=2).contains(&sort) {
            self.script.ui.backpack_sort = sort as u8;
        }
    }

    /// Set the party picker's status as `SetPartyPickerGUIStatus` does (0 no use, 1 read only, 2 use). The navbar's party
    /// button is enabled by it (see `hud_backend`); the play view's debug op sets it too.
    pub fn set_party_picker_status(&mut self, status: i32) {
        self.script.ui.party_picker_gui = status != 0;
        self.script.ui.party_picker_status = status;
    }

    /// The world map as the scripts left it. The play view loads the primary map into it when the map opens.
    pub fn world_map_mut(&mut self) -> &mut crate::world_map::WorldMapState {
        &mut self.script.ui.world_map
    }

    /// Set the party. The hero is the party when none is set.
    pub fn set_party(&mut self, members: Vec<ObjectId>) {
        for &id in &members {
            self.remember_in_pool(id);
        }
        self.script.party = members;
    }

    /// The party members that exist, in the order the party list gives them (AddToParty, RemoveFromParty and
    /// SetPartyLeader write it); then the hero, when the list does not name it, and the active followers the
    /// scripts joined since (addparty). With no list, the hero comes first. A listed follower whose FollowerState
    /// is no longer active (the party picker dropped it) is out.
    pub(crate) fn party_members(&self) -> Vec<ObjectId> {
        let dropped = |id: &ObjectId| {
            self.game.follower_states.contains(id)
                && !crate::party::active_follower_state(self.game.int(*id, "FollowerState"))
        };
        let mut members: Vec<ObjectId> = Vec::new();
        for id in self
            .script
            .party
            .iter()
            .copied()
            .filter(|id| self.contains(*id) && !dropped(id))
            .chain(self.hero())
            .chain(self.active_followers())
        {
            if !members.contains(&id) {
                members.push(id);
            }
        }
        members
    }
}

/// A description of an object for scripts and the log, as `ObjectToString` writes it: its tag and
/// its id.
pub(crate) fn describe(world: &World, id: ObjectId) -> String {
    match world.object(id) {
        Some(object) => format!("object<{}, {:#010x}>", object.tag, id.0),
        None => "object<invalid>".to_string(),
    }
}

/// A variable as text. Floats and vectors use six decimals, as `%f` does in C.
fn text_of(world: &World, value: &Variable) -> String {
    match value {
        Variable::Void => String::new(),
        Variable::Int(v) => v.to_string(),
        Variable::Float(v) => format!("{v:.6}"),
        Variable::String(s) => s.clone(),
        Variable::Object(id) => describe(world, *id),
        Variable::Vector([x, y, z]) => format!("{x:.6} {y:.6} {z:.6}"),
        _ => String::new(),
    }
}

/// An array of object values.
fn object_array(ids: Vec<ObjectId>) -> Variable {
    let array = new_array();
    array
        .borrow_mut()
        .extend(ids.into_iter().map(Variable::Object));
    Variable::Array(array)
}

/// Whether the achievement with id `id` is unlocked (0x651cf0 -> 0x47a5c0): the flag of the store record of that
/// index, 0 for an id outside the achievements table.
fn get_has_achievement_by_id(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let id = ctx.params[0].as_int()?;
    ctx.ret = Variable::Int(world.has_achievement_id(id) as i32);
    Ok(())
}

/// The area-unlocked banner is UI, which is not ported. The routine does nothing.
/// `ShowAreaUnlockedNotification(name, icon)`: the uber banner of a newly reached area, with the name as its
/// sub-header (`area_core` passes `GetName(OBJECT_SELF)` once per area, on the first entry where
/// `areadata.UnlockNotification` is set). The banner is the movie's `ALERT_WORLD_MAP` entry; the movie plays its
/// own fanfare (sound_gui 119) and shows the header "Area unlocked" (`LOC_ALERT_AREA_UNLOCKED`).
fn show_area_unlocked_notification(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let name = ctx.params[0].as_str()?.to_string();
    let icon = ctx.params[1].as_str()?.to_string();
    world.push_uber_alert(crate::alerts::ALERT_WORLD_MAP, &name, &icon);
    Ok(())
}

/// Handler 0x64f890: the object id printed with `%d` (wide format at 0xaea900), whether or not
/// the object exists. Scripts use it to build unique local variable names.
fn object_to_string(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = ctx.params[0].as_object()?;
    ctx.ret = Variable::String((id.0 as i32).to_string());
    Ok(())
}

/// ToString, verified against `DAOrigins.exe` (handler 0x668f30): an int prints as `%ld`, a float as `%f`, and an
/// object as its tag (the string at +0xb8 of the object's data, the one GetTag returns). An id that names no object
/// gives the empty string. Every other type, strings and vectors included, gives the engine's cast-failure text.
fn to_string(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = match &ctx.params[0] {
        Variable::Int(v) => v.to_string(),
        Variable::Float(v) => super::funcs_string::printf_f(*v, 0, 6),
        Variable::Object(id) => world.object(*id).map(|o| o.tag.clone()).unwrap_or_default(),
        _ => "(can not cast variable to string)".to_string(),
    };
    ctx.ret = Variable::String(text);
    Ok(())
}

fn print_integer(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = text_of(world, &ctx.params[0]);
    world.script.push_log(text);
    Ok(())
}

fn print_float(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[0].as_float()?;
    let width = ctx.params[1].as_int()?.max(0) as usize;
    let decimals = ctx.params[2].as_int()?.max(0) as usize;
    world.script.push_log(format!("{value:>width$.decimals$}"));
    Ok(())
}

fn print_string(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?.to_string();
    world.script.push_log(text);
    Ok(())
}

fn print_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = text_of(world, &ctx.params[0]);
    world.script.push_log(text);
    Ok(())
}

fn print_vector(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = text_of(world, &ctx.params[0]);
    world.script.push_log(text);
    Ok(())
}

fn print_resource(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?.to_string();
    world.script.push_log(text);
    Ok(())
}

fn print_to_log(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?.to_string();
    world.script.push_log(text);
    Ok(())
}

fn print_to_log_window(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?;
    let window = ctx.params[1].as_str()?;
    world.script.push_log(format!("[{window}] {text}"));
    Ok(())
}

/// `LogTrace(level, message, object)`: the level in brackets, then the message, then the object
/// if one is given. The level is not filtered.
fn log_trace(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let level = ctx.params[0].as_int()?;
    let message = ctx.params[1].as_str()?.to_string();
    let mut line = format!("[{level}] {message}");
    if let Some(object) = object_param(world, ctx, 2) {
        line.push_str(&format!(" ({})", describe(world, object)));
    }
    world.script.push_log(line);
    Ok(())
}

/// GetParty always answers OBJECT_INVALID: handler 0x651610 pops its object and pushes the constant -1.
/// Scripts use GetPartyList for the members.
fn get_party(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Object(ObjectId::INVALID);
    Ok(())
}

fn get_party_list(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // The argument is not used: the list is the whole party.
    ctx.ret = object_array(world.party_members());
    Ok(())
}

/// `GetPartyLeader()` (handler 0x66ac20): the leader cell that SetPartyLeader writes. The engine
/// answers -1 when there is no party; the port has no party manager, so it falls back to the first
/// party member (the hero when no party is set) while no leader was stored or the stored object is
/// gone.
fn get_party_leader(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let stored = world.script.party_leader.filter(|&id| world.contains(id));
    let leader = stored.or_else(|| world.party_members().first().copied());
    ctx.ret = Variable::Object(leader.unwrap_or(ObjectId::INVALID));
    Ok(())
}

/// The party pool (ROUTINES.md 395): the hero, the active companions, the companions in camp and the rest of the pool
/// (`party::World::pool_roster`, the exe's vector at party+0x244).
fn get_party_pool_list(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = object_array(world.pool_roster());
    Ok(())
}

/// `AddToParty(creature, object)`: put the creature in the party. The table calls this id `InvalidFunction396` in
/// the C++ headers, but the executable registers `COMMAND_ADDTOPARTY` with handler 0x65e560, which pops two objects
/// and passes the first to the party manager's add operation (0x63b9a0, mode 1); the second is read and unused.
fn add_to_party(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(id) = object_param(world, ctx, 0) {
        let mut members = world.party_members();
        if !members.contains(&id) {
            members.push(id);
            world.set_party(members);
        }
    }
    Ok(())
}

/// `RemoveFromParty(creature)`: take the creature out of the party (handler 0x65e5c0, the manager's operation 0).
fn remove_from_party(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(id) = object_param(world, ctx, 0) {
        let mut members = world.party_members();
        members.retain(|&m| m != id);
        world.set_party(members);
    }
    Ok(())
}

/// `GetPartySize(object)`: how many creatures are in the party (handler 0x65e610 asks the manager, 0x62f9d0, and
/// reads its object argument without using it).
fn get_party_size(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.party_members().len() as i32);
    Ok(())
}

/// Whether the object is in the party list. Handler 0x660cf0 looks the id up in the vector at
/// party+0x234 (`FUN_00631830`), the same vector `GetPartyList` (0x672ba0) copies, and does not
/// exclude the hero: a party member is a "follower" whether or not it is the player.
fn is_follower(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let follower = match object_param(world, ctx, 0) {
        Some(id) => world.party_members().contains(&id),
        None => false,
    };
    ctx.ret = Variable::Int(follower as i32);
    Ok(())
}

/// GetEventObject(event, index): the index-th entry of the event's object list. Verified
/// (handler 0x650990, string 0xb0cca8 pushed at 0x675c8d): it reads the event handle and the
/// index and returns `objects[index]` from the vector at event+0x10 (helper 0xa5a2b0), or -1
/// (no object) past the end. The list is separate from the event's creator and target; whoever
/// fires the event fills it (SetEventObject, or the engine for its own events).
fn get_event_object(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let key = format!("event:o:{index}");
    let object = event_cell(&ctx.params[0]).map(|event| {
        let event = event.borrow();
        match event.variables.get(&key) {
            Some(Variable::Object(o)) => *o,
            // Stand-in (unverified): the engine events this port fires itself (perception,
            // damage, commands, dialogue) do not fill the list, so a list nobody set reads
            // as the creator (0) and the target (1), as GetEventObject did before. An event a
            // script made with Event() has an empty list, as in the engine.
            _ if !event.object_array_known
                && !event.variables.contains("event:o:0")
                && !event.variables.contains("event:o:1") =>
            {
                match index {
                    0 => event.creator,
                    1 => event.target,
                    _ => ObjectId::INVALID,
                }
            }
            _ => ObjectId::INVALID,
        }
    });
    ctx.ret = Variable::Object(object.unwrap_or(ObjectId::INVALID));
    Ok(())
}

/// Handler 0x64e960 is `GetTickCount()` (the import at 0xada208): milliseconds, wrapping like a 32-bit
/// tick count, with a fixed offset so the value does not start at zero. The engine's count is the wall
/// clock; the port uses the game clock (`World::now`) instead, so a scripted run gives the same values
/// every time (the scripts use it for ambient and idle timing, and a wall clock made runs differ).
fn get_low_res_timer(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ticks = (world.now().as_millis() as u32).wrapping_add(60_000);
    ctx.ret = Variable::Int(ticks as i32);
    Ok(())
}

/// Store the hostility between two groups. The pair is unordered, so the order of the groups
/// does not matter.
fn set_group_hostility(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let a = ctx.params[0].as_int()?;
    let b = ctx.params[1].as_int()?;
    let hostility = ctx.params[2].as_int()?;
    // Handler 0x65b9a0 -> 0x64c060: the engine keeps a set of hostile pairs. Two equal groups are
    // ignored; the value 1 adds the pair and every other value removes it, so only 0 and 1 can be
    // read back (the port's earlier 2, "neutral", reads as 0). A change re-sends APPEAR to the
    // creatures that already perceive each other (`World::set_group_hostility`).
    world.set_group_hostility(a, b, hostility);
    Ok(())
}

fn set_party_picker_gui_status(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let status = ctx.params[0].as_int()?;
    world.set_party_picker_status(status);
    Ok(())
}

fn set_world_map_gui_status(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let status = ctx.params[0].as_int()?;
    world.script.ui.world_map.gui_status = status;
    world.script.ui.world_map_gui = status != 0;
    Ok(())
}

fn refresh_world_map_locations(world: &mut World) {
    let Some(area) = world.current_area().and_then(|id| world.object(id)) else {
        return;
    };
    let resref = area.resref.clone();
    world
        .script
        .ui
        .world_map
        .entered_area(&resref, &world.resources);
}

/// SetWorldMapPrimary(object map): the map object the script names becomes the primary map. The Deep Roads' area scripts
/// name `underground_map` and the city gates' (`cli400ar`) `denerim_climax` (the handle from `GetObjectByTag`, see
/// [`crate::world_map::map_handle`]), so that map's pins are the scripts' from then on. The map file is read here, as the
/// pins are named before the window opens.
fn set_world_map_primary(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let map = ctx.params.first().and_then(|v| v.as_object().ok());
    if let Some(tag) = map.and_then(crate::world_map::map_tag_of_handle) {
        let resources = world.resources.clone();
        crate::world_map::set_primary_map_for_scripts(
            &mut world.script.ui.world_map,
            &resources,
            crate::world_map::AltMap::from_tag(tag),
        );
    }
    world.script.ui.world_map.selected_primary = Some(
        map.and_then(crate::world_map::map_tag_of_handle)
            .unwrap_or("")
            .to_owned(),
    );
    refresh_world_map_locations(world);
    world.script.ui.world_map_primary = object_param(world, ctx, 0);
    Ok(())
}

/// SetWorldMapSecondary(object map): the map the movie's swap button shows (`denpt_map` names the Wide Open World while the
/// city map is primary). It is kept as a tag for the pin clicks (`play pin` swaps to it when the pin is not on the primary).
fn set_world_map_secondary(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let map = ctx.params.first().and_then(|v| v.as_object().ok());
    world.script.ui.world_map.secondary = map.and_then(crate::world_map::map_tag_of_handle);
    refresh_world_map_locations(world);
    Ok(())
}

fn set_load_hint(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let hint = ctx.params[0].as_int()?;
    let second = ctx.params[1].as_int()?;
    world.script.ui.load_hint = Some((hint, second));
    Ok(())
}

fn set_creatures_max_decay(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.script.ui.creatures_max_decay = Some(ctx.params[0].as_int()?);
    Ok(())
}

fn preload_char_gen(world: &mut World, _ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.script.ui.char_gen_preloaded = true;
    Ok(())
}

fn play_music(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let music = ctx.params[0].as_str()?.to_string();
    world
        .game
        .sounds
        .push(crate::game_state::SoundRequest::PlayMusic {
            music: music.clone(),
        });
    world.script.ui.music = Some(music);
    Ok(())
}

/// `LoadCutscene(cutscene, object, ...)`: the resref is recorded for PlayCutscene, and the cutscene
/// starts for the object at once, as the engine's `LoadCutscene` starts its player. The int and
/// array arguments are not used yet (the engine's use of them is not decoded).
fn load_cutscene(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let name = ctx.params[0].as_str()?.to_string();
    let object = super::funcs_game::object_or_invalid(world, ctx, 1);
    super::funcs_game::start_cutscene(world, &name, object);
    world.script.ui.cutscenes.push(name);
    Ok(())
}

fn read_ini_entry(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let section = ctx.params[0].as_str()?;
    let key = ctx.params[1].as_str()?;
    world.game_ini.refresh();
    ctx.ret = Variable::String(world.game_ini.read(section, key).to_owned());
    Ok(())
}

fn send_to_run_database(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?.to_string();
    world.script.ui.run_database.push(text);
    Ok(())
}

/// Records the game event as one formatted line: its type, the two objects, the two ints and
/// the three strings.
fn send_game_event_run_database(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let event = ctx.params[0].as_int()?;
    let first = describe(world, ctx.params[1].as_object()?);
    let second = describe(world, ctx.params[2].as_object()?);
    let ints = (ctx.params[3].as_int()?, ctx.params[4].as_int()?);
    let strings = [
        ctx.params[5].as_str()?,
        ctx.params[6].as_str()?,
        ctx.params[7].as_str()?,
    ]
    .join("|");
    world.script.ui.run_database.push(format!(
        "event {event} {first} {second} {} {} {strings}",
        ints.0, ints.1
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::host::testing::invoke;

    /// `GetLowResTimer` follows the game clock, not the wall clock: the same clock gives the same value in every run,
    /// and the value moves with the clock.
    #[test]
    fn the_low_res_timer_follows_the_game_clock() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let first = invoke(&mut h, "GetLowResTimer", vec![]);
        drop(h);
        world.clock.advance(1.5);
        let mut h = DaHost::dao(&mut world);
        let second = invoke(&mut h, "GetLowResTimer", vec![]);
        assert_eq!(first, Variable::Int(60_000));
        assert_eq!(second, Variable::Int(61_500));
    }

    #[test]
    fn world_map_gui_status_distinguishes_read_only_from_travel() {
        let mut world = crate::world::test_world();
        for status in [2, 1, 0] {
            invoke(
                &mut DaHost::dao(&mut world),
                "SetWorldMapGuiStatus",
                vec![Variable::Int(status)],
            );
            assert_eq!(world.ui().world_map.gui_status, status);
        }
    }

    /// `SetWorldMapSecondary(GetObjectByTag("wide_open_world"))` (what `denpt_map` 0x4591 calls) keeps the map the script
    /// names. The invalid object clears the secondary map (0x700de5).
    #[test]
    fn set_world_map_secondary_keeps_the_map_the_script_names() {
        let mut world = crate::world::test_world();
        let wide = crate::world_map::map_handle(crate::world_map::WIDE_OPEN_WORLD_MAP).unwrap();
        invoke(
            &mut DaHost::dao(&mut world),
            "SetWorldMapSecondary",
            vec![Variable::Object(wide)],
        );
        assert_eq!(
            world.ui().world_map.secondary,
            Some(crate::world_map::WIDE_OPEN_WORLD_MAP)
        );
        invoke(
            &mut DaHost::dao(&mut world),
            "SetWorldMapSecondary",
            vec![Variable::Object(ObjectId::INVALID)],
        );
        assert_eq!(world.ui().world_map.secondary, None);
    }

    #[test]
    fn show_area_unlocked_notification_raises_a_world_map_banner() {
        // The banner's header comes from its type (ALERT_WORLD_MAP, 10) and its sub-header from the name passed.
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "ShowAreaUnlockedNotification",
            vec![
                Variable::String("Lothering".into()),
                Variable::String(String::new()),
            ],
        );
        drop(h);
        let banners = world.uber_alerts();
        assert_eq!(banners.len(), 1);
        assert_eq!(banners[0].kind, crate::alerts::ALERT_WORLD_MAP);
        assert_eq!(banners[0].custom_text, "Lothering");
        assert_eq!(banners[0].custom_icon, "");
    }

    #[test]
    fn to_string_describes_each_kind_of_value() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "ToString", vec![Variable::Int(-3)]),
            Variable::String("-3".into())
        );
        assert_eq!(
            invoke(&mut h, "ToString", vec![Variable::Float(1.5)]),
            Variable::String("1.500000".into())
        );
        assert_eq!(
            invoke(&mut h, "ToString", vec![Variable::Vector([1.0, 0.0, 0.0])]),
            Variable::String("(can not cast variable to string)".into())
        );
        assert_eq!(
            invoke(&mut h, "ToString", vec![Variable::String("x".into())]),
            Variable::String("(can not cast variable to string)".into())
        );
        let Variable::String(text) = invoke(&mut h, "ToString", vec![Variable::Object(pc)]) else {
            panic!("ToString returns a string");
        };
        assert_eq!(text, "[PC: Fakoo McFakeston]");
        assert_eq!(
            invoke(
                &mut h,
                "ToString",
                vec![Variable::Object(ObjectId::INVALID)]
            ),
            Variable::String(String::new())
        );
    }

    /// Handler 0x64f890 prints the object id with `%d`, existing object or not.
    #[test]
    fn object_to_string_is_the_decimal_id() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "ObjectToString", vec![Variable::Object(pc)]),
            Variable::String((pc.0 as i32).to_string())
        );
        assert_eq!(
            invoke(
                &mut h,
                "ObjectToString",
                vec![Variable::Object(ObjectId::INVALID)]
            ),
            Variable::String("2130706432".into())
        );
    }

    #[test]
    fn log_routines_write_to_the_log_in_order() {
        let mut world = crate::world::test_world();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "PrintString", vec![Variable::String("one".into())]);
            invoke(&mut h, "PrintInteger", vec![Variable::Int(2)]);
            invoke(
                &mut h,
                "PrintFloat",
                vec![Variable::Float(0.5), Variable::Int(6), Variable::Int(2)],
            );
            invoke(
                &mut h,
                "LogTrace",
                vec![
                    Variable::Int(3),
                    Variable::String("four".into()),
                    Variable::Object(ObjectId::INVALID),
                ],
            );
        }
        assert_eq!(world.script_log(), ["one", "2", "  0.50", "[3] four"]);
    }

    /// Seeded: the script log keeps its newest lines, not all of them (a fight wrote about 1 GB of
    /// them), and a mark taken before a run of scripts reads what they wrote, even after drops.
    #[test]
    fn the_script_log_is_bounded_and_marks_still_read_the_new_lines() {
        let mut world = crate::world::test_world();
        for i in 0..(SCRIPT_LOG_CAP * 3) {
            world.script.push_log(format!("old {i}"));
        }
        assert!(world.script_log().len() <= SCRIPT_LOG_CAP, "bounded");
        assert_eq!(world.script_log_total(), SCRIPT_LOG_CAP * 3, "counted");
        let mark = world.script_log_total();
        world.script.push_log("new a".to_string());
        world.script.push_log("new b".to_string());
        assert_eq!(world.script_log_since(mark), ["new a", "new b"]);
        // A mark older than the kept lines reads what is kept since it, no more
        assert_eq!(world.script_log_since(0).len(), world.script_log().len());
    }

    #[test]
    fn the_hero_is_the_party_until_one_is_set() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(pc);
        {
            let mut h = DaHost::dao(&mut world);
            assert_eq!(
                invoke(&mut h, "IsFollower", vec![Variable::Object(friend)]),
                Variable::Int(0)
            );
        }
        world.set_party(vec![pc, friend]);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "IsFollower", vec![Variable::Object(friend)]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut h, "IsFollower", vec![Variable::Object(pc)]),
            // The hero is in the party vector too (handler 0x660cf0 does not exclude it).
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut h, "GetParty", vec![Variable::Object(friend)]),
            Variable::Object(ObjectId::INVALID)
        );
    }

    #[test]
    fn creatures_join_and_leave_the_party() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(pc);
        let mut h = DaHost::dao(&mut world);
        let size = |h: &mut DaHost<'_>| invoke(h, "GetPartySize", vec![Variable::Object(pc)]);
        assert_eq!(size(&mut h), Variable::Int(1));
        let args = vec![Variable::Object(friend), Variable::Object(pc)];
        invoke(&mut h, "AddToParty", args.clone());
        invoke(&mut h, "AddToParty", args);
        assert_eq!(size(&mut h), Variable::Int(2));
        invoke(&mut h, "RemoveFromParty", vec![Variable::Object(friend)]);
        assert_eq!(size(&mut h), Variable::Int(1));
    }

    #[test]
    fn faction_hostility_is_symmetric() {
        let mut world = crate::world::test_world();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetGroupHostility",
                vec![Variable::Int(4), Variable::Int(1), Variable::Int(1)],
            );
            // Only 1 is hostile; any other value removes the pair, and equal groups are ignored.
            invoke(
                &mut h,
                "SetGroupHostility",
                vec![Variable::Int(5), Variable::Int(6), Variable::Int(2)],
            );
            invoke(
                &mut h,
                "SetGroupHostility",
                vec![Variable::Int(7), Variable::Int(7), Variable::Int(1)],
            );
        }
        assert_eq!(world.script.factions.get(&(1, 4)), Some(&1));
        assert_eq!(world.script.factions.get(&(5, 6)), Some(&0));
        assert_eq!(world.script.factions.get(&(7, 7)), None);
    }
}
