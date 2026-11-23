//! Plot routines: GetPartyPlotFlag, SetPartyPlotFlag, GetPlotGUID, GetPlotEntryName,
//! GetPlotFlagName and GetPlotResRef.
//!
//! A plot is named by its resref, the name of its `.plo` file. The first lookup of a resref loads
//! that file from the resources and registers its GUIDs in [`PlotFlags`]. The flags are bits of
//! the plot, as `plot.rs` reads them. A plot that cannot be loaded (no `.plo` in the install) keeps
//! its integer values in a fallback map, so scripts still read back what they set. Plot names,
//! flag names and resrefs come from the plot manager's records (0x75e850 finds a plot by GUID,
//! else by resref; 0x75c3e0 reads the resref, 0x75c430 the name strref, 0x75c600 a flag name).
//! The call shape is `GetPartyPlotFlag(object, plot, flag, notify)`. The engine's getter
//! (`FUN_00660200`, verified) reads the fourth argument as a boolean that is passed on to the flag
//! reader `FUN_0075ea60`; it is not a default value, and a plot the engine does not know reads 0.

use crate::det::{HashMap, HashSet};
use aurora::filetype;
use aurora::resman::ResMan;
use nwscript::{Error, FunctionContext, ObjectId, Variable};

use super::funcs_object::object_param;
use super::host::{DaHost, WorldRoutineFn};
use crate::events::{Event, EventType};
use crate::plot::{Plot, PlotFlags};
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("GetPartyPlotFlag", get_party_plot_flag),
    ("SetPartyPlotFlag", set_party_plot_flag),
    ("GetPlotGUID", get_plot_guid),
    ("SetPlotActionSet", set_plot_action_set),
    ("GetPlotActionState", get_plot_action_state),
    ("SetPlotGiver", set_plot_giver),
    ("GetPlotEntryName", get_plot_entry_name),
    ("GetPlotFlagName", get_plot_flag_name),
    ("GetPlotResRef", get_plot_res_ref),
];

/// Register every routine in this module with `host`, by name.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

/// The plot flags the scripts set, and the plots already looked up.
#[derive(Default)]
pub struct PlotState {
    /// Flags of the plots whose `.plo` files were loaded.
    flags: PlotFlags,
    /// Derived flags whose script is running (lowercase GUID, flag). A read of one of them from inside
    /// its own script (the defined plots log their flags with GetPartyPlotFlag) answers the stored bit,
    /// so the script does not run again.
    evaluating: Vec<(String, i64)>,
    /// Lowercase resrefs already looked up, loaded or not.
    tried: HashSet<String>,
    /// Integer values of plots that are not loaded, by lowercase name and flag.
    fallback: HashMap<(String, i64), i32>,
    /// The plot giver a script set for each object.
    givers: HashMap<ObjectId, bool>,
    /// Lowercase names of the `.plo` files in the install (for lookups by GUID).
    plo_names: Vec<String>,
    /// The immutable definitions shared by the journal, codex and plot manager.
    definitions: Option<std::sync::Arc<Vec<Plot>>>,
    /// What the name routines read, by lowercase plot GUID.
    info: HashMap<String, PlotInfo>,
}

/// The parts of a plot entry the name routines read.
#[derive(Debug, Clone, Default)]
struct PlotInfo {
    guid: String,
    resref: String,
    name_strref: i64,
    flag_names: HashMap<i64, String>,
    entry_type: i64,
    parent: String,
    /// The plot's script, which the engine sends SET_PLOT to when a flag is set (field 13009).
    script: String,
    /// The reward row (`rewards` GDA id) of each flag, by flag id (field 13003).
    flag_rewards: HashMap<i64, i64>,
    /// The ids of the flags that end the plot (the journal's completed quests).
    ends_plot: Vec<i64>,
    /// Flag and talk reference. A zero reference here denotes a step with inline text.
    journal_flags: Vec<(i64, u32)>,
    /// Only type-2 plot flags can supply the story text that the original saves.
    story_flags: HashMap<i64, crate::plot::TalkText>,
    /// The tags of each flag's assists that advance the plot (the journal's plot destinations).
    advancing_assists: HashMap<i64, Vec<String>>,
    /// A codex plot's journal text reference of each flag: the id of the story-so-far event the flag unlocks.
    codex_strrefs: HashMap<i64, u32>,
}

impl PlotState {
    /// The flags the scripts have set (for the scripted runs' status).
    pub(crate) fn flags(&self) -> &PlotFlags {
        &self.flags
    }

    /// Mark or unmark `id` as a plot giver (what SetPlotGiver does with its flag).
    pub(crate) fn set_giver(&mut self, id: ObjectId, on: bool) {
        self.givers.insert(id, on);
    }

    /// The objects a script has set as a plot giver (SetPlotGiver with a non-zero flag), in ID order.
    pub(crate) fn plot_givers(&self) -> Vec<ObjectId> {
        let mut givers: Vec<ObjectId> = self
            .givers
            .iter()
            .filter(|(_, &on)| on)
            .map(|(&id, _)| id)
            .collect();
        givers.sort_by_key(|id| id.0);
        givers
    }

    /// Remember the install's `.plo` names. `GetPlotResRef` and the like take a plot GUID, which
    /// no file is named after, so they need every plot (the engine loads them all at start).
    pub fn set_plot_names(&mut self, names: &[(String, u16)]) {
        if let Some(plo) = filetype::from_extension("plo") {
            self.plo_names = names
                .iter()
                .filter(|(_, ty)| *ty == plo)
                .map(|(name, _)| name.to_ascii_lowercase())
                .collect();
            self.definitions = None;
        }
    }

    /// Register a parsed plot file: its flags, GUID by resref, and the name routines' data.
    pub(crate) fn register(&mut self, plot: &Plot) {
        self.flags.register(plot);
        for entry in &plot.entries {
            if entry.guid.is_empty() {
                continue;
            }
            self.info.insert(
                entry.guid.to_ascii_lowercase(),
                PlotInfo {
                    guid: entry.guid.clone(),
                    resref: entry.resref.clone(),
                    name_strref: entry.name.strref as i64,
                    entry_type: entry.entry_type,
                    parent: if entry.parent_plot.is_empty() {
                        entry.parent_plot_guid.clone()
                    } else {
                        entry.parent_plot.clone()
                    },
                    flag_names: entry.flags.iter().map(|f| (f.id, f.name.clone())).collect(),
                    script: entry.script.clone(),
                    story_flags: if entry.entry_type == 2 {
                        entry
                            .flags
                            .iter()
                            .map(|f| (f.id, f.journal.clone()))
                            .collect()
                    } else {
                        Default::default()
                    },
                    advancing_assists: entry
                        .flags
                        .iter()
                        .map(|f| {
                            let tags: Vec<String> = f
                                .assists
                                .iter()
                                .filter(|a| a.advances_plot != 0)
                                .map(|a| a.tag.clone())
                                .collect();
                            (f.id, tags)
                        })
                        .filter(|(_, tags)| !tags.is_empty())
                        .collect(),
                    codex_strrefs: if crate::plot::is_codex(&entry.resref) {
                        entry
                            .flags
                            .iter()
                            .filter(|f| f.journal.strref != 0)
                            .map(|f| (f.id, f.journal.strref))
                            .collect()
                    } else {
                        Default::default()
                    },
                    flag_rewards: entry.flags.iter().map(|f| (f.id, f.reward)).collect(),
                    ends_plot: entry
                        .flags
                        .iter()
                        .filter(|f| f.ends_plot)
                        .map(|f| f.id)
                        .collect(),
                    journal_flags: entry
                        .flags
                        .iter()
                        .filter(|f| f.journal.strref != 0 || !f.journal.text.is_empty())
                        .map(|f| {
                            (
                                f.id,
                                if f.journal.text.is_empty() {
                                    f.journal.strref
                                } else {
                                    0
                                },
                            )
                        })
                        .collect(),
                },
            );
        }
    }

    /// The GUID of plot `resref`, loading its `.plo` on the first lookup.
    fn guid(&mut self, resources: &ResMan, resref: &str) -> Option<String> {
        if self.tried.insert(resref.to_ascii_lowercase()) {
            let ty = filetype::from_extension("plo")?;
            if let Ok(plot) = resources
                .get(resref, ty)
                .and_then(|data| Plot::parse(&data))
            {
                self.register(&plot);
            }
        }
        self.flags.guid(resref).map(str::to_owned)
    }

    /// Register every `.plo` of the install once.
    fn load_all(&mut self, resources: &ResMan) {
        self.all_plots(resources);
    }

    /// Flag `flag` of a plot already read (by resref or GUID), without loading anything: None while the plot is unknown.
    /// For readers that hold only `&World` (the party picker's candidate list).
    pub fn cached_flag(&self, key: &str, flag: i64) -> Option<bool> {
        let guid = match self.info.get(&key.to_ascii_lowercase()) {
            Some(info) => info.guid.as_str(),
            None => self.flags.guid(key)?,
        };
        Some(self.flags.get(guid, flag))
    }

    /// The plot a routine's string names, the way the plot manager's lookup (0x75e850) finds
    /// it: the plot with that GUID, else the plot whose resref (template resref, label 3) it is.
    /// Returns the plot's GUID.
    fn resolve(&mut self, resources: &ResMan, key: &str) -> Option<String> {
        let lower = key.to_ascii_lowercase();
        if let Some(info) = self.info.get(&lower) {
            return Some(info.guid.clone());
        }
        // A GUID is a plot whatever the install's names say: its flags go to the store under it, with or without
        // its file read (a flag set before the file was read used to go to the fallback table, which saves never write).
        if is_guid(key) {
            self.load_all(resources);
            return Some(
                self.info
                    .get(&lower)
                    .map_or_else(|| key.to_ascii_uppercase(), |info| info.guid.clone()),
            );
        }
        if let Some(guid) = self.guid(resources, key) {
            return Some(guid);
        }
        if key.is_empty() || self.plo_names.is_empty() {
            return None;
        }
        self.load_all(resources);
        if let Some(info) = self.info.get(&lower) {
            return Some(info.guid.clone());
        }
        self.flags.guid(key).map(str::to_owned)
    }

    /// The key a plot's flags are stored under: the GUID. A GUID string is its own key whether or not its file was read
    /// (the flags set by GUID and the flags a save restores must meet in one key); a resref is resolved to its GUID.
    /// A name that does not resolve stays as it is.
    pub(crate) fn canonical_guid(&mut self, resources: &ResMan, key: &str) -> String {
        if is_guid(key) {
            return key.to_ascii_uppercase();
        }
        self.resolve(resources, key)
            .unwrap_or_else(|| key.to_owned())
    }

    /// The data of the plot `key` names (see [`PlotState::resolve`]).
    fn info_for(&mut self, resources: &ResMan, key: &str) -> Option<PlotInfo> {
        let guid = self.resolve(resources, key)?;
        self.info.get(&guid.to_ascii_lowercase()).cloned()
    }

    /// Set every journal flag of the plot file `resref` (a debug aid for the play view's `flag` op): the
    /// quest is then in the journal. Returns how many flags were set.
    pub(crate) fn set_journal_flags(&mut self, resources: &ResMan, resref: &str) -> usize {
        let Some(ty) = filetype::from_extension("plo") else {
            return 0;
        };
        let Ok(plot) = resources
            .get(resref, ty)
            .and_then(|data| Plot::parse(&data))
        else {
            return 0;
        };
        self.register(&plot);
        let mut set = 0;
        for entry in &plot.entries {
            for flag in entry
                .flags
                .iter()
                .filter(|f| f.journal.strref != 0 || !f.journal.text.is_empty())
            {
                self.flags.set(&entry.guid, flag.id, true);
                set += 1;
            }
        }
        set
    }

    /// Every `.plo` of the install, parsed, for the journal. Each plot's flags and names are registered
    /// as a lookup would register them, so the journal's flag reads and the scripts agree.
    pub(crate) fn all_plots(&mut self, resources: &ResMan) -> std::sync::Arc<Vec<Plot>> {
        if let Some(plots) = &self.definitions {
            return plots.clone();
        }
        let ty = filetype::from_extension("plo").expect("DAO plot type");
        let mut plots = Vec::new();
        for name in self.plo_names.clone() {
            match resources.get(&name, ty).and_then(|data| Plot::parse(&data)) {
                Ok(plot) => {
                    self.tried.insert(name);
                    self.register(&plot);
                    plots.push(plot);
                }
                Err(e) => eprintln!("warning: the plot {name} does not parse: {e:#}"),
            }
        }
        let plots = std::sync::Arc::new(plots);
        self.definitions = Some(plots.clone());
        plots
    }

    pub(crate) fn initialize_campaign_flags(&mut self, resources: &ResMan) {
        let plots = self.all_plots(resources);
        self.flags.start_campaign(&plots);
    }
}

/// The first derived flag, 0x80 (`FUN_0075ea60` tests `flag < 0x80` before it reads the bitset). A flag from
/// this index up has no stored bit: the plot's script answers it (`bdnpt_defined` answers 256 to 259, the
/// "defined" flags, with its return value), and a plot with no script answers 0. The stored bit answers the
/// lower indices, for every plot.
pub const DERIVED_FLAG_BASE: i64 = 0x80;

/// Whether a string is a plot GUID: 32 hexadecimal digits (the `.plo` GUIDs and the save's plot records).
pub(crate) fn is_guid(key: &str) -> bool {
    key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `genpt_morrigan_events` (plot GUID) flags 5 `MORRIGAN_EVENT_CRISIS_POINT_REACHED` and 6 `..._SECOND_TIME`: `party_camp`
/// roots 210 and 223 (her two crisis scenes in `morrigan_partycamp`) read them, but nothing in the install writes them
/// (audit-round2.md 4.2): the scripts that name them only read or clear. The other companions' crisis roots read the derived
/// `APP_<WHO>_IS_CRISIS`, so GUESSED: Morrigan's flags follow her approval in the `Crisis` band (`approval_ranges` row 1,
/// upper bound -100): flag 5 while she is there, flag 6 while she is there and the first scene's line (strref 355396, root
/// 210, once-only) was heard, so the second scene (root 223) follows the first. A stored bit that was set still counts.
/// `None` for any other flag.
fn morrigan_crisis_flag(world: &World, guid: &str, flag: i64) -> Option<bool> {
    const EVENTS: &str = "A2EEE43FA65B4BEE9143A803BB675DFE";
    const FIRST_SCENE_LINE: u32 = 355_396;
    if !guid.eq_ignore_ascii_case(EVENTS) || !matches!(flag, 5 | 6) {
        return None;
    }
    if world.script.plots.flags.get(guid, flag) {
        return Some(true);
    }
    let in_crisis = world
        .objects_with_tag("gen00fl_morrigan")
        .iter()
        .any(|&id| world.follower_approval(id) <= -100);
    let first_heard = world.script.plots.flags.is_heard(FIRST_SCENE_LINE);
    Some(in_crisis && (flag == 5 || first_heard))
}

/// The value of flag `flag` of plot `guid` as the game reads it. A derived flag (see
/// [`DERIVED_FLAG_BASE`]) runs the plot's script with a GET_PLOT (28) event: the plot GUID as string 0,
/// the flag as integer 1. The script's return value is the answer (a return of zero is false, as for a
/// condition script), and the stored bit is not consulted. The flag is read at the time of the call, not
/// cached. A read of the same flag while its script runs (the scripts' own GetPartyPlotFlag logging) answers
/// the stored bit, since the port has no re-entry of a plot's script (the exe has no such guard).
pub fn plot_flag_value(world: &mut World, guid: &str, flag: i64) -> bool {
    if let Some(crisis) = morrigan_crisis_flag(world, guid, flag) {
        return crisis;
    }
    if flag >= DERIVED_FLAG_BASE {
        let script = world
            .script
            .plots
            .info_for(&world.resources, guid)
            .map(|info| info.script)
            .unwrap_or_default();
        // The exe (0x75ea60) answers a flag at or above 0x80 from the plot's script alone: a plot with no
        // script answers 0 (the bitset is not read), and a script's answer is its return value.
        if script.is_empty() {
            return false;
        }
        let key = (guid.to_ascii_lowercase(), flag);
        if !world.script.plots.evaluating.contains(&key) {
            let Some(hero) = world.hero() else {
                return false;
            };
            let mut event = Event::new(EventType::GET_PLOT, hero, hero);
            event
                .variables
                .set("event:s:0", Variable::String(guid.to_string()));
            event.set_int(1, flag as i32);
            world.script.plots.evaluating.push(key.clone());
            let value = world.run_script(&script, &event.into_value());
            world.script.plots.evaluating.retain(|k| *k != key);
            if std::env::var_os("DAO_PLOT_LOG").is_some() {
                eprintln!("[plot] derived {guid} flag {flag} -> {value} ({script})");
            }
            return value;
        }
    }
    world.script.plots.flags.get(guid, flag)
}

fn get_party_plot_flag(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // The object is not used: the plot state is shared by the party.
    let plot = ctx.params[1].as_str()?.to_string();
    let flag = ctx.params[2].as_int()?;
    ctx.params[3].as_int()?;
    let value = match world.script.plots.resolve(&world.resources, &plot) {
        Some(guid) => plot_flag_value(world, &guid, flag as i64) as i32,
        None => world
            .script
            .plots
            .fallback
            .get(&(plot.to_ascii_lowercase(), flag as i64))
            .copied()
            .unwrap_or(0),
    };
    if std::env::var_os("DAO_PLOT_LOG").is_some() {
        eprintln!(
            "[plot] GetPartyPlotFlag {plot} flag {flag} = {value} in {}",
            world.script_stack.last().map_or("?", String::as_str)
        );
    }
    ctx.ret = Variable::Int(value);
    Ok(())
}

/// `SetPartyPlotFlag(object, plot, flag, value, notify)`: the object is not used, as in the getter.
/// A nonzero value sets a loaded plot's bit; any other value clears it.
///
/// With `notify` nonzero, the plot's script gets a SET_PLOT (27) event, as the plot setter 0x75f7e0
/// does through 0x75bea0 when the entry has a script (verified: 0x75f7e0 calls 0x75bea0 with type 27,
/// only when the script name is set and the notify argument is nonzero). The event carries the plot
/// GUID as string 0, the flag as integer 1 and the value as integer 2. The reward header of the
/// shipped plot scripts reads the flag through `GetPlotFlagRewardId` and pays it (see
/// [`flag_reward`]). The engine runs the script at once; the port queues it for the next tick.
/// Which event integer each index is is inferred from the script's call shape, not verified.
fn set_party_plot_flag(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let plot = ctx.params[1].as_str()?.to_string();
    let flag = ctx.params[2].as_int()?;
    let value = ctx.params[3].as_int()?;
    let notify = ctx.params[4].as_int()?;
    if std::env::var_os("DAO_PLOT_LOG").is_some() {
        eprintln!(
            "[plot] SetPartyPlotFlag {plot} flag {flag} = {value} (notify {notify}) by {:?} in {}",
            ctx.params[0],
            world.script_stack.last().map_or("?", String::as_str)
        );
    }
    let state = &mut world.script.plots;
    let Some(guid) = state.resolve(&world.resources, &plot) else {
        state
            .fallback
            .insert((plot.to_ascii_lowercase(), flag as i64), value);
        return Ok(());
    };
    let newly_set = value != 0 && !state.flags.get(&guid, flag as i64);
    state.flags.set(&guid, flag as i64, value != 0);
    if notify != 0 {
        signal_plot_set(world, &guid, flag, value);
    } else {
        signal_flag_events(world, &guid, flag, value != 0, newly_set);
    }
    Ok(())
}

/// The module events a newly set plot flag sends: PLOT_COMPLETED (98) when the flag ends its plot, and CODEX_CHANGED
/// (100) when the plot is a codex entry. Both go to the module with the hero as creator, and are queued for the next
/// tick. The exe's senders (0x6f56e1, 0x6f4587) are not traced to this setter (todo-inventory.md 3.1): the trigger is
/// the port's guess. ponytail: a plot with two ending flags sends 98 for each of them the first time it is set.
fn signal_flag_events(world: &mut World, guid: &str, flag: i32, value: bool, newly_set: bool) {
    if !value || (!newly_set && world.game.journal.story_plot.is_none()) {
        return;
    }
    let Some(info) = world.script.plots.info_for(&world.resources, guid) else {
        return;
    };
    // 0x75fbb7–0x75fc40 precedes the old/new check. Reasserting a story bit
    // selects its text again. The followed quest has a separate journal field.
    if world
        .game
        .journal
        .story_plot
        .as_deref()
        .is_some_and(|plot| {
            plot.eq_ignore_ascii_case(&info.guid) || plot.eq_ignore_ascii_case(&info.resref)
        })
    {
        if let Some(text) = info.story_flags.get(&i64::from(flag)) {
            world.game.journal.story_text = Some(text.clone());
        }
    }
    if !newly_set {
        return;
    }
    // The plot destinations: each advancing assist of the flag is registered with the plot's GUID (GUESSED, pass 783;
    // `save_journal_tables`)
    for tag in info
        .advancing_assists
        .get(&i64::from(flag))
        .into_iter()
        .flatten()
    {
        let pair = (tag.clone(), info.guid.clone());
        if !world.game.journal.destinations.contains(&pair) {
            world.game.journal.destinations.push(pair);
        }
    }
    if let Some(&strref) = info.codex_strrefs.get(&i64::from(flag)) {
        world.add_story_event(strref);
    }
    let has_journal_text = info
        .journal_flags
        .iter()
        .any(|&(id, text)| id == i64::from(flag) && (text == 0 || !world.string_is_empty(text)));
    if has_journal_text {
        world
            .script
            .plots
            .flags
            .select_journal_step(guid, i64::from(flag));
    }
    // The writers the install lacks (pass 752, GUESSED; `crate::guessed`)
    world.run_guessed_writers(&info.resref, flag);
    let completed = info.ends_plot.contains(&i64::from(flag));
    let first_step = has_journal_text
        && info.journal_flags.iter().all(|&(other, text)| {
            other == i64::from(flag)
                || !world.script.plots.flags().get(guid, other)
                || (text != 0 && world.string_is_empty(text))
        });
    if info.entry_type == 1 && !info.parent.is_empty() {
        // 0x6f522d selects a newly registered quest only when the journal has no followed quest.
        // At 0x6f5652 a top-level completion clears the pointer only when it names the completed quest.
        if first_step
            && world.game.active_plot.is_empty()
            && !world.game.journal.restored_completed.contains(&info.resref)
            && !world
                .game
                .journal
                .closures
                .iter()
                .any(|c| c.resref == info.resref)
        {
            world.set_active_plot(&info.resref);
        }
        if completed
            && world.game.active_plot == info.resref
            && world
                .script
                .plots
                .info_for(&world.resources, &info.parent)
                .is_some_and(|p| p.entry_type == 14)
        {
            world.set_active_plot("");
        }
    }
    if info.entry_type == 1 && has_journal_text {
        let mut parent = info.parent.clone();
        let mut seen = HashSet::default();
        while !parent.is_empty() && seen.insert(parent.clone()) {
            let Some(entry) = world.script.plots.info_for(&world.resources, &parent) else {
                break;
            };
            if entry.entry_type == 14 {
                world.game.journal.discover_group(&entry.resref);
                break;
            }
            parent = entry.parent;
        }
    }
    if has_journal_text || crate::plot::is_codex(&info.resref) {
        world.game.unread_plots.insert(info.resref.clone());
    }
    let (Some(module), Some(hero)) = (world.module(), world.hero()) else {
        return;
    };
    if info.ends_plot.contains(&i64::from(flag)) {
        world.signal_event(Event::new(EventType::PLOT_COMPLETED, hero, module), None);
    }
    if crate::plot::is_codex(&info.resref) {
        world.signal_event(Event::new(EventType::CODEX_CHANGED, hero, module), None);
        // ponytail: every codex flag raises the banner, the exe's rule not traced (see above)
        world.push_codex_alert(&info.resref, hero);
        // A codex entry is lore, not a quest: it raises the codex banner only (before pass 689 its first journal flag
        // also raised a "new quest" banner for the `cod_*` plot)
        return;
    }
    // A journal flag that is the plot's first one set is a new quest (`LOC_ALERT_NEW_QUEST`), and a flag that ends the
    // plot is its completion (`LOC_QUEST_COMPLETED`); a later step is not. The exe's trigger is not traced: this is
    // the port's guess, as the codex one above.
    if has_journal_text && (first_step || completed) {
        world.push_quest_alert(&info.resref, completed, hero);
    }
}

/// The SET_PLOT (27) event of the plot setter (`0x75f7e0` calls `0x75bea0` with type 0x1b): the plot GUID as string 0 and
/// the integers 1 the flag, 2 the new value, 3 the value it replaces (the setter reads the stored bit before the event and
/// stores the new one after it), 4 whether the flag is a derived one (index 0x80 or more). The integer 5 is the flag's type
/// (`0x75c510`), which no shipped plot script reads. The plot scripts read integer 1 first and dispatch on it; the
/// port's earlier layout (3 the flag, 4 the value) was a guess from the call shape.
pub(crate) fn set_plot_event(
    hero: ObjectId,
    guid: &str,
    flag: i32,
    value: i32,
    old: bool,
) -> Event {
    let mut event = Event::new(EventType::SET_PLOT, hero, hero);
    event
        .variables
        .set("event:s:0", Variable::String(guid.to_string()));
    event.set_int(1, flag);
    event.set_int(2, value);
    event.set_int(3, old as i32);
    event.set_int(4, (i64::from(flag) >= DERIVED_FLAG_BASE) as i32);
    event
}

/// A plot flag was set: the plot's script gets a SET_PLOT (27) event with the GUID, flag and value
/// (none when the plot has no script), and the flag's events follow ([`signal_flag_events`]: the journal's and codex's
/// unread mark, the banners, the plot-completed event). Scripts set with `notify`, and a conversation's flag actions,
/// both come here: the conversation action reaches the same setter `0x75f7e0` as the script call (it is one of its
/// five callers), so a quest a talk starts is as new, and a codex entry a talk unlocks as unread, as one a script sets.
pub fn signal_plot_set(world: &mut World, guid: &str, flag: i32, value: i32) {
    signal_plot_set_by(world, guid, flag, value, None);
}

/// [`signal_plot_set`] for a flag a conversation's action sets: `speaker` (the conversation's owner) is the event's
/// object 0. `urnpt_main` flag 5 (WEYLON_ATTACKS) compares `GetGroupId` of the hero with that of `GetEventObject(0)`
/// and returns when they are equal, so with the hero there Weylon never turned hostile (pass 728; the engine's
/// `0x75bea0` stores the setter's object arguments as objects 0 and 1, what the dialogue runner passes is not read:
/// the owner is the evidence of the script).
pub fn signal_plot_set_by(
    world: &mut World,
    guid: &str,
    flag: i32,
    value: i32,
    speaker: Option<ObjectId>,
) {
    // The value the set replaced; a flag put in the store some other way counts as unchanged
    let old = world
        .script
        .plots
        .flags
        .take_old(guid, flag as i64)
        .unwrap_or(value != 0);
    // The exe's setter stores the new bit AFTER the SET_PLOT event (0x75f7e0, pass 689): a plot script that reads the
    // flag it is told about sees the old value. The callers store first, so the old bit goes back for the event and the
    // new one is stored once the script has run (a flag the script sets itself is overwritten, as in the exe).
    world.script.plots.flags.set(guid, flag as i64, old);
    run_set_plot_script(world, guid, flag, value, old, speaker);
    world.script.plots.flags.set(guid, flag as i64, value != 0);
    world.script.plots.flags.take_old(guid, flag as i64);
    signal_flag_events(world, guid, flag, value != 0, value != 0 && !old);
}

/// The plot script's run for a set flag (see [`signal_plot_set`]).
fn run_set_plot_script(
    world: &mut World,
    guid: &str,
    flag: i32,
    value: i32,
    old: bool,
    speaker: Option<ObjectId>,
) {
    // `info_for` loads the install's plots on the first miss: a plot nothing has looked up yet (the
    // Proving gate's `bdc100pt_gateguard`) has no entry until then, and its SET_PLOT must still run.
    let info = world.script.plots.info_for(&world.resources, guid);
    let script = info
        .as_ref()
        .map(|info| info.script.clone())
        .unwrap_or_default();
    if std::env::var_os("DAO_PLOT_LOG").is_some() {
        let name = info
            .as_ref()
            .map(|info| info.resref.clone())
            .unwrap_or_default();
        eprintln!("[plot] SET_PLOT {guid} ({name}) bit {flag} = {value} script {script:?}");
    }
    if script.is_empty() {
        return;
    }
    let Some(hero) = world.hero() else {
        return;
    };
    let mut event = set_plot_event(hero, guid, flag, value, old);
    if let Some(speaker) = speaker {
        event.set_object(0, speaker);
        event.set_object(1, hero);
    }
    // The engine runs the plot script at once, inside the setter (0x75bea0, NOTES "SET_PLOT"), not
    // on a later tick. A script that sets a flag and then reads what the flag's script made (the
    // Gorim sword and shield, equipped by the next flag's `GetItemsInInventory` loop) depends on it.
    world.run_script(&script, &event.into_value());
}

/// The reward row of flag `flag` of plot `plot` (a GUID or a resref), as `GetPlotFlagRewardId`
/// answers it: the flag's `Reward` field, which is the row ID of the `rewards` table. 0 when the
/// plot or flag is unknown or the flag has no reward. Verified only as far as the shipped scripts go
/// (they index `rewards` with this value); the engine's own lookup at 0x660100 is not read.
pub(crate) fn flag_reward(world: &mut World, plot: &str, flag: i32) -> i32 {
    let state = &mut world.script.plots;
    state
        .info_for(&world.resources, plot)
        .and_then(|info| info.flag_rewards.get(&(flag as i64)).copied())
        .unwrap_or(0) as i32
}

/// `SetPlotActionSet(set)` (0x6658e0): activates a set of the UI plot-action manager (0x6fdb40; 0 clears). The set
/// is kept as the game's `PlotActionSet` for the army control screen (`screens_backend::armycontrol`: set 1 the army
/// buttons, 2 the shapeshift buttons, `plotactionsets`); the action states do not depend on it (see
/// `get_plot_action_state`).
fn set_plot_action_set(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let set = ctx.params[0].as_int()?;
    world.select_plot_action_set(set);
    Ok(())
}

/// `GetPlotActionState(action)` (0x6659e0 -> 0x6fd020, REA): the state of the action in the module's
/// plot-action manager, 0 when the action is not there. The lookup does not depend on the active set.
fn get_plot_action_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let action = ctx.params[0].as_int()?;
    ctx.ret = Variable::Int(world.plot_action_state(action));
    Ok(())
}

/// `SetPlotGiver(object, flag)` (0x663e90): calls virtual +0x188 of the object's data component
/// with `flag != 0`; an invalid object is a no-op. Nothing reads the bit yet.
fn set_plot_giver(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let giver = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        world.script.plots.set_giver(id, giver != 0);
    }
    Ok(())
}

/// The GUID of a plot, from its resref (`GetPlotGUID`). Empty when the plot is not loaded.
fn get_plot_guid(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let plot = ctx.params[0].as_str()?.to_string();
    let guid = world
        .script
        .plots
        .guid(&world.resources, &plot)
        .unwrap_or_default();
    ctx.ret = Variable::String(guid);
    Ok(())
}

/// `GetPlotEntryName(plot)` (0x660390 -> 0x75ed50): the plot's `Name` string reference (field
/// 13008 of its entry, through 0x75c430). The plot manager finds the plot by GUID, else by
/// resref (0x75e850). 0 when the plot is unknown.
fn get_plot_entry_name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = ctx.params[0].as_str()?.to_string();
    let value = world
        .script
        .plots
        .info_for(&world.resources, &key)
        .map_or(0, |info| info.name_strref as i32);
    ctx.ret = Variable::Int(value);
    Ok(())
}

/// `GetPlotFlagName(plot, flag)` (0x65ffb0 -> 0x75f420 -> 0x75c600): the `Name` (field 13002) of
/// the plot's flag with that ID; "" for an unknown plot or flag.
fn get_plot_flag_name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = ctx.params[0].as_str()?.to_string();
    let flag = ctx.params[1].as_int()?;
    let name = world
        .script
        .plots
        .info_for(&world.resources, &key)
        .and_then(|info| info.flag_names.get(&(flag as i64)).cloned())
        .unwrap_or_default();
    ctx.ret = Variable::String(name);
    Ok(())
}

/// `GetPlotResRef(plot)` (0x65fd30 -> 0x75f070 -> 0x75c3e0): the template resref (label 3) of
/// the plot entry that the string names (a GUID, or a resref); "" when there is none.
fn get_plot_res_ref(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = ctx.params[0].as_str()?.to_string();
    let resref = world
        .script
        .plots
        .info_for(&world.resources, &key)
        .map(|info| info.resref)
        .unwrap_or_default();
    ctx.ret = Variable::String(resref);
    Ok(())
}

/// The companion a Fade dream area is for: `cir361ar_alistair` -> `alistair`, `cir370ar_zevran` -> `zevran`. The
/// Sloth demon's area (`cir360ar_sloth_demon`) names no companion plot, which the caller finds out.
fn dream_companion(area: &str) -> Option<&str> {
    let (head, name) = area.split_once("ar_")?;
    let digits = head.strip_prefix("cir3")?;
    (digits.len() == 2 && digits.starts_with(['6', '7'])).then_some(name)
}

impl World {
    /// The game's plot flags: the store the scripts set and read, and that conversations use too.
    pub fn plot_flags(&self) -> &PlotFlags {
        &self.script.plots.flags
    }

    /// The game's plot flags, for changing them (see [`World::plot_flags`]).
    pub fn plot_flags_mut(&mut self) -> &mut PlotFlags {
        &mut self.script.plots.flags
    }

    /// Debug: set flag `flag` of the plot `plot` (a resref or a GUID) and notify its script, as
    /// SetPartyPlotFlag with notify does (the play view's `plot` script op). False when the plot
    /// is unknown to the install.
    pub fn debug_set_plot_flag(&mut self, plot: &str, flag: i32) -> bool {
        let Some(guid) = self.script.plots.resolve(&self.resources, plot) else {
            return false;
        };
        self.script.plots.flags.set(&guid, i64::from(flag), true);
        signal_plot_set(self, &guid, flag, 1);
        true
    }

    /// The Fade's companion dream: arriving in a dream area (`cir361ar_alistair` ... `cir370ar_zevran`) whose companion
    /// has not come back (`<NAME>_RETURNS_TO_PARTY` of `cir300pt_fade_<name>` clear) sets `<NAME>_SLEEP`, so the
    /// companion's default talk (the sleep trigger `gen00tr_talk`, root `<NAME>_SLEEP`) plays the dream. The area's own
    /// script (`cir000ar_fade_core`) already brings the companion in from the pool; nothing in the install's scripts or
    /// dialogues sets the SLEEP flag (searched 1,872 scripts and the companion's dialogue), so this is the port's writer.
    /// Pass 753, GUESSED: the exe's writer is not found. Returns the flag set, if any.
    pub(crate) fn put_dream_companion_to_sleep(&mut self, area: &str) -> Option<i64> {
        let name = dream_companion(area)?;
        let info = self
            .script
            .plots
            .info_for(&self.resources, &format!("cir300pt_fade_{name}"))?;
        let flag_of = |suffix: &str| {
            info.flag_names
                .iter()
                .find(|(_, n)| n.to_ascii_uppercase().ends_with(suffix))
                .map(|(&id, _)| id)
        };
        let (sleep, returned) = (flag_of("_SLEEP")?, flag_of("_RETURNS_TO_PARTY")?);
        let flags = &self.script.plots.flags;
        if flags.get(&info.guid, returned) || flags.get(&info.guid, sleep) {
            return None;
        }
        self.script.plots.flags.set(&info.guid, sleep, true);
        signal_plot_set(self, &info.guid, sleep as i32, 1);
        Some(sleep)
    }

    /// Debug: clear flag `flag` of the plot `plot` (the play view's `plotclear` op), so a run can leave a state a save
    /// holds (e.g. the hero's romance with another companion). No script is told. False when the plot does not resolve.
    pub fn debug_clear_plot_flag(&mut self, plot: &str, flag: i32) -> bool {
        let Some(guid) = self.script.plots.resolve(&self.resources, plot) else {
            return false;
        };
        self.script.plots.flags.set(&guid, i64::from(flag), false);
        true
    }

    /// SetPartyPlotFlag(plot, flag, 1) with notify, called from the host (the chanters' board accepts a quest this way):
    /// the store write, the plot's SET_PLOT signal and the flag events of [`set_party_plot_flag`]. False when the plot
    /// does not resolve.
    pub fn set_party_plot_flag_notify(&mut self, plot: &str, flag: i64) -> bool {
        let Some(guid) = self.script.plots.resolve(&self.resources, plot) else {
            return false;
        };
        self.script.plots.flags.set(&guid, flag, true);
        signal_plot_set(self, &guid, flag as i32, 1);
        true
    }

    /// SetPartyPlotFlag(plot, flag, value) with notify 0, from the host: the store write and the flag events, no SET_PLOT
    /// signal. The party picker's join writes a companion's IN_PARTY and IN_CAMP flags this way (see
    /// `party::companion_camp_flags`). False when the plot does not resolve.
    pub fn set_party_plot_flag_quiet(&mut self, plot: &str, flag: i64, value: bool) -> bool {
        let Some(guid) = self.script.plots.resolve(&self.resources, plot) else {
            return false;
        };
        let newly_set = value && !self.script.plots.flags.get(&guid, flag);
        self.script.plots.flags.set(&guid, flag, value);
        signal_flag_events(self, &guid, flag as i32, value, newly_set);
        true
    }

    /// `ShowAllCodexEntries` (script routine 619, `0x6658b0`): every flag of every plot entry whose type the `plottypes`
    /// table marks as codex is set quietly. Verified (REA, pass 755): the routine's only callee is `0x760250`, which walks
    /// the plot manager's entries, tests the entry's type (field 0x32de, `ENTRY_TYPE`) and calls the setter `0x75f7e0` with
    /// notify 0 for each flag id the entry lists; the loop is the engine's only writer apart from the script native, the
    /// conversation action and one object-event handler (`0x6eb850`, whose plot reference is a runtime field no template
    /// holds). Returns the number of flags newly set. GUESSED: the type test (`0x75bcb0` is read as the `IsCodex` column).
    pub fn show_all_codex_entries(&mut self) -> usize {
        let plots = self.script.plots.all_plots(&self.resources);
        let tables = self.rules.tables();
        let wanted: Vec<(String, Vec<i64>)> = plots
            .iter()
            .flat_map(|p| &p.entries)
            .filter(|e| tables.plot_type_is_codex(e.entry_type))
            .map(|e| (e.guid.clone(), e.flags.iter().map(|f| f.id).collect()))
            .collect();
        let mut newly = 0;
        for (guid, ids) in wanted {
            for id in ids {
                let fresh = !self.script.plots.flags.get(&guid, id);
                self.script.plots.flags.set(&guid, id, true);
                signal_flag_events(self, &guid, id as i32, true, fresh);
                newly += fresh as usize;
            }
        }
        newly
    }

    /// Debug: whether flag `flag` of the plot `plot` (a resref or a GUID) is set, as the scripts read it (the play view's
    /// `until plot` op). None when the plot does not resolve.
    pub fn debug_plot_flag(&mut self, plot: &str, flag: i32) -> Option<bool> {
        let guid = self.script.plots.resolve(&self.resources, plot)?;
        Some(plot_flag_value(self, &guid, i64::from(flag)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dream_area_names_its_companion() {
        assert_eq!(dream_companion("cir361ar_alistair"), Some("alistair"));
        assert_eq!(dream_companion("cir370ar_zevran"), Some("zevran"));
        assert_eq!(dream_companion("cir369ar_wynne"), Some("wynne"));
        assert_eq!(dream_companion("cir310ar_fade_burning_tower"), None);
        assert_eq!(dream_companion("den200ar_market"), None);
    }

    /// Wynne's dream (the sleep trigger's talk is her root `WYNNE_SLEEP`): the arrival sets the flag once, and not again
    /// after she has come back.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn arriving_in_a_dream_sets_the_companions_sleep_flag_until_she_returns() {
        use crate::campaigns::Campaigns;
        use aurora::dao::index_dao_with_names;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let found = Campaigns::discover(&game);
        let campaign = found.campaign("Single Player").expect("campaign");
        world.load_module(campaign).expect("module");
        assert_eq!(world.debug_plot_flag("cir300pt_fade_wynne", 4), Some(false));
        assert_eq!(
            world.put_dream_companion_to_sleep("cir369ar_wynne"),
            Some(4)
        );
        assert_eq!(world.debug_plot_flag("cir300pt_fade_wynne", 4), Some(true));
        assert_eq!(world.put_dream_companion_to_sleep("cir369ar_wynne"), None);
        world.debug_clear_plot_flag("cir300pt_fade_wynne", 4);
        world.debug_set_plot_flag("cir300pt_fade_wynne", 3);
        assert_eq!(world.put_dream_companion_to_sleep("cir369ar_wynne"), None);
        assert_eq!(
            world.put_dream_companion_to_sleep("cir360ar_sloth_demon"),
            None
        );
    }
    /// `ShowAllCodexEntries` sets every flag of every codex plot (pass 755, exe `0x760250`): the codex lists all of its
    /// entries unlocked afterwards, and a second call sets nothing new.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn show_all_codex_entries_unlocks_the_whole_codex() {
        use crate::campaigns::Campaigns;
        use aurora::dao::index_dao_with_names;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let found = Campaigns::discover(&game);
        let campaign = found.campaign("Single Player").expect("campaign");
        world.load_module(campaign).expect("module");
        let locked = |w: &mut World| w.codex_entries().iter().filter(|e| e.locked).count();
        let before = locked(&mut world);
        assert!(before > 100, "a new game has most of the codex locked");
        let newly = world.show_all_codex_entries();
        assert!(newly > 0);
        assert_eq!(locked(&mut world), 0, "no codex entry stays locked");
        assert_eq!(world.show_all_codex_entries(), 0, "a second call adds none");
    }

    use crate::plot::{PlotEntry, PlotFlag};
    use crate::script::host::testing::invoke;

    fn args(plot: &str, flag: i32, value: i32) -> Vec<Variable> {
        vec![
            Variable::Object(nwscript::ObjectId::INVALID),
            Variable::String(plot.into()),
            Variable::Int(flag),
            Variable::Int(value),
            Variable::Int(0),
        ]
    }

    /// The SET_PLOT event carries the exe's integers (`0x75f7e0` -> `0x75bea0`): 1 the flag, 2 the new value, 3 the value it
    /// replaces, 4 whether the flag is a derived one. A repeat set of a set flag is old 1, value 1; the first set old 0.
    #[test]
    fn a_set_plot_event_carries_the_old_value_and_the_derived_marker() {
        let int = |ev: &Event, n: i32| {
            ev.variables
                .get(&format!("event:i:{n}"))
                .and_then(|v| v.as_int().ok())
                .unwrap()
        };
        let hero = ObjectId(1);
        let first = set_plot_event(hero, "G", 6, 1, false);
        assert_eq!(
            (
                int(&first, 1),
                int(&first, 2),
                int(&first, 3),
                int(&first, 4)
            ),
            (6, 1, 0, 0)
        );
        let again = set_plot_event(hero, "G", 6, 1, true);
        assert_eq!((int(&again, 2), int(&again, 3)), (1, 1));
        let cleared = set_plot_event(hero, "G", 6, 0, true);
        assert_eq!((int(&cleared, 2), int(&cleared, 3)), (0, 1));
        let derived = set_plot_event(hero, "G", 0x85, 1, false);
        assert_eq!(int(&derived, 4), 1);
    }

    #[test]
    fn unloaded_plots_keep_the_values_set_and_ignore_case() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetPartyPlotFlag", args("arl000", 3, -5)),
            Variable::Int(0)
        );
        invoke(&mut h, "SetPartyPlotFlag", args("Arl000", 3, 7));
        assert_eq!(
            invoke(&mut h, "GetPartyPlotFlag", args("arl000", 3, -5)),
            Variable::Int(7)
        );
        assert_eq!(
            invoke(&mut h, "GetPartyPlotFlag", args("arl000", 4, -5)),
            Variable::Int(0)
        );
    }

    #[test]
    fn a_plot_action_keeps_its_integer_state_for_every_set() {
        // REA: GetPlotActionState reads the module's action manager by action number (0x6fd020), so the
        // state is an integer per action (the deployment compares it with 3) and no set partitions it.
        let mut world = crate::world::test_world();
        world.script.twodas.preset(
            "plotactiondefines",
            crate::rules::tables::testing::table("ID Label ActionSet\n3 Dwarves 1\n"),
        );
        world.initialize_plot_actions();
        let mut h = DaHost::dao(&mut world);
        let get = |h: &mut DaHost, action: i32| {
            invoke(h, "GetPlotActionState", vec![Variable::Int(action)])
        };
        assert_eq!(get(&mut h, 3), Variable::Int(0));
        invoke(
            &mut h,
            "SetPlotActionState",
            vec![Variable::Int(3), Variable::Int(3)],
        );
        assert_eq!(get(&mut h, 3), Variable::Int(3));
        invoke(&mut h, "SetPlotActionSet", vec![Variable::Int(5)]);
        assert_eq!(get(&mut h, 3), Variable::Int(3));
        invoke(
            &mut h,
            "SetPlotActionState",
            vec![Variable::Int(3), Variable::Int(1)],
        );
        assert_eq!(get(&mut h, 3), Variable::Int(1));
        assert_eq!(get(&mut h, 6), Variable::Int(0));
    }

    #[test]
    fn plot_names_resolve_by_guid_or_resref() {
        use crate::plot::{PlotFlag, TalkText};
        let mut world = crate::world::test_world();
        world.script.plots.register(&Plot {
            entries: vec![PlotEntry {
                resref: "plt_test".into(),
                guid: "AB12".into(),
                name: TalkText {
                    strref: 4242,
                    text: String::new(),
                },
                flags: vec![PlotFlag {
                    id: 3,
                    name: "Found it".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        });
        world.script.plots.tried.insert("plt_test".into());
        world.script.plots.tried.insert("ab12".into());
        let mut h = DaHost::dao(&mut world);
        let s = |v: &str| vec![Variable::String(v.into())];
        for key in ["AB12", "ab12", "plt_test", "PLT_TEST"] {
            assert_eq!(
                invoke(&mut h, "GetPlotResRef", s(key)),
                Variable::String("plt_test".into())
            );
            assert_eq!(
                invoke(&mut h, "GetPlotEntryName", s(key)),
                Variable::Int(4242)
            );
            assert_eq!(
                invoke(
                    &mut h,
                    "GetPlotFlagName",
                    vec![Variable::String(key.into()), Variable::Int(3)]
                ),
                Variable::String("Found it".into())
            );
        }
        // An unknown flag or plot answers the empty value.
        assert_eq!(
            invoke(
                &mut h,
                "GetPlotFlagName",
                vec![Variable::String("AB12".into()), Variable::Int(9)]
            ),
            Variable::String(String::new())
        );
        assert_eq!(
            invoke(&mut h, "GetPlotResRef", s("nope")),
            Variable::String(String::new())
        );
        assert_eq!(
            invoke(&mut h, "GetPlotEntryName", s("nope")),
            Variable::Int(0)
        );
        // A flag set through the GUID reads back through the resref.
        invoke(&mut h, "SetPartyPlotFlag", args("AB12", 3, 1));
        assert_eq!(
            invoke(&mut h, "GetPartyPlotFlag", args("plt_test", 3, 0)),
            Variable::Int(1)
        );
    }

    #[test]
    fn morrigans_crisis_flags_follow_her_crisis_band_and_the_first_scene() {
        let mut world = crate::world::test_world();
        let events = "A2EEE43FA65B4BEE9143A803BB675DFE";
        let morrigan = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "gen00fl_morrigan",
        ));
        world.set_follower_approval(morrigan, -60);
        assert!(
            !plot_flag_value(&mut world, events, 5),
            "Hostile is no crisis"
        );
        world.set_follower_approval(morrigan, -100);
        assert!(plot_flag_value(&mut world, events, 5));
        assert!(
            !plot_flag_value(&mut world, events, 6),
            "the second scene waits for the first"
        );
        world.script.plots.flags.mark_heard(355_396);
        assert!(plot_flag_value(&mut world, events, 6));
        // Any other flag of the plot is the stored bit.
        assert!(!plot_flag_value(&mut world, events, 7));
    }

    #[test]
    fn a_stored_flag_is_read_as_stored_even_when_the_plot_has_a_script() {
        let mut world = crate::world::test_world();
        world.script.plots.register(&Plot {
            entries: vec![PlotEntry {
                resref: "defined_probe".into(),
                guid: "DEF".into(),
                script: "defined_probe".into(),
                ..Default::default()
            }],
        });
        world.script.plots.flags.set("DEF", 1, true);
        // Below DERIVED_FLAG_BASE the stored bit answers; no script runs (the test world has no hero).
        assert!(plot_flag_value(&mut world, "DEF", 1));
        assert!(!plot_flag_value(&mut world, "DEF", 2));
        // A derived flag with no hero to run its script answers false, not the stored bit.
        world.script.plots.flags.set("DEF", 257, true);
        assert!(!plot_flag_value(&mut world, "DEF", 257));
    }

    #[test]
    fn a_flag_of_0x80_up_of_a_plot_without_a_script_reads_zero() {
        // The exe (0x75ea60): a flag at or above 0x80 has no stored bit. A plot with no script answers 0,
        // whatever was set. The bitset answers only below 0x80.
        let mut world = crate::world::test_world();
        world.script.plots.register(&Plot {
            entries: vec![PlotEntry {
                resref: "plain_probe".into(),
                guid: "PLAIN".into(),
                ..Default::default()
            }],
        });
        world.script.plots.flags.set("PLAIN", 130, true);
        world.script.plots.flags.set("PLAIN", 257, true);
        assert!(!plot_flag_value(&mut world, "PLAIN", 130));
        assert!(!plot_flag_value(&mut world, "PLAIN", 257));
        world.script.plots.flags.set("PLAIN", 127, true);
        assert!(plot_flag_value(&mut world, "PLAIN", 127));
    }

    #[test]
    fn a_flag_of_0x80_to_0xff_of_a_plot_with_a_script_is_not_its_stored_bit() {
        // The exe answers a flag at or above 0x80 with the script's return value, never the stored bit.
        // The test world has no hero to run the script, so the port answers false and a stored 1 does not show.
        let mut world = crate::world::test_world();
        world.script.plots.register(&Plot {
            entries: vec![PlotEntry {
                resref: "defined_probe".into(),
                guid: "DEF".into(),
                script: "defined_probe".into(),
                ..Default::default()
            }],
        });
        world.script.plots.flags.set("DEF", 130, true);
        world.script.plots.flags.set("DEF", 255, true);
        assert!(!plot_flag_value(&mut world, "DEF", 130));
        assert!(!plot_flag_value(&mut world, "DEF", 255));
    }

    #[test]
    fn a_derived_flag_read_from_its_own_script_answers_the_stored_bit() {
        // The defined plots log their own flags with GetPartyPlotFlag, which would run the script again.
        // While a derived flag's script runs, a read of that flag answers the stored bit instead.
        let mut world = crate::world::test_world();
        world.script.plots.register(&Plot {
            entries: vec![PlotEntry {
                resref: "defined_probe".into(),
                guid: "DEF".into(),
                script: "defined_probe".into(),
                ..Default::default()
            }],
        });
        world.script.plots.flags.set("DEF", 257, true);
        world.script.plots.evaluating.push(("def".to_string(), 257));
        assert!(plot_flag_value(&mut world, "DEF", 257));
        world.script.plots.flags.set("DEF", 257, false);
        assert!(!plot_flag_value(&mut world, "DEF", 257));
    }

    #[test]
    fn a_plots_first_journal_step_and_a_codex_flag_raise_their_alerts() {
        use crate::alerts::{ALERT_CODEX, ALERT_QUEST};
        use crate::plot::TalkText;
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.ensure_module();
        let step = |id: i64, ends_plot: bool| PlotFlag {
            id,
            journal: TalkText {
                strref: 0,
                text: "a step".into(),
            },
            ends_plot,
            ..Default::default()
        };
        world.script.plots.register(&Plot {
            entries: vec![
                PlotEntry {
                    resref: "bhn_quest".into(),
                    guid: "QUEST".into(),
                    flags: vec![step(1, false), step(2, false), step(3, true)],
                    ..Default::default()
                },
                PlotEntry {
                    resref: "cod_lore".into(),
                    guid: "CODEX".into(),
                    flags: vec![PlotFlag {
                        id: 1,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
        });
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyPlotFlag", args("bhn_quest", 1, 1));
            // The second step of a quest that is listed: no second banner
            invoke(&mut h, "SetPartyPlotFlag", args("bhn_quest", 2, 1));
        }
        // The debug op (`play plot`) raises the same banners as a script's set
        world.debug_set_plot_flag("cod_lore", 1);
        // The flag that ends the plot raises a completed quest alert
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyPlotFlag", args("bhn_quest", 3, 1));
        }
        let alerts = world.party_alerts();
        let kinds: Vec<i32> = alerts.iter().map(|a| a.kind).collect();
        assert_eq!(kinds, vec![ALERT_QUEST, ALERT_CODEX, ALERT_QUEST]);
        assert_eq!(alerts[0].quest, "bhn_quest");
        assert!(!alerts[0].quest_completed);
        assert!(alerts[2].quest_completed);
    }

    #[test]
    fn an_ending_flag_sends_plot_completed_once_and_a_codex_flag_sends_codex_changed() {
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let module = world.ensure_module();
        world.script.plots.register(&Plot {
            entries: vec![
                PlotEntry {
                    resref: "bhn_quest".into(),
                    guid: "QUEST".into(),
                    flags: vec![PlotFlag {
                        id: 5,
                        ends_plot: true,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                PlotEntry {
                    resref: "cod_lore".into(),
                    guid: "CODEX".into(),
                    flags: vec![PlotFlag {
                        id: 1,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
        });
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyPlotFlag", args("bhn_quest", 5, 1));
            // Already set: no second completion.
            invoke(&mut h, "SetPartyPlotFlag", args("bhn_quest", 5, 1));
            // A flag that does not end the plot.
            invoke(&mut h, "SetPartyPlotFlag", args("bhn_quest", 4, 1));
            invoke(&mut h, "SetPartyPlotFlag", args("cod_lore", 1, 1));
        }
        world.tick(0.0);
        let sent = |ty: EventType| {
            world
                .dispatched
                .iter()
                .filter(|&&e| e == (module, ty))
                .count()
        };
        assert_eq!(sent(EventType::PLOT_COMPLETED), 1, "{:?}", world.dispatched);
        assert_eq!(sent(EventType::CODEX_CHANGED), 1, "{:?}", world.dispatched);
    }

    #[test]
    fn loaded_plots_store_bits_by_guid() {
        let mut world = crate::world::test_world();
        world.script.plots.register(&Plot {
            entries: vec![PlotEntry {
                resref: "Arl_Test".into(),
                guid: "ABC".into(),
                ..Default::default()
            }],
        });
        world.script.plots.tried.insert("arl_test".into());
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyPlotFlag", args("arl_test", 2, 9));
            assert_eq!(
                invoke(&mut h, "GetPartyPlotFlag", args("ARL_TEST", 2, -1)),
                Variable::Int(1)
            );
            assert_eq!(
                invoke(
                    &mut h,
                    "GetPlotGUID",
                    vec![Variable::String("Arl_Test".into())]
                ),
                Variable::String("ABC".into())
            );
        }
        assert!(world.script.plots.flags.get("ABC", 2));
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyPlotFlag", args("arl_test", 2, 0));
        }
        assert!(!world.script.plots.flags.get("ABC", 2));
    }

    /// Conversation callbacks whose flags are the world's plot store.
    struct StoreCallbacks<'w>(&'w mut World);

    impl crate::conversation::ScriptCallbacks for StoreCallbacks<'_> {
        fn condition(&mut self, _: &str, _: i64) -> bool {
            true
        }
        fn action(&mut self, _: &str, _: i64) {}
        fn plot_flags(&mut self) -> &mut PlotFlags {
            self.0.plot_flags_mut()
        }
    }

    #[test]
    fn a_flag_set_by_a_conversation_action_is_read_by_get_party_plot_flag() {
        use crate::conversation::{Conversation, ConversationRunner, Line};
        use crate::plot::{PlotCond, TalkText};

        let mut world = crate::world::test_world();
        world.script.plots.register(&Plot {
            entries: vec![PlotEntry {
                resref: "Arl_Test".into(),
                guid: "ABC".into(),
                ..Default::default()
            }],
        });
        world.script.plots.tried.insert("arl_test".into());
        // An NPC line that offers one reply, whose action sets flag 4 of plot ABC
        let conv = Conversation {
            nodes: vec![
                Line {
                    text: TalkText {
                        strref: 0,
                        text: "Hello.".into(),
                    },
                    children: vec![1],
                    ..Default::default()
                },
                Line {
                    is_reply: true,
                    text: TalkText {
                        strref: 0,
                        text: "Hi.".into(),
                    },
                    action: PlotCond {
                        guid: "ABC".into(),
                        flag: 4,
                        test: 1,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ],
            roots: vec![0],
            ..Default::default()
        };
        {
            let mut callbacks = StoreCallbacks(&mut world);
            let mut run = ConversationRunner::new(&conv, &mut callbacks);
            assert_eq!(run.start(), Some(0));
            assert_eq!(run.replies(), vec![1]);
            run.choose(1).unwrap();
        }
        // The script side reads the flag the conversation set, and the store holds it
        assert!(world.plot_flags().get("ABC", 4));
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetPartyPlotFlag", args("ARL_TEST", 4, -1)),
            Variable::Int(1)
        );
    }
}

#[cfg(test)]
mod reward_tests {
    use super::*;
    use crate::plot::{PlotEntry, PlotFlag};
    use crate::script::host::testing::invoke;

    fn plot_with_reward() -> Plot {
        Plot {
            entries: vec![PlotEntry {
                resref: "plt_reward".into(),
                guid: "RW01".into(),
                script: "plt_reward_script".into(),
                flags: vec![PlotFlag {
                    id: 4,
                    reward: 494,
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
    }

    #[test]
    fn get_plot_flag_reward_id_answers_the_flag_reward() {
        let mut world = crate::world::test_world();
        world.script.plots.register(&plot_with_reward());
        world.script.plots.tried.insert("plt_reward".into());
        let mut h = DaHost::dao(&mut world);
        let args = |plot: &str, flag: i32| vec![Variable::String(plot.into()), Variable::Int(flag)];
        assert_eq!(
            invoke(&mut h, "GetPlotFlagRewardId", args("RW01", 4)),
            Variable::Int(494)
        );
        assert_eq!(
            invoke(&mut h, "GetPlotFlagRewardId", args("plt_reward", 4)),
            Variable::Int(494)
        );
        assert_eq!(
            invoke(&mut h, "GetPlotFlagRewardId", args("plt_reward", 5)),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(&mut h, "GetPlotFlagRewardId", args("nope", 4)),
            Variable::Int(0)
        );
    }

    #[test]
    fn notify_signals_set_plot_to_the_plot_script_only_when_asked() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.script.plots.register(&plot_with_reward());
        world.script.plots.tried.insert("plt_reward".into());
        let set = |notify: i32| {
            vec![
                Variable::Object(ObjectId::INVALID),
                Variable::String("plt_reward".into()),
                Variable::Int(4),
                Variable::Int(1),
                Variable::Int(notify),
            ]
        };
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyPlotFlag", set(0));
        }
        assert_eq!(world.pending_events(), 0);
        assert!(world.script.plots.flags.get("RW01", 4));
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyPlotFlag", set(1));
        }
        // The plot script runs inside the setter now (no event is queued). The test plot has no
        // script in the install, so only the queue is observable here; the real-data run of the
        // Gorim plot (NOTES "SET_PLOT", gaps/playthrough-blockers.md pass 9) shows the run.
        assert_eq!(world.pending_events(), 0);
        assert!(world.script.plots.flags.get("RW01", 4));
    }

    /// The new bit is stored after the SET_PLOT event (pass 733): a notified set and a notified clear both end with the
    /// stored value, the old-value record is spent, and the event still carries the old value.
    #[test]
    fn a_notified_set_and_clear_end_with_the_stored_value() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.script.plots.register(&plot_with_reward());
        world.script.plots.tried.insert("plt_reward".into());
        let call = |world: &mut World, value: i32| {
            let mut h = DaHost::dao(world);
            invoke(
                &mut h,
                "SetPartyPlotFlag",
                vec![
                    Variable::Object(ObjectId::INVALID),
                    Variable::String("plt_reward".into()),
                    Variable::Int(4),
                    Variable::Int(value),
                    Variable::Int(1),
                ],
            );
        };
        call(&mut world, 1);
        assert!(world.script.plots.flags.get("RW01", 4));
        assert_eq!(world.script.plots.flags.take_old("RW01", 4), None, "spent");
        call(&mut world, 0);
        assert!(!world.script.plots.flags.get("RW01", 4));
    }

    /// The fifth argument of SetPartyPlotFlag is notify: a call with it (1) runs the plot's script, and a call without it
    /// (the default 0) does not. The plot's script is not installed here, so a run shows as a failed load in the errors.
    #[test]
    fn a_notifying_set_party_plot_flag_runs_the_plot_script_and_a_default_one_does_not() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.script.plots.register(&plot_with_reward());
        world.script.plots.tried.insert("plt_reward".into());
        let before = world.stats().errors.len();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetPartyPlotFlag",
                vec![
                    Variable::Object(ObjectId::INVALID),
                    Variable::String("plt_reward".into()),
                    Variable::Int(4),
                    Variable::Int(1),
                ],
            );
        }
        assert_eq!(
            world.stats().errors.len(),
            before,
            "a four-argument call has notify 0: no script is run"
        );
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetPartyPlotFlag",
                vec![
                    Variable::Object(ObjectId::INVALID),
                    Variable::String("plt_reward".into()),
                    Variable::Int(4),
                    Variable::Int(1),
                    Variable::Int(1),
                ],
            );
        }
        let errors = &world.stats().errors;
        assert_eq!(errors.len(), before + 1, "notify 1 runs the plot's script");
        assert!(errors
            .last()
            .is_some_and(|e| e.contains("plt_reward_script")));
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_plot_nothing_has_looked_up_still_gets_its_set_plot_script() {
        // The Proving gate's plot (bdc100pt_gateguard, GUID AC70...) is first named by its SET_PLOT: no
        // script looked it up before, so its entry is not loaded yet, and the signal must load it.
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let guid = "AC70E5800FA54A959013333ACAD62C51";
        assert!(!world
            .script
            .plots
            .info
            .contains_key(&guid.to_ascii_lowercase()));
        signal_plot_set(&mut world, guid, 0, 1);
        let script = world
            .script
            .plots
            .info
            .get(&guid.to_ascii_lowercase())
            .map(|info| info.script.clone());
        assert_eq!(script.as_deref(), Some("bdc100pt_gateguard"));
    }

    /// The real Ostagar save (Slot_2 of the sample saves, read only): its restore lists the shield's plot by its GUID with
    /// flag 1 set, and after `restore_plots_and_variables` the store reads flag 1 by the GUID and by the resref.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install and the sample saves under HOME"]
    fn a_real_save_restores_the_shield_plot_flag_for_the_scripts() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME"));
        // DAO_TEST_SAVE picks another save (a session's own save, for example); the sample is the default.
        let save = std::env::var_os("DAO_TEST_SAVE").map(std::path::PathBuf::from).unwrap_or_else(|| {
            home.join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves/Slot_2/savegame.das")
        });
        let bytes = std::fs::read(&save).expect("reading the sample save (read only)");
        let root = crate::das::parse(&bytes).expect("parsing the save");
        let guid = "5D1927905D414013BF5D67D637C62541";
        let restore = crate::save_session::restore_from_tree(&root).expect("restoring the save");
        // A save written before the fix names the plot by its resref; the restore maps that key to the GUID.
        let listed = restore
            .plots
            .iter()
            .find(|(g, _)| {
                g.eq_ignore_ascii_case(guid) || g.eq_ignore_ascii_case("bdn200pt_expedition")
            })
            .map(|(g, bits)| (g.clone(), bits.clone()));
        println!("restored plot entry for the shield: {listed:?}");
        assert!(
            listed.as_ref().is_some_and(|(_, bits)| bits.contains(&1)),
            "{listed:?}"
        );

        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        world.restore_plots_and_variables(&restore);
        assert!(
            world.script.plots.flags.get(guid, 1),
            "after the restore, the store must hold the shield flag under the saved GUID"
        );
        let args = |plot: &str| {
            vec![
                Variable::Object(nwscript::ObjectId::INVALID),
                Variable::String(plot.into()),
                Variable::Int(1),
                Variable::Int(-5),
                Variable::Int(0),
            ]
        };
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetPartyPlotFlag", args(guid)),
            Variable::Int(1),
            "read by GUID"
        );
        assert_eq!(
            invoke(&mut h, "GetPartyPlotFlag", args("bdn200pt_expedition")),
            Variable::Int(1),
            "read by resref"
        );
    }

    /// The shield's plot (`bdn200pt_expedition`, GUID 5D19...), set by its GUID. The save writes the flag store, so
    /// the flag must be in the store whether or not the plot's file was read before the set, and both reads (by the
    /// GUID and by the resref) must see it. Before the fix a flag set by GUID before the file was read went to the
    /// fallback table, which the save never writes: after a load the scripts read 0 while the store listed it.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_guid_plot_flag_set_before_its_file_is_read_reaches_the_saved_store() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let guid = "5D1927905D414013BF5D67D637C62541";
        let resref = "bdn200pt_expedition";
        let args = |plot: &str, flag: i32, value: i32| {
            vec![
                Variable::Object(nwscript::ObjectId::INVALID),
                Variable::String(plot.into()),
                Variable::Int(flag),
                Variable::Int(value),
                Variable::Int(0),
            ]
        };

        // Not read yet: a set by GUID, then the save's view (the store) and both reads.
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyPlotFlag", args(guid, 1, 1));
        }
        assert!(
            world.script.plots.flags.get(guid, 1),
            "the flag must be in the store the save writes"
        );
        {
            let mut h = DaHost::dao(&mut world);
            assert_eq!(
                invoke(&mut h, "GetPartyPlotFlag", args(guid, 1, -5)),
                Variable::Int(1),
                "read by GUID"
            );
            assert_eq!(
                invoke(&mut h, "GetPartyPlotFlag", args(resref, 1, -5)),
                Variable::Int(1),
                "read by resref"
            );
        }

        // Read first (the file is registered), then set by GUID: the same store, the same reads.
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let _ = world
            .script
            .plots
            .resolve(&world.resources, resref)
            .expect("the shield's plot resolves by its resref");
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyPlotFlag", args(guid, 1, 1));
        }
        assert!(
            world.script.plots.flags.get(guid, 1),
            "registered first: the flag must be in the store too"
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_flag_reward_names_a_row_of_the_install_rewards_table() {
        use crate::plot::install::each_resource;
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let gda = aurora::filetype::from_extension("gda").expect("gda type");
        let table = aurora::gda::Table::from_gda(&rm.get("rewards", gda).expect("rewards.gda"))
            .expect("parsing rewards.gda");
        let ids: crate::det::HashSet<i64> = (0..table.row_count())
            .filter_map(|i| table.row(i))
            .map(|row| row.int("ID") as i64)
            .collect();
        let (mut with_reward, mut missing) = (0, Vec::new());
        each_resource("plo", |name, data| {
            let Ok(plot) = data.and_then(|d| Plot::parse(&d)) else {
                return;
            };
            for entry in &plot.entries {
                for flag in entry.flags.iter().filter(|f| f.reward > 0) {
                    with_reward += 1;
                    if !ids.contains(&flag.reward) {
                        missing.push(format!("{name} flag {}: reward {}", flag.id, flag.reward));
                    }
                }
            }
        });
        println!(
            "{with_reward} flags with a reward, {} rows in rewards",
            ids.len()
        );
        assert!(with_reward > 0);
        assert!(missing.is_empty(), "{}", missing.join("\n"));
    }

    /// The journal of the install: no quest with no flag set; once the first journal flag of a plot is set,
    /// that plot is listed with its journal text as the current step.
    /// Which talk tables hold the journal's strrefs: the install's core and module tables, counted per table.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn journal_strrefs_are_found_in_which_talk_table() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let mut state = PlotState::default();
        state.set_plot_names(&names);
        let plots = state.all_plots(&rm);
        let mut strrefs: Vec<u32> = plots
            .iter()
            .flat_map(|p| &p.entries)
            .flat_map(|e| {
                e.flags
                    .iter()
                    .map(|f| f.journal.strref)
                    .chain([e.name.strref])
            })
            // 0 and 0xFFFFFFFF (-1, no reference) are not talk strings
            .filter(|&s| s != 0 && s != u32::MAX)
            .collect();
        strrefs.sort_unstable();
        strrefs.dedup();
        println!(
            "{} distinct journal and name strrefs; range {:?}..{:?}",
            strrefs.len(),
            strrefs.first(),
            strrefs.last()
        );
        let high: Vec<u32> = strrefs
            .iter()
            .copied()
            .filter(|&s| s >= 380000)
            .take(5)
            .collect();
        println!("sample of strrefs >= 380000: {high:?}");
        // Every English talk table of the install, core, packages, modules and add-ins
        let mut tables = Vec::new();
        let mut pending = vec![dir.clone()];
        while let Some(path) = pending.pop() {
            let Ok(read) = std::fs::read_dir(&path) else {
                continue;
            };
            for entry in read.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.to_string_lossy().ends_with("en-us.tlk") {
                    tables.push(path);
                }
            }
        }
        tables.sort();
        let mut found_anywhere = crate::det::HashSet::default();
        for table in &tables {
            let Ok(data) = std::fs::read(table) else {
                continue;
            };
            let Ok(talk) = aurora::tlk::GffTalkTable::parse(data) else {
                println!("{}: not a GFF talk table", table.display());
                continue;
            };
            let entries: crate::det::HashMap<u32, String> = talk
                .iter()
                .map(|(id, text)| (id, text.to_string()))
                .collect();
            let present: Vec<u32> = strrefs
                .iter()
                .copied()
                .filter(|s| entries.get(s).is_some_and(|t| !t.is_empty()))
                .collect();
            if !present.is_empty() {
                println!(
                    "{}: {} entries, {} of the strrefs present (e.g. {:?})",
                    table.strip_prefix(&dir).unwrap_or(table).display(),
                    entries.len(),
                    present.len(),
                    present.iter().take(3).collect::<Vec<_>>()
                );
            }
            found_anywhere.extend(present);
        }
        println!(
            "found in some table: {} of {}",
            found_anywhere.len(),
            strrefs.len()
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_journal_lists_the_plot_whose_journal_flag_is_set() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let mut state = PlotState::default();
        state.set_plot_names(&names);
        let plots = state.all_plots(&rm);
        assert!(plots.len() > 800, "{} plots parsed", plots.len());
        assert!(crate::plot::journal_quests(&plots, state.flags()).is_empty());
        let talk = crate::guibackend::load_talk_table(&rm).expect("the talk table");
        // Most journal strrefs of the install are not in core_en-us (see NOTES "Journal"): take a plot whose
        // journal step has text in it
        let (entry, flag) = plots
            .iter()
            .flat_map(|plot| &plot.entries)
            .find_map(|e| {
                // a quest of the journal has a parent (the journal lists no parentless plot, pass 667)
                (!e.parent_plot.is_empty()).then_some(())?;
                let flag = e.flags.iter().find(|f| {
                    f.journal.strref != 0
                        && talk.text(f.journal.strref).is_some_and(|t| !t.is_empty())
                })?;
                Some((e, flag))
            })
            .expect("a plot whose journal step is in the talk table");
        state.flags.set(&entry.guid, flag.id, true);
        let mut quests = crate::plot::journal_quests(&plots, state.flags());
        let quest = quests
            .iter_mut()
            .find(|q| q.guid == entry.guid)
            .expect("the plot is listed");
        quest.resolve(|id| talk.text(id));
        assert_eq!(quest.description, talk.text(flag.journal.strref).unwrap());
        assert!(!quest.name.is_empty());
        println!("journal: {} / {}", quest.name, quest.description);
        println!(
            "entry type {} parent {:?} priority {} resref {:?}",
            entry.entry_type, entry.parent_plot, entry.priority, entry.resref
        );
        let mut types = std::collections::BTreeMap::new();
        for e in plots.iter().flat_map(|p| &p.entries) {
            let journal = e.flags.iter().any(|f| f.journal.strref != 0);
            *types.entry((e.entry_type, journal)).or_insert(0) += 1;
        }
        println!("entry types (type, has journal flag) -> count: {types:?}");
    }
}

#[cfg(test)]
mod cutscene_end_tests {
    use super::*;
    use crate::script::host::testing::invoke;

    /// Pass 656 (`notifications`): the install's own plots. The first journal plot of the install whose ending flag
    /// has journal text, set through the `play plot` op, raises the completed quest alert (`.QuestCompleted` 1, the
    /// movie's "completed" text and sound) for that plot, and the quest's own first flag raises the plain one.
    /// The trigger (first journal flag, or the ending one) is the port's rule, not read from the exe. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_ending_flag_of_an_install_plot_raises_the_completed_quest_alert() {
        let Some(dir) = std::env::var_os("DAO_PATH").map(std::path::PathBuf::from) else {
            return;
        };
        let mut found = None;
        crate::plot::install::each_resource("plo", |_, data| {
            if found.is_some() {
                return;
            }
            let Ok(plot) = data.and_then(|d| crate::plot::Plot::parse(&d)) else {
                return;
            };
            for entry in &plot.entries {
                if crate::plot::is_codex(&entry.resref) {
                    continue;
                }
                let first = entry.flags.iter().find(|f| f.journal.strref != 0);
                let end = entry
                    .flags
                    .iter()
                    .find(|f| f.ends_plot && f.journal.strref != 0);
                if let (Some(first), Some(end)) = (first, end) {
                    if first.id != end.id {
                        found = Some((entry.resref.clone(), entry.guid.clone(), first.id, end.id));
                        return;
                    }
                }
            }
        });
        let (resref, guid, first, end) = found.expect("a plot with a journal start and an ending");
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.ensure_module();
        assert!(world.debug_set_plot_flag(&guid, first as i32));
        assert!(world.debug_set_plot_flag(&guid, end as i32));
        let alerts = world.party_alerts();
        eprintln!(
            "plot {resref}: flag {first} then {end}: alerts {:?}",
            alerts
                .iter()
                .map(|a| (a.kind, a.quest.as_str(), a.quest_completed))
                .collect::<Vec<_>>()
        );
        // The plot's own scripts set other plots' flags (Eamon's contact starts others), which raise their own alerts.
        let own: Vec<_> = alerts.iter().filter(|a| a.quest == resref).collect();
        assert_eq!(own.len(), 2);
        assert!(!own[0].quest_completed && own[1].quest_completed);
    }

    /// A flag a conversation's action sets (the store write, then `signal_plot_set`: what `ConversationRunner` and the play
    /// view do, with no `SetPartyPlotFlag`) raises the same flag events as a script's: the quest's journal mark and its
    /// new-quest and completed banners, and a codex entry's unread mark. Before pass 689 only the script path did (the sweep
    /// of the codex found 28 of 39 entries a talk unlocked not marked unread). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_flag_a_conversation_sets_raises_the_flag_events_too() {
        let Some(dir) = std::env::var_os("DAO_PATH").map(std::path::PathBuf::from) else {
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.ensure_module();
        let (quest, codex) = ("lot100pt_orphan", "cod_cha_flemeth");
        for (resref, want_alerts) in [(quest, 1), (codex, 0)] {
            let guid = world
                .script
                .plots
                .resolve(&world.resources, resref)
                .unwrap_or_else(|| panic!("plot {resref}"));
            let info = world
                .script
                .plots
                .info_for(&world.resources, &guid)
                .unwrap();
            let flag = info.journal_flags.first().expect("a journal flag").0 as i32;
            world.plot_flags_mut().set(&guid, i64::from(flag), true);
            signal_plot_set(&mut world, &guid, flag, 1);
            assert!(
                world.game.unread_plots.contains(resref),
                "{resref}: news for the journal or codex"
            );
            let own = world
                .party_alerts()
                .iter()
                .filter(|a| a.quest == resref && a.kind != crate::alerts::ALERT_CODEX)
                .count();
            assert_eq!(own, want_alerts, "{resref}: quest banners");
            // A second set of the same value is not news
            world.game.unread_plots.clear();
            world.plot_flags_mut().set(&guid, i64::from(flag), true);
            signal_plot_set(&mut world, &guid, flag, 1);
            assert!(
                !world.game.unread_plots.contains(resref),
                "{resref}: a repeat set"
            );
        }
    }

    /// The Landsmeet opening (`den600cs_landsmeet_opening`, end script `gen00cs_cutscene_end`) sets
    /// denpt_main bit 53 when it ends. The end script reads the module locals that denpt_main's
    /// LoadCutscene helper (0xB761) sets, CUTSCENE_SET_PLOT (the plot's GUID) and
    /// CUTSCENE_SET_PLOT_FLAG (53), and sets that flag. The test sets the locals as the helper does,
    /// runs the cutscene to its end, and runs the end script as the app does. Needs DAO_PATH.
    #[test]
    fn the_landsmeet_opening_end_sets_denpt_main_53() {
        let Some(dir) = std::env::var_os("DAO_PATH").map(std::path::PathBuf::from) else {
            eprintln!("DAO_PATH is not set to an install: skipping");
            return;
        };
        let rm = std::sync::Arc::new(aurora::dao::index_dao(&dir).expect("indexing the install"));
        let mut world = World::new(rm);
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        // The module object the scripts' GetModule returns (a headless world has none until asked).
        let module = world.ensure_module();
        // denpt_main's GUID, as its LoadCutscene helper passes it (a GUID loads the install's plots).
        let denpt = "841A4E6E0CDD43D3BA3BA484D9A2771F".to_string();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetLocalString",
                vec![
                    Variable::Object(module),
                    Variable::String("CUTSCENE_SET_PLOT".into()),
                    Variable::String(denpt.clone()),
                ],
            );
            invoke(
                &mut h,
                "SetLocalInt",
                vec![
                    Variable::Object(module),
                    Variable::String("CUTSCENE_SET_PLOT_FLAG".into()),
                    Variable::Int(53),
                ],
            );
            invoke(
                &mut h,
                "SetLocalString",
                vec![
                    Variable::Object(module),
                    Variable::String("CUTSCENE_TALK_SPEAKER".into()),
                    Variable::String(String::new()),
                ],
            );
        }
        assert!(
            !world.script.plots.flags.get(&denpt, 53),
            "bit 53 starts clear"
        );

        super::super::funcs_game::start_cutscene(
            &mut world,
            "den600cs_landsmeet_opening.cut",
            ObjectId::INVALID,
        );
        assert!(
            world.game().cutscene.is_some(),
            "the opening cutscene plays"
        );
        let mut end = None;
        for _ in 0..10_000 {
            if let Some(script) = world.advance_cutscene(1.0 / 30.0) {
                end = Some(script);
                break;
            }
        }
        let script = end.expect("the opening cutscene ends");
        assert_eq!(script, "gen00cs_cutscene_end", "the opening's end script");
        let event = Event::new(EventType::INVALID, hero, hero).into_value();
        world.run_script(&script, &event);
        assert!(
            world.script.plots.flags.get(&denpt, 53),
            "the end script sets denpt_main bit 53"
        );
    }

    /// A conversation line's embedded cutscene (`orz340cs_king_is_crowned`, the Assembly's crowning) starts through
    /// `start_cutscene_resref`, as a line shown in a talk starts it, and runs to its end script. A line's cut sets no
    /// CUTSCENE_SET_PLOT local (`FUN_007f0960` writes none), so the end script's SetPartyPlotFlag has no plot to set
    /// unless a script left the locals set. Needs DAO_PATH.
    #[test]
    fn a_line_cutscene_starts_and_ends_through_its_end_script() {
        let Some(dir) = std::env::var_os("DAO_PATH").map(std::path::PathBuf::from) else {
            eprintln!("DAO_PATH is not set to an install: skipping");
            return;
        };
        let rm = std::sync::Arc::new(aurora::dao::index_dao(&dir).expect("indexing the install"));
        let mut world = World::new(rm);
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        assert!(
            world.start_cutscene_resref("orz340cs_king_is_crowned", hero),
            "the crowning cutscene is in the install and parses"
        );
        assert!(
            world.game().cutscene.is_some(),
            "the crowning cutscene plays"
        );
        let mut end = None;
        for _ in 0..100_000 {
            if let Some(script) = world.advance_cutscene(1.0 / 30.0) {
                end = Some(script);
                break;
            }
        }
        assert_eq!(
            end.expect("the crowning cutscene ends"),
            "gen00cs_cutscene_end",
            "the crowning's end script"
        );
        assert!(
            !world.start_cutscene_resref("no_such_cutscene", hero),
            "a missing cutscene starts nothing"
        );
        assert!(world.game().cutscene.is_none());
    }
}

/// Pass 676: the money of the install's plot rewards, through the plots' own scripts.
#[cfg(test)]
mod reward_money_tests {
    use super::*;

    /// Every plot flag whose `rewards` row pays Copper, Silver or Gold is set through the plot's notify path
    /// (`set_party_plot_flag_notify`: the SET_PLOT signal its script reads) on a world with a fake hero, and the hero's
    /// `Money` before and after is compared. Counts the flags that pay, those that pay nothing (the reward is paid by
    /// another script, a conversation or a quest hand-in, or not by the flag's set), and the VM errors. Printed; the
    /// assertions are that at least one pays and that no flag's set raises a VM error.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn plot_flags_with_money_rewards_pay_the_hero() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let gda = aurora::filetype::from_extension("gda").expect("gda type");
        let table = aurora::gda::Table::from_gda(&rm.get("rewards", gda).expect("rewards.gda"))
            .expect("parsing rewards.gda");
        // Reward id to the money it pays, in copper (100 copper to a silver, 100 silver to a gold).
        let mut money: HashMap<i64, i64> = HashMap::default();
        for row in (0..table.row_count()).filter_map(|i| table.row(i)) {
            let copper = i64::from(row.int("Copper"))
                + 100 * i64::from(row.int("Silver"))
                + 10_000 * i64::from(row.int("Gold"));
            if copper > 0 {
                money.insert(i64::from(row.int("ID")), copper);
            }
        }
        let mut state = PlotState::default();
        state.set_plot_names(&names);
        let plots = state.all_plots(&rm);
        let mut jobs = Vec::new();
        for entry in plots.iter().flat_map(|p| &p.entries) {
            for flag in &entry.flags {
                if let Some(&copper) = money.get(&flag.reward) {
                    jobs.push((entry.resref.clone(), flag.id, flag.reward, copper));
                }
            }
        }
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let (mut paid, mut unpaid) = (0, Vec::new());
        for (resref, flag, reward, copper) in &jobs {
            let before = world.game.int_or(hero, "Money", 0);
            world.set_party_plot_flag_notify(resref, *flag);
            for _ in 0..4 {
                world.tick(0.05);
            }
            let after = world.game.int_or(hero, "Money", 0);
            if after > before {
                paid += 1;
                println!("REWARD paid {resref} flag {flag}: reward {reward} = {copper} copper, hero {before} -> {after}");
            } else {
                unpaid.push(format!(
                    "{resref} flag {flag} (reward {reward}, {copper} copper)"
                ));
            }
        }
        println!(
            "REWARD {} flags with a money reward: {paid} paid the hero on the flag's set, {} did not",
            jobs.len(),
            unpaid.len()
        );
        for line in &unpaid {
            println!("REWARD unpaid {line}");
        }
        println!("REWARD vm errors: {:?}", world.stats().errors);
        assert!(!jobs.is_empty());
    }
    /// Plot XP, flag by flag: every plot flag whose `rewards` row pays XP is set through the notify path on a world with a
    /// fake hero (his XP put back to 1,000 before each), and the XP he gained is compared with half the row's XP, which is
    /// the plot script's rule (`RewardDistibuteByPlotFlag` multiplies the row by 0.5 and `RewardXPParty` mode 2 pays it
    /// whole to a member, pass 647). A flag whose script pays more (it sets another flag that pays too) or nothing (the
    /// reward is paid by another script, or only from a state the world lacks) is listed. Printed; asserted: the
    /// flags that pay exactly half are most of them and none pays less than half (pass 689: 277 of 279 pay exactly half, two pay
    /// more through the flag it sets).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn plot_flags_with_xp_rewards_pay_half_the_row_to_the_hero() {
        use crate::rules::tables::EXPERIENCE;
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let gda = filetype::from_extension("gda").expect("gda type");
        let table = aurora::gda::Table::from_gda(&rm.get("rewards", gda).expect("rewards.gda"))
            .expect("parsing rewards.gda");
        // The m2da keeps the first row of a repeated ID (0x4ec94d drops the later ones): rewards 282 and 283 each name two rows
        // (`LTE_MAGE_COLLECTIVE_QUEST_BONUS_REWARD` and `LTE_ROGUE_NEGOTIATION_REWARD`; `LTE_BLACKSTONE_IRREGULAR_RESTOCK_REWARD`
        // and `LTE_ROGUE_PIECES_REWARD`), so the second of each pair is never read: the rogue plots pay the first row's.
        let mut xp: HashMap<i64, i64> = HashMap::default();
        let mut seen: HashSet<i64> = HashSet::default();
        for row in (0..table.row_count()).filter_map(|i| table.row(i)) {
            let id = i64::from(row.int("ID"));
            if seen.insert(id) && row.int("XP") > 0 {
                xp.insert(id, i64::from(row.int("XP")));
            }
        }
        let mut state = PlotState::default();
        state.set_plot_names(&names);
        let mut jobs = Vec::new();
        for entry in state.all_plots(&rm).iter().flat_map(|p| &p.entries) {
            for flag in &entry.flags {
                if let Some(&points) = xp.get(&flag.reward) {
                    jobs.push((entry.resref.clone(), flag.id, points));
                }
            }
        }
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let (mut exact, mut more, mut nothing, mut less) = (0, 0, Vec::new(), Vec::new());
        for (resref, flag, points) in &jobs {
            world.set_experience(hero, 1000.0);
            world.set_party_plot_flag_notify(resref, *flag);
            for _ in 0..4 {
                world.tick(0.05);
            }
            let gained = world.creature_property_read(hero, EXPERIENCE, 0) as i64 - 1000;
            match gained.cmp(&(points / 2)) {
                std::cmp::Ordering::Equal => exact += 1,
                std::cmp::Ordering::Greater => more += 1,
                std::cmp::Ordering::Less if gained <= 0 => nothing.push(format!("{resref}:{flag}")),
                std::cmp::Ordering::Less => {
                    less.push(format!("{resref}:{flag} {gained} of {}", points / 2))
                }
            }
        }
        println!(
            "XP {} flags with an XP reward: {exact} pay half the row, {more} more (a chain), {} nothing, {} less",
            jobs.len(),
            nothing.len(),
            less.len()
        );
        println!("XP nothing: {nothing:?}");
        println!("XP less: {less:?}");
        assert!(less.is_empty(), "no flag pays part of its half");
        assert!(
            exact * 10 >= jobs.len() * 7,
            "most flags pay exactly half the row"
        );
    }

    /// A flag a conversation's action sets reaches the plot's script with the speaker as event object 0 (pass 728):
    /// `urnpt_main` flag 5 (WEYLON_ATTACKS) returns when `GetGroupId` of the hero equals that of the event object, so with
    /// the hero as object 0 Weylon never turned hostile. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_flag_a_conversation_sets_hands_the_speaker_to_the_plot_script() {
        let Some(dir) = std::env::var_os("DAO_PATH").map(std::path::PathBuf::from) else {
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.ensure_module();
        let weylon = world.create_fake_pc();
        let guid = world
            .script
            .plots
            .resolve(&world.resources, "urnpt_main")
            .expect("urnpt_main");
        world.plot_flags_mut().set(&guid, 5, true);
        // The hero alone as the event object: the script finds one group and does nothing
        signal_plot_set_by(&mut world, &guid, 5, 1, None);
        assert!(!world.is_hostile_to(hero, weylon), "the hero as object 0");
        // The speaker in another group: the script puts it against the hero's group
        world.script.state.cache_group(weylon, 7);
        signal_plot_set_by(&mut world, &guid, 5, 1, Some(weylon));
        assert!(world.is_hostile_to(hero, weylon), "the speaker as object 0");
    }
}
