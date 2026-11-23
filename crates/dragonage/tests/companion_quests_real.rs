//! Companion personal quests from their triggers (pass 678): for each base-game companion, the quest plots, the
//! resources that name each plot (the writers), and the companion's own dialogue driven through the engine's path
//! (`ConversationRunner` with the world's scripts for the conditions and actions) from a copy of a real save with the
//! companion in the party. The table it prints per companion: the plot flags that were set before, those the talks
//! set, and the first quest flag that stays clear.
//!
//! Ignored: needs `DAO_PATH` and the real saves (`DAO_SAVES`, default the sample folder in the cache; point it at a
//! COPY). Env: `SLOT` (default 5), `WHO` (comma list of companion names, default all seven), `RUNS` (talks per
//! companion, default 60), `APPROVAL` (the companion's approval before the talks, default keep).
//! Run: `DAO_PATH=... DAO_SAVES=<copy> cargo test -p dragonage --release --test companion_quests_real -- --ignored
//! --nocapture`.

use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use aurora::filetype;
use dragonage::area::load_area;
use dragonage::campaign::Campaign;
use dragonage::conversation::{ConversationRunner, ScriptCallbacks};
use dragonage::das;
use dragonage::events::{Event, EventType};
use dragonage::plot::{Plot, PlotFlags};
use dragonage::save_session::restore_from_tree;
use dragonage::world::World;
use nwscript::ObjectId;

/// The base-game companions (Shale is DLC) and the steps of their personal quest, in the order the plot's journal
/// flags run (the flags the plots mark `ends_plot` are the quest's ends): `(plot, flag)`. Read off the plot files
/// (flag names, `ends_plot` and reward marks) and the dialogues that write them.
const QUESTS: &[(&str, &[(&str, i64)])] = &[
    // Goldanna: TOLD_TRUTH, WANTS_TO_FIND_GOLDANNA, CALMED_DOWN, TOLD_HARDEN, MADE_PROMISE, GAVE_MONEY, LEAVE_HOUSE (end)
    (
        "alistair",
        &[
            ("genpt_alistair_main", 1),
            ("genpt_alistair_main", 16),
            ("genpt_alistair_main", 2),
            ("genpt_alistair_main", 3),
            ("genpt_alistair_main", 10),
            ("genpt_alistair_main", 11),
            ("genpt_alistair_main", 12),
        ],
    ),
    // The nug, then Marjolaine: WANTS_NUG, HAS_NUG, PC_GIVEN_NUG, KID_GOT_NUG, SEARCHING, CONFRONTED, KILLED or SPARED (ends)
    (
        "leliana",
        &[
            ("genpt_leliana_main", 5),
            ("genpt_leliana_main", 2),
            ("genpt_leliana_main", 38),
            ("genpt_leliana_main", 3),
            ("genpt_leliana_main", 6),
            ("genpt_leliana_main", 9),
            ("genpt_leliana_main", 10),
            ("genpt_leliana_main", 31),
        ],
    ),
    // The grimoire (given, waiting to talk, real one given or kept: ends) and Flemeth (active, completed)
    (
        "morrigan",
        &[
            ("genpt_morrigan_main", 0),
            ("genpt_morrigan_main", 4),
            ("genpt_morrigan_main", 1),
            ("genpt_morrigan_main", 12),
            ("genpt_morrigan_main", 6),
            ("genpt_morrigan_main", 7),
        ],
    ),
    // The sword: active, accepted, retrieved, back (end) or refused (end)
    (
        "sten",
        &[
            ("genpt_sten_main", 0),
            ("genpt_sten_main", 9),
            ("genpt_sten_main", 15),
            ("genpt_sten_main", 13),
            ("genpt_sten_main", 10),
        ],
    ),
    // Aneirin: heard about, alive, talked to (end)
    (
        "wynne",
        &[
            ("genpt_wynne_main", 7),
            ("genpt_wynne_main", 11),
            ("genpt_wynne_main", 14),
            ("genpt_wynne_main", 3),
        ],
    ),
    // Felsi: mentioned, met, told the story, quest failed; the mojo (back or none: ends)
    (
        "oghren",
        &[
            ("genpt_oghren_main", 17),
            ("genpt_oghren_main", 58),
            ("genpt_oghren_main", 56),
            ("genpt_oghren_main", 43),
            ("genpt_oghren_main", 45),
            ("genpt_oghren_main", 44),
            ("genpt_oghren_main", 1),
            ("genpt_oghren_main", 3),
        ],
    ),
    // The Crows: the six talks, the woman he asks help for, Taliesen
    (
        "zevran",
        &[
            ("genpt_zevran_main", 1),
            ("genpt_zevran_main", 2),
            ("genpt_zevran_main", 3),
            ("genpt_zevran_main", 4),
            ("genpt_zevran_main", 5),
            ("genpt_zevran_main", 28),
            ("genpt_zevran_main", 21),
            ("genpt_zevran_main", 15),
        ],
    ),
    // The Denerim child and the docks letter
    (
        "dog",
        &[
            ("genpt_dog_main", 9),
            ("genpt_dog_main", 15),
            ("genpt_dog_main", 7),
            ("genpt_dog_main", 8),
        ],
    ),
];

fn saves_dir() -> PathBuf {
    std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").expect("HOME");
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        })
}

fn list(var: &str, default: &str) -> Vec<String> {
    std::env::var(var)
        .unwrap_or_else(|_| default.into())
        .split(',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// The world's scripts for a conversation (the play view's `Scripts`): the speaker's DIALOGUE event with the hero as
/// the triggerer.
struct Scripts<'w> {
    world: &'w mut World,
    npc: ObjectId,
    hero: ObjectId,
}

impl Scripts<'_> {
    fn run(&mut self, script: &str) -> bool {
        let event = Event::new(EventType::DIALOGUE, self.hero, self.npc).into_value();
        self.world.run_script(script, &event)
    }
}

impl ScriptCallbacks for Scripts<'_> {
    fn condition(&mut self, script: &str, _param: i64) -> bool {
        self.run(script)
    }
    fn action(&mut self, script: &str, _param: i64) {
        self.run(script);
    }
    fn plot_flags(&mut self) -> &mut PlotFlags {
        self.world.plot_flags_mut()
    }
    fn plot_flag(&mut self, guid: &str, flag: i64) -> bool {
        dragonage::script::funcs_plot::plot_flag_value(self.world, guid, flag)
    }
    fn plot_set(&mut self, guid: &str, flag: i64, value: bool) {
        dragonage::script::funcs_plot::signal_plot_set(self.world, guid, flag as i32, value as i32);
    }
    fn set_active(&mut self, tag: &str, active: bool) {
        let ids = self.world.objects_with_tag(tag).to_vec();
        for id in ids {
            if let Some(object) = self.world.object_mut(id) {
                object.active = active;
            }
        }
    }
}

type Conv = dragonage::conversation::Conversation;
/// A plot flag a line's condition wants: (plot GUID, flag, value).
type Need = (String, i64, bool);

/// What a directed talk toward a line came to.
enum Outcome {
    /// The line was entered (its action ran).
    Reached,
    /// No root passes: the conversation does not start.
    NoRoot,
    /// The talk stopped short of the line: `at` is the last line entered, `why` says what keeps the way on shut (a
    /// condition that fails, a once-only line already heard, or another line winning), `needs` are the plot flags
    /// the failing conditions want.
    Stuck { why: String, needs: Vec<Need> },
}

/// The edge distance of every line to `target` through `children`, ignoring conditions (None: no way there).
fn distances(conv: &Conv, target: usize) -> Vec<Option<u32>> {
    let mut parents = vec![Vec::new(); conv.nodes.len()];
    for (i, n) in conv.nodes.iter().enumerate() {
        for &c in &n.children {
            parents[c].push(i);
        }
    }
    let mut dist = vec![None; conv.nodes.len()];
    dist[target] = Some(0);
    let mut queue = std::collections::VecDeque::from([target]);
    while let Some(n) = queue.pop_front() {
        for &p in &parents[n] {
            if dist[p].is_none() {
                dist[p] = dist[n].map(|d| d + 1);
                queue.push_back(p);
            }
        }
    }
    dist
}

struct Ctx<'a> {
    world: World,
    hero: ObjectId,
    /// The companion's own conversation, which the companion speaks (the others the hero does).
    own: (String, ObjectId),
    /// Every dialogue line whose action sets a flag: (lowercase GUID, flag) to (dialogue, line).
    writers: std::collections::HashMap<(String, i64), Vec<(String, usize)>>,
    flag_name: &'a dyn Fn(&str, i64) -> String,
    /// The plot's settable flag ids by lowercase GUID (the events plots: setting a flag runs the plot's script).
    plot_flags: std::collections::HashMap<String, Vec<i64>>,
    /// Steps taken, printed with the step they served.
    log: Vec<String>,
}

impl Ctx<'_> {
    fn on(&mut self, guid: &str, flag: i64) -> bool {
        dragonage::script::funcs_plot::plot_flag_value(&mut self.world, guid, flag)
    }

    /// Why `line` is not offered now: its condition flag, script or once-only rule, as the runner tests them.
    fn why_blocked(&mut self, conv: &Conv, line: usize) -> (String, Vec<Need>) {
        let n = &conv.nodes[line];
        let (mut why, mut needs) = (Vec::new(), Vec::new());
        if let Some((guid, flag, want)) = n.cond.flag_use() {
            if self.on(guid, flag) != want {
                why.push(format!("{} must be {want}", (self.flag_name)(guid, flag)));
                needs.push((guid.to_string(), flag, want));
            }
        }
        if !n.cond.script.is_empty() {
            // Run the condition as the runner does: a failing script is what blocks the line
            let mut cb = Scripts {
                world: &mut self.world,
                npc: self.own.1,
                hero: self.hero,
            };
            if !cb.condition(&n.cond.script, n.cond.param) {
                why.push(format!("script {} false", n.cond.script));
            }
        }
        match n.visibility {
            1 if self.world.plot_flags().is_shown(line) => {
                why.push("said once per talk already".into())
            }
            2 if self.world.plot_flags().is_heard(n.text.strref) => {
                why.push(format!("once-only line {} heard", n.text.strref))
            }
            _ => {}
        }
        (format!("line {line}: {}", why.join(" + ")), needs)
    }

    /// One talk toward `target`: from the first root that passes, at each reply the one nearest the target. The
    /// conversation ends when the target is entered or no way on is offered.
    fn directed(&mut self, name: &str, target: usize) -> Outcome {
        let conv = self.world.conversation(name).expect("conversation");
        let npc = if name == self.own.0 {
            self.own.1
        } else {
            self.hero
        };
        let hero = self.hero;
        let dist = distances(&conv, target);
        let (outcome, at) = {
            let mut callbacks = Scripts {
                world: &mut self.world,
                npc,
                hero,
            };
            let mut runner = ConversationRunner::new(&conv, &mut callbacks);
            let Some(root) = runner.start() else {
                runner.end();
                return Outcome::NoRoot;
            };
            let mut at = root;
            let mut outcome = None;
            for _ in 0..400 {
                if runner.spoken().contains(&target) {
                    outcome = Some(Outcome::Reached);
                    break;
                }
                at = runner.current().unwrap_or(at);
                if dist[at].is_none() {
                    // The engine took a line that leads away (the first line that passes wins)
                    outcome = Some(Outcome::Stuck {
                        why: format!("root {root} won, it leads away"),
                        needs: Vec::new(),
                    });
                    break;
                }
                let pick = runner
                    .replies()
                    .into_iter()
                    .filter(|&r| dist[r].is_some())
                    .min_by_key(|&r| dist[r]);
                let Some(pick) = pick else {
                    outcome = Some(Outcome::Stuck {
                        why: String::new(),
                        needs: Vec::new(),
                    });
                    break;
                };
                if runner.choose(pick).is_err() || runner.is_ended() {
                    break;
                }
            }
            let outcome = outcome.unwrap_or(Outcome::Stuck {
                why: "ended".into(),
                needs: Vec::new(),
            });
            runner.end();
            (outcome, at)
        };
        let Outcome::Stuck { why, .. } = &outcome else {
            return outcome;
        };
        // What keeps the way shut: the roots toward the target that lost the start, or the children not offered
        let lines: Vec<usize> = if why.starts_with("root ") {
            conv.roots
                .iter()
                .copied()
                .filter(|&r| dist[r].is_some() && !conv.nodes[r].is_reply)
                .collect()
        } else if why.is_empty() {
            conv.nodes[at]
                .children
                .iter()
                .copied()
                .filter(|&c| dist[c].is_some())
                .collect()
        } else {
            return outcome;
        };
        let (mut texts, mut needs) = (Vec::new(), Vec::new());
        for line in lines {
            let (t, n) = self.why_blocked(&conv, line);
            texts.push(t);
            needs.extend(n);
        }
        let head = if why.is_empty() {
            format!("after line {at}")
        } else {
            why.clone()
        };
        Outcome::Stuck {
            why: format!("{head}: [{}]", texts.join(" | ")),
            needs,
        }
    }

    /// Run the conversations the world has queued (a script's `BeginConversation`) taking the first reply each time.
    fn run_requested(&mut self) -> Vec<String> {
        let mut ran = Vec::new();
        for _ in 0..8 {
            let requests = self.world.take_conversations();
            if requests.is_empty() {
                break;
            }
            for r in requests {
                let Some(conv) = self.world.conversation(&r.resref) else {
                    continue;
                };
                let mut cb = Scripts {
                    world: &mut self.world,
                    npc: r.speaker,
                    hero: self.hero,
                };
                let mut runner = ConversationRunner::new(&conv, &mut cb);
                if runner.start().is_some() {
                    for _ in 0..400 {
                        let Some(&first) = runner.replies().first() else {
                            break;
                        };
                        if runner.choose(first).is_err() || runner.is_ended() {
                            break;
                        }
                    }
                }
                runner.end();
                ran.push(r.resref);
            }
        }
        ran
    }

    /// Have the whole talk `name` once, taking the first reply each time: the line that won the start is spent (a
    /// once-only line is heard, its action ran), and the next start can pass to a later root, as a player talking to
    /// the companion again.
    fn burn(&mut self, name: &str) -> Vec<usize> {
        let mut entered = Vec::new();
        let Some(conv) = self.world.conversation(name) else {
            return entered;
        };
        let npc = if name == self.own.0 {
            self.own.1
        } else {
            self.hero
        };
        let mut cb = Scripts {
            world: &mut self.world,
            npc,
            hero: self.hero,
        };
        let mut runner = ConversationRunner::new(&conv, &mut cb);
        if runner.start().is_some() {
            entered.extend_from_slice(runner.spoken());
            for _ in 0..400 {
                let Some(&first) = runner.replies().first() else {
                    break;
                };
                if runner.choose(first).is_err() || runner.is_ended() {
                    break;
                }
                entered.extend_from_slice(runner.spoken());
            }
        }
        runner.end();
        entered
    }

    /// Set the other flags of `guid`'s plot one by one with notify (the plot's script sees SET_PLOT, as the game's
    /// writers set them) until `flag` is set: a plot of events switches its ON flag from its script. Conversations the
    /// script queues are played. A flag that did not help is cleared again.
    fn fire_siblings(&mut self, guid: &str, flag: i64) -> bool {
        let ids = self
            .plot_flags
            .get(&guid.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default();
        for id in ids {
            if id == flag
                || id >= dragonage::script::funcs_plot::DERIVED_FLAG_BASE
                || self.on(guid, id)
            {
                continue;
            }
            self.world.debug_set_plot_flag(guid, id as i32);
            let ran = self.run_requested();
            if self.on(guid, flag) {
                self.log.push(format!(
                    "{} set by the plot's script when {} is set (conversations {ran:?})",
                    (self.flag_name)(guid, flag),
                    (self.flag_name)(guid, id)
                ));
                return true;
            }
            self.world.debug_clear_plot_flag(guid, id as i32);
        }
        false
    }

    /// Get `guid:flag` set through the dialogues that write it, first getting the flags their way is gated on (up to
    /// `depth` levels down). A flag derived by a plot script (index 0x80 and up) has no writer.
    fn achieve(&mut self, guid: &str, flag: i64, depth: u32) -> bool {
        if self.on(guid, flag) {
            return true;
        }
        let nm = (self.flag_name)(guid, flag);
        if flag >= dragonage::script::funcs_plot::DERIVED_FLAG_BASE {
            self.log
                .push(format!("{nm} is derived by the plot's script"));
            return false;
        }
        let writers = self
            .writers
            .get(&(guid.to_ascii_lowercase(), flag))
            .cloned()
            .unwrap_or_default();
        if writers.is_empty() {
            if self.fire_siblings(guid, flag) {
                return true;
            }
            self.log.push(format!(
                "{nm}: no dialogue line writes it, no sibling flag sets it"
            ));
            return false;
        }
        for (name, line) in writers.iter().take(6) {
            let mut burns = 0;
            for _try in 0..20 {
                match self.directed(name, *line) {
                    Outcome::Reached | Outcome::Stuck { .. } if self.on(guid, flag) => {
                        self.log.push(format!("{nm} set by {name}#{line}"));
                        return true;
                    }
                    // Another root won the start: that talk is had first (it is spent), then the way is tried again
                    Outcome::Stuck { why, .. } if why.starts_with("root ") && burns < 14 => {
                        burns += 1;
                        self.burn(name);
                    }
                    Outcome::Stuck { why, needs } if depth > 0 => {
                        let mut progress = false;
                        for (g, f, want) in needs {
                            if want && !self.on(&g, f) && self.achieve(&g, f, depth - 1) {
                                progress = true;
                            }
                        }
                        if !progress {
                            self.log.push(format!("{nm} via {name}#{line}: {why}"));
                            break;
                        }
                    }
                    Outcome::Stuck { why, .. } => {
                        self.log.push(format!("{nm} via {name}#{line}: {why}"));
                        break;
                    }
                    Outcome::NoRoot => {
                        self.log
                            .push(format!("{nm} via {name}#{line}: no root passes"));
                        break;
                    }
                    Outcome::Reached => {
                        self.log
                            .push(format!("{nm} via {name}#{line}: entered, flag still clear"));
                        break;
                    }
                }
            }
        }
        false
    }
}

/// The install, its plots and the world of a save slot (`SLOT`, default 12), with the hero in it.
struct Setup {
    plots: Vec<Plot>,
    names: Vec<(String, u16)>,
    world: World,
    hero: ObjectId,
    area: String,
    rm: Arc<aurora::resman::ResMan>,
}

fn setup(default_slot: &str) -> Setup {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let plo = filetype::from_extension("plo").expect("the plo type");
    let plots: Vec<Plot> = names
        .iter()
        .filter(|(_, ty)| *ty == plo)
        .filter_map(|(name, _)| rm.get(name, plo).ok().and_then(|d| Plot::parse(&d).ok()))
        .collect();
    let slot = std::env::var("SLOT").unwrap_or_else(|_| default_slot.into());
    let bytes = std::fs::read(
        saves_dir()
            .join(format!("Slot_{slot}"))
            .join("savegame.das"),
    )
    .expect("read the save");
    let root = das::parse(&bytes).expect("parse the save");
    let restore = restore_from_tree(&root).expect("restore");
    let mut world = World::new(Arc::clone(&rm));
    world.set_resource_names(&names);
    world.set_perception(false);
    let pc = world.create_fake_pc();
    world.enter_module_from_save(pc);
    world.restore_plots_and_variables(&restore);
    let node = campaign.area_node(&restore.area).expect("the area node");
    let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
    world.enter_area(&area).expect("enter the area");
    world
        .apply_restore(pc, &restore)
        .expect("apply the restore");
    let hero = world.hero().expect("hero");
    // CAMP=1: the party is in its camp (the plains camp, its script `cam000ar_all_camps` runs on the area's load);
    // GOTO=<area>: the party is in that area instead (e.g. Eamon's estate, den211ar_arl_eamon_estate_1)
    let goto = std::env::var("GOTO").ok().or_else(|| {
        std::env::var("CAMP")
            .ok()
            .map(|_| "cam100ar_camp_plains".into())
    });
    if let Some(goto) = goto {
        let campaigns = dragonage::campaigns::Campaigns::discover(&game);
        let node = campaigns
            .playable
            .first()
            .expect("a campaign")
            .areas()
            .into_iter()
            .find(|n| n.area.eq_ignore_ascii_case(&goto))
            .expect("the area is in the campaign");
        let data =
            load_area(world.resources(), &node.area, &node.environment).expect("the camp area");
        world.enter_area(&data).expect("enter the camp");
        for _ in 0..30 {
            world.tick(0.1);
        }
        assert!(
            world.in_camp() == goto.starts_with("cam"),
            "the camp script runs in a camp only"
        );
    }
    Setup {
        plots,
        names,
        world,
        hero,
        area: restore.area.clone(),
        rm,
    }
}

fn guid_in(plots: &[Plot], resref: &str) -> String {
    plots
        .iter()
        .flat_map(|p| p.entries.iter())
        .find(|e| e.resref.eq_ignore_ascii_case(resref))
        .unwrap_or_else(|| panic!("plot {resref}"))
        .guid
        .clone()
}

fn flag_name_in(plots: &[Plot], guid: &str, id: i64) -> String {
    plots
        .iter()
        .flat_map(|p| p.entries.iter())
        .filter(|e| e.guid.eq_ignore_ascii_case(guid))
        .find_map(|e| e.flags.iter().find(|f| f.id == id))
        .map_or_else(|| format!("{guid}:{id}"), |f| f.name.clone())
}

/// Every dialogue line of the install whose action sets a flag: (lowercase GUID, flag) to (dialogue, line).
fn dialogue_writers(
    world: &mut World,
    names: &[(String, u16)],
) -> std::collections::HashMap<(String, i64), Vec<(String, usize)>> {
    let dlg = filetype::from_extension("dlg").expect("dlg");
    let mut writers: std::collections::HashMap<(String, i64), Vec<(String, usize)>> =
        Default::default();
    let mut dlg_names: Vec<String> = names
        .iter()
        .filter(|(_, ty)| *ty == dlg)
        .map(|(n, _)| n.clone())
        .collect();
    dlg_names.sort();
    for name in &dlg_names {
        let Some(conv) = world.conversation(name) else {
            continue;
        };
        for (i, line) in conv.nodes.iter().enumerate() {
            if let Some((guid, flag, true)) = line.action.flag_use() {
                writers
                    .entry((guid.to_ascii_lowercase(), flag))
                    .or_default()
                    .push((name.clone(), i));
            }
        }
    }
    writers
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_companion_quests_from_their_triggers() {
    let Setup {
        plots,
        names,
        mut world,
        hero,
        area,
        ..
    } = setup("12");
    let guid_of = |resref: &str| guid_in(&plots, resref);
    let flag_name = |guid: &str, id: i64| flag_name_in(&plots, guid, id);
    eprintln!("QUEST slot area {area}");
    let writers = dialogue_writers(&mut world, &names);
    let keep = std::env::var("KEEP").is_ok();
    let depth: u32 = std::env::var("DEPTH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let mut ctx = Ctx {
        world,
        hero,
        own: (String::new(), hero),
        writers,
        flag_name: &flag_name,
        plot_flags: plots
            .iter()
            .flat_map(|p| p.entries.iter())
            .map(|e| {
                (
                    e.guid.to_ascii_lowercase(),
                    e.flags.iter().map(|f| f.id).collect(),
                )
            })
            .collect(),
        log: Vec::new(),
    };
    for who in list(
        "WHO",
        "alistair,leliana,morrigan,sten,wynne,oghren,zevran,dog",
    ) {
        let (_, steps) = QUESTS.iter().find(|(n, _)| *n == who).expect("companion");
        // ONLY (comma list of flag ids): drive just those steps (the others stay as the save has them)
        let only = list("ONLY", "");
        let steps: Vec<(String, i64, String)> = steps
            .iter()
            .filter(|(_, f)| only.is_empty() || only.iter().any(|o| *o == f.to_string()))
            .map(|(p, f)| (guid_of(p), *f, p.to_string()))
            .collect();
        let tag = format!("gen00fl_{who}");
        let Some(&npc) = ctx.world.objects_with_tag(&tag).first() else {
            eprintln!("QUEST {who}: no creature {tag} in the save's world");
            continue;
        };
        let own = ctx
            .world
            .object(npc)
            .map(|o| o.conversation.clone())
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| format!("{who}_main"));
        ctx.own = (own.clone(), npc);
        if let Some(a) = std::env::var("APPROVAL").ok().and_then(|v| v.parse().ok()) {
            ctx.world.set_follower_approval(npc, a);
        }
        // JOIN: the companion is in the party (a derived flag reads that)
        if std::env::var("JOIN").is_ok() {
            ctx.world.join_party(npc);
            if let Some((_, in_party)) = dragonage::party::companion_camp_flags(&tag) {
                ctx.world
                    .debug_set_plot_flag(&guid_of("gen00pt_party"), in_party as i32);
                let _ = ctx.run_requested();
            }
        }
        // PRESET (comma list of `plot:flag`): flags the walk to this point sets, set with notify (the plot's script sees them)
        for item in list("PRESET", "") {
            if let Some((plot, flag)) = item.split_once(':') {
                ctx.world
                    .debug_set_plot_flag(&guid_of(plot), flag.parse().expect("flag"));
                let _ = ctx.run_requested();
                let on = ctx.on(&guid_of(plot), flag.parse().unwrap());
                let conv = ctx.world.conversation(&own).expect("own conversation");
                let blocked = ctx.why_blocked(&conv, 28).0;
                eprintln!("QUEST {who}: preset {item} reads {on}; {blocked}");
            }
        }
        // The state before the quest: its step flags clear and the once-only lines of the dialogues that write
        // them unheard, unless KEEP is set
        if !keep {
            for (guid, flag, _) in &steps {
                ctx.world.plot_flags_mut().set(guid, *flag, false);
                for (name, _) in ctx
                    .writers
                    .get(&(guid.to_ascii_lowercase(), *flag))
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .chain(std::iter::once(&(own.clone(), 0)))
                {
                    let conv = ctx.world.conversation(name).expect("conversation");
                    for line in conv.nodes.iter().filter(|l| l.visibility == 2) {
                        ctx.world.plot_flags_mut().forget_heard(line.text.strref);
                    }
                }
            }
        }
        let errors_before = ctx.world.stats().errors.len();
        // A step reached may switch on an earlier one (the plot's script sets it when the later flag is set), so the
        // steps are tried again while one more is set
        let mut results: Vec<(String, i64, bool, bool, String)> = Vec::new();
        for pass in 0..4 {
            let mut progress = false;
            for (i, (guid, flag, plot)) in steps.iter().enumerate() {
                if pass > 0 && results[i].3 {
                    continue;
                }
                ctx.log.clear();
                let was = if pass == 0 {
                    ctx.on(guid, *flag)
                } else {
                    results[i].2
                };
                ctx.achieve(guid, *flag, depth);
                let ok = ctx.on(guid, *flag);
                progress |= ok && (pass == 0 || !results[i].3);
                let row = (plot.clone(), *flag, was, ok, ctx.log.join(" ; "));
                if pass == 0 {
                    results.push(row);
                } else {
                    results[i] = row;
                }
            }
            if !progress {
                break;
            }
        }
        let errors = ctx.world.stats().errors.len() - errors_before;
        eprintln!("QUEST {who}: own dialogue {own}, VM errors {errors}");
        for (plot, flag, was, ok, log) in results {
            let guid = guid_of(&plot);
            eprintln!(
                "QUEST {who}: {plot}:{flag} {} {}{log}",
                flag_name(&guid, flag),
                if was {
                    "set before. ".to_string()
                } else if ok {
                    "REACHED: ".to_string()
                } else {
                    "NOT reached: ".to_string()
                }
            );
        }
    }
    assert!(
        ctx.world.stats().errors.is_empty(),
        "{:?}",
        ctx.world.stats().errors
    );
}

/// The resources of the install (scripts and dialogues) that name a plot by its GUID: `PLOTS` (comma list of plot
/// resrefs). The writers and readers of the plot's flags are among them.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn the_resources_that_name_a_plot() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let plo = filetype::from_extension("plo").expect("the plo type");
    let ncs = filetype::from_extension("ncs").expect("ncs");
    let dlg = filetype::from_extension("dlg").expect("dlg");
    let plots: Vec<Plot> = names
        .iter()
        .filter(|(_, ty)| *ty == plo)
        .filter_map(|(name, _)| rm.get(name, plo).ok().and_then(|d| Plot::parse(&d).ok()))
        .collect();
    let contains = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    for want in list("PLOTS", "genpt_alistair_events") {
        let Some(entry) = plots
            .iter()
            .flat_map(|p| p.entries.iter())
            .find(|e| e.resref.eq_ignore_ascii_case(&want))
        else {
            eprintln!("NAMES {want}: not in the install");
            continue;
        };
        let guid = entry.guid.to_ascii_uppercase();
        let flags: Vec<String> = entry
            .flags
            .iter()
            .map(|f| format!("{}={}", f.id, f.name))
            .collect();
        eprintln!("NAMES {want} flags: {flags:?}");
        let wide: Vec<u8> = guid.bytes().flat_map(|b| [b, 0]).collect();
        let mut found = Vec::new();
        for (name, ty) in names.iter().filter(|(_, ty)| *ty == ncs || *ty == dlg) {
            let Ok(data) = rm.get(name, *ty) else {
                continue;
            };
            if contains(&data, guid.as_bytes())
                || contains(&data, guid.to_ascii_lowercase().as_bytes())
                || contains(&data, &wide)
            {
                found.push(format!("{name}.{}", if *ty == ncs { "ncs" } else { "dlg" }));
            }
        }
        found.sort();
        eprintln!("NAMES {want} ({guid}): {found:?}");
    }
}

/// The scripts of the install that hold one of the ASCII strings in `NEEDLES` (comma list), e.g. a 2DA name.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn the_scripts_that_hold_a_string() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let ncs = filetype::from_extension("ncs").expect("ncs");
    for needle in list("NEEDLES", "aibehaviors") {
        let mut found = Vec::new();
        for (name, _) in names.iter().filter(|(_, ty)| *ty == ncs) {
            let Ok(data) = rm.get(name, ncs) else {
                continue;
            };
            if data
                .windows(needle.len())
                .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
            {
                found.push(name.clone());
            }
        }
        found.sort();
        eprintln!("HOLD {needle}: {found:?}");
    }
}

/// The five specializations a companion's own plot unlocks (`UnlockAchievement("SPC_*")` from the plot script on the
/// flag): the flag is put back to clear, the unlock taken back, and the companion's own dialogue is driven to the line
/// whose action sets the flag, the install's own writer. The script of the plot must then raise the unlock.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn a_companions_own_talk_unlocks_its_specialization() {
    let Setup {
        plots,
        names,
        mut world,
        hero,
        ..
    } = setup("12");
    let writers = dialogue_writers(&mut world, &names);
    let flag_name = |guid: &str, id: i64| flag_name_in(&plots, guid, id);
    let mut ctx = Ctx {
        world,
        hero,
        own: (String::new(), hero),
        writers,
        flag_name: &flag_name,
        plot_flags: Default::default(),
        log: Vec::new(),
    };
    // (companion, plot, flag, unlock)
    let cases = [
        ("alistair", "genpt_alistair_main", 6, "SPC_TEMPLAR"),
        ("leliana", "genpt_leliana_main", 39, "SPC_BARD"),
        ("morrigan", "genpt_morrigan_main", 9, "SPC_SHAPESHIFTER"),
        ("zevran", "genpt_zevran_main", 25, "SPC_ASSASSIN"),
        ("oghren", "genpt_oghren_main", 57, "SPC_BERSERKER"),
    ];
    let only = list("WHO", "alistair,leliana,morrigan,zevran,oghren");
    for (who, plot, flag, unlock) in cases {
        if !only.iter().any(|w| w == who) {
            continue;
        }
        let guid = guid_in(&plots, plot);
        let tag = format!("gen00fl_{who}");
        let npc = *ctx.world.objects_with_tag(&tag).first().expect("companion");
        let own = ctx
            .world
            .object(npc)
            .map(|o| o.conversation.clone())
            .unwrap_or_default();
        // The save's once-only lines of the companion's talk are put back (the talk has not been had yet)
        if let Some(conv) = ctx.world.conversation(&own) {
            for line in conv.nodes.iter().filter(|l| l.visibility == 2) {
                ctx.world.plot_flags_mut().forget_heard(line.text.strref);
            }
        }
        ctx.own = (own, npc);
        ctx.world.plot_flags_mut().set(&guid, flag, false);
        ctx.world.forget_achievement(unlock);
        assert!(!ctx.world.game().achievements.named.contains(unlock));
        ctx.log.clear();
        ctx.achieve(&guid, flag, 3);
        let set = ctx.on(&guid, flag);
        let unlocked = ctx.world.game().achievements.named.contains(unlock);
        eprintln!(
            "UNLOCK {who}: {} {} by the talk, {unlock} {}; {}",
            flag_name(&guid, flag),
            if set { "set" } else { "NOT set" },
            if unlocked { "unlocked" } else { "NOT unlocked" },
            ctx.log.join(" ; ")
        );
    }
    assert!(
        ctx.world.stats().errors.is_empty(),
        "{:?}",
        ctx.world.stats().errors
    );
}

/// The camp's own scene conversation (`party_camp`) root by root: for each NPC root the condition it carries and whether
/// the engine's start reaches it now (the first root that passes wins the start; a root behind a winner is tried by
/// the directed walk, which spends the winners first like repeated camp visits). `SLOT` (default 5), the party in its
/// camp (`CAMP` is implied). Prints one `CAMPROOT` line per root.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_camp_scene_roots_and_their_gates() {
    std::env::set_var("CAMP", "1");
    let Setup {
        plots,
        names,
        mut world,
        hero,
        ..
    } = setup("5");
    let writers = dialogue_writers(&mut world, &names);
    let flag_name = |guid: &str, id: i64| flag_name_in(&plots, guid, id);
    let mut ctx = Ctx {
        world,
        hero,
        own: (String::new(), hero),
        writers,
        flag_name: &flag_name,
        plot_flags: Default::default(),
        log: Vec::new(),
    };
    let conv = ctx.world.conversation("party_camp").expect("party_camp");
    let roots: Vec<usize> = conv
        .roots
        .iter()
        .copied()
        .filter(|&r| !conv.nodes[r].is_reply)
        .collect();
    for root in roots {
        let saved = ctx.world.plot_flags().clone();
        let node = &conv.nodes[root];
        let (cond, _) = ctx.why_blocked(&conv, root);
        // The root's gate is made true the way the game makes it: a stored flag is set with notify (the events plot's
        // script sees it); a crisis band is the companion's approval at -100 (`approval_ranges`); the once-only line is
        // put back (a camp visit not yet had)
        let mut gate = String::new();
        if let Some((guid, flag, want)) = node.cond.flag_use() {
            let name = flag_name(guid, flag);
            gate = name.clone();
            if name.starts_with("MORRIGAN_EVENT_CRISIS") {
                // pass 781: nothing writes these two; they follow her approval in the Crisis band (`plot_flag_value`)
                if let Some(&npc) = ctx.world.objects_with_tag("gen00fl_morrigan").first() {
                    ctx.world.set_follower_approval(npc, -100);
                }
                if name.ends_with("SECOND_TIME") {
                    // the second scene follows the first one's heard line
                    ctx.world.plot_flags_mut().mark_heard(355_396);
                }
            } else if flag < dragonage::script::funcs_plot::DERIVED_FLAG_BASE {
                if want && !ctx.on(guid, flag) {
                    ctx.world.debug_set_plot_flag(guid, flag as i32);
                    let _ = ctx.run_requested();
                }
            } else if let Some(who) = [
                "ALISTAIR", "LELIANA", "MORRIGAN", "STEN", "WYNNE", "OGHREN", "ZEVRAN", "DOG",
            ]
            .into_iter()
            .find(|w| name.contains(w))
            {
                if let Some(&npc) = ctx
                    .world
                    .objects_with_tag(&format!("gen00fl_{}", who.to_ascii_lowercase()))
                    .first()
                {
                    ctx.world.set_follower_approval(
                        npc,
                        if name.contains("CRISIS") { -100 } else { 100 },
                    );
                }
            }
        }
        if node.visibility == 2 {
            ctx.world.plot_flags_mut().forget_heard(node.text.strref);
        }
        let mut outcome = ctx.directed("party_camp", root);
        // Roots ahead of it win the start first and are spent (each camp visit is one), then it is tried again
        let mut spent = false;
        for _ in 0..6 {
            if matches!(outcome, Outcome::Reached) || spent {
                break;
            }
            // A winner's talk that itself goes through the root (it leads on to it) counts as the root run
            spent = ctx.burn("party_camp").contains(&root);
            if !spent {
                outcome = ctx.directed("party_camp", root);
            }
        }
        if spent {
            outcome = Outcome::Reached;
        }
        let text = match outcome {
            Outcome::Reached => "RUNS".to_string(),
            Outcome::NoRoot => "no root passes".to_string(),
            Outcome::Stuck { why, .. } => format!("blocked: {why}"),
        };
        eprintln!(
            "CAMPROOT {root}: {} [{gate}] {text}",
            cond.replace(&format!("line {root}: "), "cond: ")
        );
        *ctx.world.plot_flags_mut() = saved;
    }
    assert!(
        ctx.world.stats().errors.is_empty(),
        "{:?}",
        ctx.world.stats().errors
    );
}

/// Pass 781: the jealousy and break-up flags (`PC_DUMPED_*`, `*_DISCUSSES_*`, `*_ANGRY*`, `*_BROKE_UP_*`, `*_LEAVES_*`,
/// `*_ROMANCE_ENDED`, the crisis flags) through their readers: for every dialogue line of the install whose condition
/// is one of those stored flags (a root of its talk or a line deeper in it), the flag is set (as a rival's line would set it) and
/// the talk is driven toward the line from the companion's own conversation. One `TRIANGLE` line per reader line:
/// `RUNS`, or what blocks it. Derived flags (the plot script answers) are counted, not driven. `SLOT` (default 7), the
/// party in its camp.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_jealousy_and_break_up_flags_reach_their_readers() {
    std::env::set_var("CAMP", "1");
    let Setup {
        plots,
        names,
        mut world,
        hero,
        ..
    } = setup("7");
    let writers = dialogue_writers(&mut world, &names);
    let flag_name = |guid: &str, id: i64| flag_name_in(&plots, guid, id);
    let mut ctx = Ctx {
        world,
        hero,
        own: (String::new(), hero),
        writers,
        flag_name: &flag_name,
        plot_flags: Default::default(),
        log: Vec::new(),
    };
    let dlg = filetype::from_extension("dlg").expect("dlg");
    let mut dlg_names: Vec<String> = names
        .iter()
        .filter(|(_, ty)| *ty == dlg)
        .map(|(n, _)| n.clone())
        .collect();
    dlg_names.sort();
    let wanted = |name: &str| {
        [
            "DUMPED",
            "DISCUSSES",
            "ANGRY",
            "BROKE_UP",
            "LEAVES",
            "ROMANCE_ENDED",
            "CRISIS",
        ]
        .iter()
        .any(|w| name.contains(w))
    };
    let (mut runs, mut blocked, mut derived) = (0, 0, 0);
    for name in dlg_names {
        let Some(conv) = ctx.world.conversation(&name) else {
            continue;
        };
        // Every line (a root, or one deeper in the talk) whose condition reads the flag
        for root in 0..conv.nodes.len() {
            let node = &conv.nodes[root];
            if node.is_reply && !name.contains("_main") && name != "leliana" && name != "wynne" {
                continue;
            }
            let Some((guid, flag, true)) = node.cond.flag_use() else {
                continue;
            };
            let fname = flag_name(guid, flag);
            if !wanted(&fname) || fname.starts_with("APP_") {
                continue;
            }
            if flag >= dragonage::script::funcs_plot::DERIVED_FLAG_BASE {
                derived += 1;
                continue;
            }
            let saved = ctx.world.plot_flags().clone();
            ctx.world.debug_set_plot_flag(guid, flag as i32);
            let _ = ctx.run_requested();
            if node.visibility == 2 {
                ctx.world.plot_flags_mut().forget_heard(node.text.strref);
            }
            let npc = ctx
                .world
                .objects_with_tag(&node.speaker)
                .first()
                .copied()
                .unwrap_or(hero);
            ctx.own = (name.clone(), npc);
            // Winners ahead of the line are spent first (each start is one visit), as in the camp roots test
            let mut outcome = ctx.directed(&name, root);
            let mut spent = false;
            for _ in 0..6 {
                if matches!(outcome, Outcome::Reached) || spent {
                    break;
                }
                spent = ctx.burn(&name).contains(&root);
                if !spent {
                    outcome = ctx.directed(&name, root);
                }
            }
            if spent {
                outcome = Outcome::Reached;
            }
            let text = match outcome {
                Outcome::Reached => {
                    runs += 1;
                    "RUNS".to_string()
                }
                Outcome::NoRoot => {
                    blocked += 1;
                    "no root passes".to_string()
                }
                Outcome::Stuck { why, .. } => {
                    blocked += 1;
                    format!("blocked: {why}")
                }
            };
            eprintln!("TRIANGLE {name} root {root} [{fname}] {text}");
            *ctx.world.plot_flags_mut() = saved;
        }
    }
    eprintln!(
        "TRIANGLE total: {runs} run, {blocked} blocked, {derived} derived-flag roots not driven"
    );
    assert!(
        ctx.world.stats().errors.is_empty(),
        "{:?}",
        ctx.world.stats().errors
    );
}

/// The tent scenes of the romances through the companions' own talks (the scene's flag is the `MAKE_LOVE` event of the
/// events plot, which the plot's script answers with the cutscene): from the save with the romance running, the flag
/// cleared and the companion's talk driven to the line that sets it. `SLOT` (default 7), the party in its camp.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn a_romance_tent_flag_by_the_companions_talk() {
    if std::env::var("NOCAMP").is_err() {
        std::env::set_var("CAMP", "1");
    }
    let Setup {
        plots,
        names,
        mut world,
        hero,
        ..
    } = setup("7");
    let writers = dialogue_writers(&mut world, &names);
    let flag_name = |guid: &str, id: i64| flag_name_in(&plots, guid, id);
    let mut ctx = Ctx {
        world,
        hero,
        own: (String::new(), hero),
        writers,
        flag_name: &flag_name,
        plot_flags: plots
            .iter()
            .flat_map(|p| p.entries.iter())
            .map(|e| {
                (
                    e.guid.to_ascii_lowercase(),
                    e.flags.iter().map(|f| f.id).collect(),
                )
            })
            .collect(),
        log: Vec::new(),
    };
    let approval: i32 = std::env::var("APPROVAL")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    for (who, plot, flag) in [
        ("alistair", "genpt_alistair_events", 16),
        ("leliana", "genpt_leliana_events", 6),
        // pass 781: the other two love interests' MAKE_LOVE (the last night before the final battle is the same event)
        ("morrigan", "genpt_morrigan_events", 11),
        ("zevran", "genpt_zevran_events", 8),
    ] {
        let guid = guid_in(&plots, plot);
        let tag = format!("gen00fl_{who}");
        let Some(&npc) = ctx.world.objects_with_tag(&tag).first() else {
            eprintln!("TENT {who}: not in the save");
            continue;
        };
        ctx.world.set_follower_approval(npc, approval);
        let own = ctx
            .world
            .object(npc)
            .map(|o| o.conversation.clone())
            .unwrap_or_default();
        if let Some(conv) = ctx.world.conversation(&own) {
            for line in conv.nodes.iter().filter(|l| l.visibility == 2) {
                ctx.world.plot_flags_mut().forget_heard(line.text.strref);
            }
        }
        ctx.own = (own, npc);
        ctx.world.plot_flags_mut().set(&guid, flag, false);
        ctx.log.clear();
        ctx.achieve(&guid, flag, 4);
        eprintln!(
            "TENT {who} (approval {approval}): {} {}; {}",
            flag_name(&guid, flag),
            if ctx.on(&guid, flag) {
                "SET"
            } else {
                "not set"
            },
            ctx.log.join(" ; ")
        );
    }
}

// ---- pass 689: the quest sweep (every base-game quest plot through the install's own writers) ----

/// The quest plots of the install: not codex entries, with a flag that has journal text, a reward or ends the plot.
/// `(resref, entry)`; `prefix` filters by resref prefix (env `QPREFIX`, comma list) for a short run.
fn quest_plots(plots: &[Plot]) -> Vec<&dragonage::plot::PlotEntry> {
    let prefixes = list("QPREFIX", "");
    let mut out: Vec<_> = plots
        .iter()
        .flat_map(|p| p.entries.iter())
        // CODEX=1 sweeps the codex entries (`cod_*` plots) instead of the quests
        .filter(|e| dragonage::plot::is_codex(&e.resref) == std::env::var_os("CODEX").is_some())
        .filter(|e| {
            e.flags.iter().any(|f| {
                f.journal.strref != 0 && f.journal.strref != u32::MAX || f.reward > 0 || f.ends_plot
            })
        })
        .filter(|e| {
            prefixes.is_empty() || prefixes.iter().any(|p| e.resref.starts_with(p.as_str()))
        })
        .collect();
    out.sort_by(|a, b| a.resref.cmp(&b.resref));
    out
}

#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn the_quest_plot_census() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let plo = filetype::from_extension("plo").expect("the plo type");
    let plots: Vec<Plot> = names
        .iter()
        .filter(|(_, ty)| *ty == plo)
        .filter_map(|(name, _)| rm.get(name, plo).ok().and_then(|d| Plot::parse(&d).ok()))
        .collect();
    let quests = quest_plots(&plots);
    eprintln!(
        "CENSUS {} plot files, {} quest entries",
        plots.len(),
        quests.len()
    );
    for e in quests {
        let j = e
            .flags
            .iter()
            .filter(|f| f.journal.strref != 0 && f.journal.strref != u32::MAX)
            .count();
        let r = e.flags.iter().filter(|f| f.reward > 0).count();
        let end = e.flags.iter().filter(|f| f.ends_plot).count();
        eprintln!(
            "CENSUS {} parent={:?} type={} script={:?} flags={} journal={j} reward={r} ends={end}",
            e.resref,
            e.parent_plot,
            e.entry_type,
            e.script,
            e.flags.len()
        );
    }
}

/// The chapter a quest plot belongs to, by the area prefix of its resref (the same prefixes the areas use).
fn chapter(resref: &str) -> &'static str {
    match resref.get(..3).unwrap_or("") {
        "bdc" | "bdn" | "bec" | "bed" | "bhm" | "bhn" => "origins",
        "pre" => "Ostagar",
        "lot" => "Lothering",
        "arl" => "Redcliffe",
        "cir" => "Circle",
        "ntb" => "Brecilian",
        "orz" => "Orzammar",
        "urn" | "mtn" => "Urn",
        "den"
            if ["anora", "eamon", "rescue_the_queen", "captured", "irminric"]
                .iter()
                .any(|k| resref.contains(k)) =>
        {
            "Landsmeet"
        }
        "den" => "Denerim",
        "cli" | "epi" => "end",
        "mnp" => "main",
        "gen" => "party",
        "lit" => "side",
        "tut" => "tutorial",
        "cod" => "codex",
        _ => "other",
    }
}

/// Plots the sweep leaves out: DLC and promo stubs in the core data, debug plots, and the companions' personal quests
/// pass 678 swept.
fn skipped(resref: &str) -> bool {
    let p = resref.get(..3).unwrap_or("");
    ["wrd", "nrd", "str", "prm", "prc", "zz_", "ran"].contains(&p)
        || resref.contains("dlc")
        || resref.contains("pearls_swine")
        || resref.contains("dragon_scales")
        || (resref.starts_with("genpt_") && resref.ends_with("_main"))
}

/// Every script of the install that sets a plot flag to a constant true through the `WR_SetPlotFlag` call shape (three
/// integer constants, then the plot GUID string: notify, value, flag): `(lowercase GUID, flag)` to the scripts.
fn script_writers(
    rm: &aurora::resman::ResMan,
    names: &[(String, u16)],
) -> std::collections::HashMap<(String, i64), Vec<String>> {
    let ncs = filetype::from_extension("ncs").expect("ncs");
    let mut out: std::collections::HashMap<(String, i64), Vec<String>> = Default::default();
    for (name, _) in names.iter().filter(|(_, ty)| *ty == ncs) {
        let Ok(data) = rm.get(name, ncs) else {
            continue;
        };
        let text = nwscript::disasm::disassemble(&data);
        let mut ints: Vec<i64> = Vec::new();
        for line in text.lines() {
            let mut w = line.split_whitespace().skip(1);
            match (w.next(), w.next(), w.next()) {
                (Some("CONST"), Some("int"), Some(v)) => {
                    ints.push(v.parse().unwrap_or(-1));
                    continue;
                }
                (Some("CONST"), Some("string"), Some(s)) => {
                    let s = s.trim_matches('"');
                    if s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()) && ints.len() >= 3
                    {
                        let n = ints.len();
                        if ints[n - 2] != 0 {
                            let list = out
                                .entry((s.to_ascii_lowercase(), ints[n - 1]))
                                .or_default();
                            if !list.contains(name) {
                                list.push(name.clone());
                            }
                        }
                    }
                }
                _ => {}
            }
            ints.clear();
        }
    }
    out
}

/// One flag's row of the sweep.
#[derive(Default)]
struct Row {
    chapter: &'static str,
    plot: String,
    flag: i64,
    name: String,
    journal: bool,
    reward: i64,
    ends: bool,
    /// Which writer set the flag ("" none found, else dialogue / script / plot script) and whether one did.
    writer: String,
    reached: bool,
    /// Writers found in the install: dialogue lines and scripts.
    writers_found: usize,
    /// Journal after the flag: "ok", "blank text", "not listed (no parent plot)" or "missing".
    journal_state: String,
    /// What the reward paid, `xp/gold/items`, once and on a second set of the flag.
    paid: String,
    paid_again: String,
    end_state: String,
    errors: usize,
    note: String,
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_base_quests_through_their_writers() {
    use dragonage::rules::tables::EXPERIENCE;
    let Setup {
        plots,
        names,
        mut world,
        mut hero,
        area,
        rm,
    } = setup("12");
    eprintln!("QS slot area {area}");
    let writers = dialogue_writers(&mut world, &names);
    let scripts = script_writers(&rm, &names);
    let rewards = dragonage::script::funcs_m2da::TwoDaRegistry::for_names(&names)
        .merged(&rm, "rewards")
        .expect("rewards");
    let flag_name = |guid: &str, id: i64| flag_name_in(&plots, guid, id);
    let mut ctx = Ctx {
        world,
        hero,
        own: (String::new(), hero),
        writers,
        flag_name: &flag_name,
        plot_flags: plots
            .iter()
            .flat_map(|p| p.entries.iter())
            .map(|e| {
                (
                    e.guid.to_ascii_lowercase(),
                    e.flags.iter().map(|f| f.id).collect(),
                )
            })
            .collect(),
        log: Vec::new(),
    };
    let party0 = ctx.world.party().len();
    let limit: usize = std::env::var("LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);
    let mut rows: Vec<Row> = Vec::new();
    let events = [
        EventType::USE,
        EventType::ENTER,
        EventType::DIALOGUE,
        EventType::DEATH,
        EventType::INVENTORY_ADDED,
        EventType::UNLOCKED,
        EventType::MODULE_LOAD,
        EventType::AREA_LOAD_POST_LOAD_EXIT,
    ];
    for entry in quest_plots(&plots)
        .into_iter()
        .filter(|e| !skipped(&e.resref))
        .take(limit)
    {
        let guid = entry.guid.clone();
        let lower = guid.to_ascii_lowercase();
        for f in entry.flags.iter().filter(|f| {
            f.journal.strref != 0 && f.journal.strref != u32::MAX || f.reward > 0 || f.ends_plot
        }) {
            let mut row = Row {
                chapter: chapter(&entry.resref),
                plot: entry.resref.clone(),
                flag: f.id,
                name: f.name.clone(),
                journal: f.journal.strref != 0 && f.journal.strref != u32::MAX,
                reward: f.reward,
                ends: f.ends_plot,
                ..Default::default()
            };
            // The `zz_` dialogues and scripts are the developers' debug writers, not the game's
            let dlg: Vec<(String, usize)> = ctx
                .writers
                .get(&(lower.clone(), f.id))
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|(name, _)| !name.starts_with("zz_"))
                .collect();
            let scr: Vec<String> = scripts
                .get(&(lower.clone(), f.id))
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|s| *s != entry.script && !s.starts_with("zz_"))
                .collect();
            let own_script = scripts
                .get(&(lower.clone(), f.id))
                .is_some_and(|l| l.contains(&entry.script));
            row.writers_found = dlg.len() + scr.len() + own_script as usize;
            // The world of the save is the baseline: a flag starts in a world with the party the save had
            if ctx.world.party().len() != party0 {
                let fresh = setup("12");
                ctx.world = fresh.world;
                ctx.hero = fresh.hero;
                hero = fresh.hero;
            }
            let errors_before = ctx.world.stats().errors.len();
            // The state before: the flag clear, the once-only lines of its dialogue writers unheard
            ctx.world.plot_flags_mut().set(&guid, f.id, false);
            for (name, _) in &dlg {
                if let Some(conv) = ctx.world.conversation(name) {
                    for line in conv.nodes.iter().filter(|l| l.visibility == 2) {
                        ctx.world.plot_flags_mut().forget_heard(line.text.strref);
                    }
                }
            }
            ctx.log.clear();
            if f.id >= dragonage::script::funcs_plot::DERIVED_FLAG_BASE {
                row.note = "derived by the plot's script".into();
            } else if !dlg.is_empty() && ctx.achieve(&guid, f.id, 2) {
                row.writer = format!("dialogue {}#{}", dlg[0].0, dlg[0].1);
                row.reached = true;
            }
            if !row.reached {
                for script in &scr {
                    for ty in events {
                        let event = Event::new(ty, hero, hero).into_value();
                        ctx.world.run_script(script, &event);
                        ctx.run_requested();
                        if ctx.on(&guid, f.id) {
                            row.writer = format!("script {script} ({ty:?})");
                            row.reached = true;
                            break;
                        }
                    }
                    if row.reached {
                        break;
                    }
                }
            }
            if !row.reached && own_script && ctx.fire_siblings(&guid, f.id) {
                row.writer = format!("plot script {}", entry.script);
                row.reached = true;
            }
            if !row.reached && row.note.is_empty() {
                row.note = if row.writers_found == 0 {
                    "no writer in the install".into()
                } else {
                    ctx.log
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "writer ran, flag clear (gate)".into())
                };
            }
            // A writer script can take a member out of the party (the tower trigger `bhm200tr_niall_shut_up` does, run with
            // the hero in a six-member party): the rewards then pay nobody, so the world is made again from the save
            let errs = &ctx.world.stats().errors;
            row.errors = errs.len().saturating_sub(errors_before);
            if row.errors > 0 {
                let mut seen: Vec<&String> = errs[errors_before.min(errs.len())..].iter().collect();
                seen.dedup();
                eprintln!(
                    "QSERR {}:{} {:?}",
                    row.plot,
                    row.flag,
                    &seen[..seen.len().min(3)]
                );
            }
            if ctx.world.party().len() != party0 {
                row.note = format!(
                    "writer changed the party {party0} to {}; world rebuilt",
                    ctx.world.party().len()
                );
                let fresh = setup("12");
                ctx.world = fresh.world;
                ctx.hero = fresh.hero;
                hero = fresh.hero;
            }
            let mid = ctx.world.stats().errors.len();
            if row.reached {
                // The effects, in isolation: the flag cleared, then set as the setter does (stored bit, then the plot's
                // SET_PLOT event), the reward counted; and a second SET_PLOT of the set flag, which must pay nothing
                ctx.world.plot_flags_mut().set(&guid, f.id, false);
                let state = |ctx: &mut Ctx| {
                    (
                        ctx.world.creature_property_read(hero, EXPERIENCE, 0) as i64,
                        ctx.world.party_gold() as i64,
                        ctx.world.party_pool().len() as i64,
                    )
                };
                // The hero's XP starts low each time: the sweep's earlier rewards would carry him to the level cap
                ctx.world.set_experience(hero, 1000.0);
                let before = state(&mut ctx);
                ctx.world.plot_flags_mut().set(&guid, f.id, true);
                dragonage::script::funcs_plot::signal_plot_set(
                    &mut ctx.world,
                    &guid,
                    f.id as i32,
                    1,
                );
                ctx.run_requested();
                let after = state(&mut ctx);
                row.paid = format!(
                    "{}/{}/{}",
                    after.0 - before.0,
                    after.1 - before.1,
                    after.2 - before.2
                );
                ctx.world.set_experience(hero, 1000.0);
                let after = state(&mut ctx);
                dragonage::script::funcs_plot::signal_plot_set(
                    &mut ctx.world,
                    &guid,
                    f.id as i32,
                    1,
                );
                ctx.run_requested();
                let again = state(&mut ctx);
                row.paid_again = format!(
                    "{}/{}/{}",
                    again.0 - after.0,
                    again.1 - after.1,
                    again.2 - after.2
                );
                let quests = ctx.world.journal_quests();
                let quest = quests.iter().find(|q| q.resref == entry.resref);
                let codex = ctx
                    .world
                    .codex_entries()
                    .into_iter()
                    .find(|c| c.resref == entry.resref);
                row.journal_state = match (row.journal, quest) {
                    _ if dragonage::plot::is_codex(&entry.resref) => match codex {
                        None => "codex entry NOT LISTED (plot type not a codex group)".into(),
                        Some(c) if c.locked => "codex entry still LOCKED".into(),
                        Some(c) if !c.updated => "codex entry unlocked, not marked unread".into(),
                        Some(c)
                            if ctx
                                .world
                                .string_table_text(c.text_strref as i32)
                                .unwrap_or_default()
                                .is_empty() =>
                        {
                            "codex unlocked, blank text".into()
                        }
                        Some(_) => "ok".into(),
                    },
                    (false, _) => "no text".into(),
                    (true, None)
                        if entry.parent_plot.is_empty() && entry.parent_plot_guid.is_empty() =>
                    {
                        "not listed (no parent plot)".into()
                    }
                    (true, None) => "NOT LISTED".into(),
                    (true, Some(q)) => {
                        let strref = f.journal.strref;
                        let shown =
                            q.description_strref == strref || q.earlier_strrefs.contains(&strref);
                        let text = ctx
                            .world
                            .string_table_text(strref as i32)
                            .unwrap_or_default();
                        if !shown {
                            "step missing".into()
                        } else if text.is_empty() {
                            "blank text (falls back)".into()
                        } else {
                            "ok".into()
                        }
                    }
                };
                row.end_state = match (row.ends, quest) {
                    (false, _) => "-".into(),
                    (true, None) => "not listed".into(),
                    (true, Some(q)) if q.completed => "done".into(),
                    (true, Some(_)) => "NOT done".into(),
                };
            }
            let late = ctx.world.stats().errors.len().saturating_sub(mid);
            if late > 0 {
                eprintln!(
                    "QSERR {}:{} (plot script on the set) {:?}",
                    row.plot,
                    row.flag,
                    &ctx.world.stats().errors[mid..mid + late.min(3)]
                );
            }
            row.errors += late;
            let reward_row = if f.reward > 0 {
                rewards.find_row("ID", &f.reward.to_string()).map(|r| {
                    rewards
                        .headers()
                        .iter()
                        .filter(|h| h.as_str() != "ID" && r.int(h.as_str()) != 0)
                        .map(|h| format!("{h}={}", r.int(h.as_str())))
                        .collect::<Vec<_>>()
                        .join(",")
                })
            } else {
                None
            };
            if let (true, Some(r)) = (
                row.reached && f.reward > 0,
                rewards.find_row("ID", &f.reward.to_string()),
            ) {
                let money = r.int("Copper") + 100 * r.int("Silver") + 10_000 * r.int("Gold");
                let items = (1..=6)
                    .filter(|n| !r.string(format!("Item{n}").as_str()).is_empty())
                    .count();
                let want = format!("{}/{}/{}", r.int("XP") / 2, money, items);
                if want != row.paid {
                    let names: Vec<&str> = (1..=6)
                        .map(|n| r.string(format!("Item{n}").as_str()))
                        .filter(|s| !s.is_empty())
                        .collect();
                    eprintln!(
                        "QSPAY {}:{} {} paid {} but the row says {want} {names:?}",
                        row.plot, row.flag, row.name, row.paid
                    );
                }
            }
            eprintln!(
                "QS {} {}:{} {} | writers {} via [{}] reached {} | journal {} | reward {} {:?} paid {} again {} | end {} | errors {} party {} | {}",
                row.chapter, row.plot, row.flag, row.name, row.writers_found, row.writer, row.reached,
                row.journal_state, row.reward, reward_row, row.paid, row.paid_again, row.end_state, row.errors, ctx.world.party().len(), row.note
            );
            rows.push(row);
        }
    }
    // Per quest: flags, flags with no writer, flags reached, the first one that was not and why
    let mut by_plot: std::collections::BTreeMap<&str, Vec<&Row>> = Default::default();
    for r in &rows {
        by_plot.entry(r.plot.as_str()).or_default().push(r);
    }
    for (plot, rs) in by_plot {
        let first = rs.iter().find(|r| !r.reached);
        eprintln!(
            "QSQUEST {} {plot}: flags {} no writer {} reached {} first not reached: {}",
            rs[0].chapter,
            rs.len(),
            rs.iter().filter(|r| r.writers_found == 0).count(),
            rs.iter().filter(|r| r.reached).count(),
            first.map_or("-".to_string(), |r| format!(
                "{} ({})",
                r.name,
                r.note.chars().take(160).collect::<String>()
            ))
        );
    }
    // The table: per chapter, flags / with a writer / reached / with a fault
    let mut chapters: std::collections::BTreeMap<&str, [usize; 6]> = Default::default();
    for r in &rows {
        let c = chapters.entry(r.chapter).or_default();
        c[0] += 1;
        c[1] += (r.writers_found > 0) as usize;
        c[2] += r.reached as usize;
        c[3] += (r.reached && r.reward > 0 && r.paid.starts_with("0/0/0")) as usize;
        c[4] += (r.reached && r.paid_again != "0/0/0" && r.reward > 0) as usize;
        c[5] += (r.errors > 0) as usize;
    }
    for (c, n) in chapters {
        eprintln!(
            "QSTABLE {c}: flags {} with a writer {} reached {} reward unpaid {} paid twice {} with VM errors {}",
            n[0], n[1], n[2], n[3], n[4], n[5]
        );
    }
}

/// The `rewards` ids that name two rows (the first wins in the engine, 0x4ec94d; the port's `find_row` too) and the plot
/// flags that carry each (`RID`: comma list of ids to print in full, default 283).
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_rewards_ids_that_name_two_rows() {
    let Setup {
        plots, names, rm, ..
    } = setup("12");
    let rewards = dragonage::script::funcs_m2da::TwoDaRegistry::for_names(&names)
        .merged(&rm, "rewards")
        .expect("rewards");
    let mut seen: std::collections::HashMap<i32, Vec<String>> = Default::default();
    for i in 0..rewards.row_count() {
        let r = rewards.row(i).unwrap();
        seen.entry(r.int("ID")).or_default().push(format!(
            "{}#{i} XP {} {}/{}/{}",
            r.string("Label"),
            r.int("XP"),
            r.int("Gold"),
            r.int("Silver"),
            r.int("Copper")
        ));
    }
    let mut dups: Vec<_> = seen.iter().filter(|(_, v)| v.len() > 1).collect();
    dups.sort();
    eprintln!(
        "REWARDS {} rows, {} ids repeated",
        rewards.row_count(),
        dups.len()
    );
    for (id, v) in dups.iter().take(12) {
        eprintln!("REWARDS dup id {id}: {v:?}");
    }
    for id in list("RID", "283") {
        let r = rewards.find_row("ID", &id).expect("row");
        let cols: Vec<String> = rewards
            .headers()
            .iter()
            .map(|h| format!("{h}={}/{}", r.int(h.as_str()), r.string(h.as_str())))
            .collect();
        eprintln!("REWARDS row {id}: {cols:?}");
        for e in plots.iter().flat_map(|p| p.entries.iter()) {
            for f in e.flags.iter().filter(|f| f.reward.to_string() == id) {
                eprintln!(
                    "REWARDS flag {}:{} {} multi_reward {}",
                    e.resref, f.id, f.name, f.multi_reward
                );
            }
        }
    }
}

// ---- pass 755: the plot flags without a readable writer, by class ----

/// One script's mention of a plot (its GUID or its resref as a string constant): the integer constants pushed just before
/// it (the call's flag and value) and the instruction right after it (an engine call by name, or the `JSR` of a script
/// function).
struct Mention {
    script: String,
    ints: Vec<i64>,
    next: String,
}

/// Every script string constant that is a plot's GUID (32 hex digits) or resref in `keys` (lowercase).
fn script_mentions(
    rm: &aurora::resman::ResMan,
    names: &[(String, u16)],
    keys: &std::collections::HashSet<String>,
) -> std::collections::HashMap<String, Vec<Mention>> {
    let ncs = filetype::from_extension("ncs").expect("ncs");
    let mut out: std::collections::HashMap<String, Vec<Mention>> = Default::default();
    for (name, _) in names.iter().filter(|(_, ty)| *ty == ncs) {
        let Ok(data) = rm.get(name, ncs) else {
            continue;
        };
        let text = nwscript::disasm::disassemble(&data);
        let mut ints: Vec<i64> = Vec::new();
        let mut pending: Option<(String, Vec<i64>)> = None;
        for line in text.lines() {
            let mut w = line.split_whitespace().skip(1);
            let (op, a, b) = (w.next(), w.next(), w.next());
            if let Some((key, ints)) = pending.take() {
                let next = match op {
                    Some("ACTION") => a.unwrap_or("").to_string(),
                    other => other.unwrap_or("").to_string(),
                };
                out.entry(key).or_default().push(Mention {
                    script: name.clone(),
                    ints,
                    next,
                });
            }
            match (op, a, b) {
                (Some("CONST"), Some("int"), Some(v)) => {
                    ints.push(v.parse().unwrap_or(-1));
                    continue;
                }
                (Some("CONST"), Some("string"), Some(s)) => {
                    let s = s.trim_matches('"').to_ascii_lowercase();
                    if keys.contains(&s) {
                        pending = Some((s, ints.clone()));
                    }
                }
                _ => {}
            }
            ints.clear();
        }
    }
    out
}

/// A GFF3 VarTable pair: a string variable holding a plot GUID and the int variable beside it with the flag (`X_PLOT` and
/// `X_FLAG`, `X_PLOT2` and `X_FLAG2`).
struct VarPair {
    resource: String,
    var: String,
    guid: String,
    flag: Option<i64>,
}

fn walk_vars(
    s: aurora::gff3::Struct<'_>,
    resource: &str,
    keys: &std::collections::HashSet<String>,
    out: &mut Vec<VarPair>,
) {
    use aurora::gff3::FieldType;
    if s.has_field("VarTable") {
        if let Ok(list) = s.list("VarTable") {
            let mut strings: Vec<(String, String)> = Vec::new();
            let mut ints: std::collections::HashMap<String, i64> = Default::default();
            for e in list.iter() {
                let name = e.get_string("Name").ok().flatten().unwrap_or_default();
                match e.get_uint("Type").ok().flatten().unwrap_or(0) {
                    1 => {
                        ints.insert(name, e.get_sint("Value").ok().flatten().unwrap_or(0));
                    }
                    3 => {
                        let v = e.get_string("Value").ok().flatten().unwrap_or_default();
                        strings.push((name, v.to_ascii_lowercase()));
                    }
                    _ => {}
                }
            }
            for (name, guid) in strings {
                if keys.contains(&guid) {
                    let flag_var = name
                        .rfind("PLOT")
                        .map(|i| format!("{}FLAG{}", &name[..i], &name[i + 4..]));
                    out.push(VarPair {
                        resource: resource.into(),
                        flag: flag_var.as_ref().and_then(|n| ints.get(n)).copied(),
                        var: name,
                        guid,
                    });
                }
            }
        }
    }
    for label in s.field_names() {
        match s.field_type(label) {
            Some(FieldType::List) => {
                if let Ok(l) = s.list(label) {
                    for c in l.iter() {
                        walk_vars(c, resource, keys, out);
                    }
                }
            }
            Some(FieldType::Struct) => {
                if let Ok(c) = s.strukt(label) {
                    walk_vars(c, resource, keys, out);
                }
            }
            _ => {}
        }
    }
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_writerless_plot_flags_by_class() {
    use std::collections::{HashMap, HashSet};
    let Setup {
        plots,
        names,
        mut world,
        rm,
        ..
    } = setup("12");
    let dlg_writers = dialogue_writers(&mut world, &names);
    let scripts = script_writers(&rm, &names);
    // dialogue reads: (guid, flag) to the first dialogue
    let dlg = filetype::from_extension("dlg").expect("dlg");
    let mut dlg_reads: HashMap<(String, i64), String> = Default::default();
    for name in names.iter().filter(|(_, ty)| *ty == dlg).map(|(n, _)| n) {
        let Some(conv) = world.conversation(name) else {
            continue;
        };
        for line in conv.nodes.iter() {
            for c in [&line.cond, &line.action] {
                if let Some((g, f, _)) = c.flag_use() {
                    dlg_reads
                        .entry((g.to_ascii_lowercase(), f))
                        .or_insert_with(|| name.clone());
                }
            }
        }
    }
    let mut keys: HashSet<String> = HashSet::new();
    for e in plots.iter().flat_map(|p| p.entries.iter()) {
        keys.insert(e.guid.to_ascii_lowercase());
        keys.insert(e.resref.to_ascii_lowercase());
    }
    let mentions = script_mentions(&rm, &names, &keys);
    // routines that follow a plot GUID: what the scripts do with it
    let mut nexts: HashMap<&str, usize> = Default::default();
    for m in mentions.values().flatten() {
        *nexts.entry(m.next.as_str()).or_default() += 1;
    }
    let mut nexts: Vec<_> = nexts.into_iter().collect();
    nexts.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (n, c) in nexts.iter().take(25) {
        eprintln!("WLNEXT {c:6} {n}");
    }
    // GFF3 resources that hold a plot GUID in a VarTable
    let mut pairs: Vec<VarPair> = Vec::new();
    let mut gff_mentions: HashMap<String, Vec<String>> = Default::default();
    for (name, ty) in names.iter() {
        let ext = filetype::extension(*ty).trim_start_matches('.');
        if ![
            "utt", "utp", "utd", "utc", "ute", "uti", "are", "git", "utm", "uts", "cut", "sta",
            "cif",
        ]
        .contains(&ext)
        {
            continue;
        }
        let Ok(data) = rm.get(name, *ty) else {
            continue;
        };
        let lower = String::from_utf8_lossy(&data).to_ascii_lowercase();
        // only the resources that hold a GUID text at all
        let mut hit = false;
        for g in keys.iter().filter(|k| k.len() == 32) {
            if lower.contains(g.as_str()) {
                hit = true;
                gff_mentions
                    .entry(g.clone())
                    .or_default()
                    .push(format!("{name}.{ext}"));
            }
        }
        if hit {
            if let Ok(gff) = aurora::gff3::Gff3::parse(&data) {
                walk_vars(gff.top(), &format!("{name}.{ext}"), &keys, &mut pairs);
            }
        }
    }
    eprintln!("WL {} template var pairs", pairs.len());
    let mut hist: HashMap<String, usize> = Default::default();
    for p in &pairs {
        let ext = p.resource.rsplit('.').next().unwrap_or("");
        *hist
            .entry(format!("{ext} {} flag={}", p.var, p.flag.is_some()))
            .or_default() += 1;
    }
    let mut hist: Vec<_> = hist.into_iter().collect();
    hist.sort();
    for (k, n) in hist {
        eprintln!("WLVAR {n:5} {k}");
    }
    let mut exts: HashMap<String, usize> = Default::default();
    for v in gff_mentions.values().flatten() {
        *exts
            .entry(v.rsplit('.').next().unwrap_or("").to_string())
            .or_default() += 1;
    }
    eprintln!("WLEXT {exts:?}");
    let mut by_pair: HashMap<(String, i64), Vec<&VarPair>> = Default::default();
    for p in &pairs {
        if let Some(f) = p.flag {
            by_pair.entry((p.guid.clone(), f)).or_default().push(p);
        }
    }
    // the plots with a writer of any flag
    let mut live: HashSet<String> = HashSet::new();
    for (g, _) in dlg_writers.keys().chain(scripts.keys()) {
        live.insert(g.clone());
    }
    let mut classes: HashMap<String, Vec<String>> = Default::default();
    let mut total = 0;
    let hero = world.hero().expect("hero");
    let flag_name = |guid: &str, id: i64| flag_name_in(&plots, guid, id);
    let mut ctx = Ctx {
        world,
        hero,
        own: (String::new(), hero),
        writers: dlg_writers.clone(),
        flag_name: &flag_name,
        plot_flags: plots
            .iter()
            .flat_map(|p| p.entries.iter())
            .map(|e| {
                (
                    e.guid.to_ascii_lowercase(),
                    e.flags.iter().map(|f| f.id).collect(),
                )
            })
            .collect(),
        log: Vec::new(),
    };
    let party0 = ctx.world.party().len();
    let (mut derived_n, mut derived_true, mut derived_err) = (0, 0, 0);
    for entry in quest_plots(&plots)
        .into_iter()
        .filter(|e| !skipped(&e.resref))
    {
        let lower = entry.guid.to_ascii_lowercase();
        for f in entry.flags.iter().filter(|f| {
            f.journal.strref != 0 && f.journal.strref != u32::MAX || f.reward > 0 || f.ends_plot
        }) {
            let key = (lower.clone(), f.id);
            let dlg_w = dlg_writers
                .get(&key)
                .is_some_and(|v| v.iter().any(|(n, _)| !n.starts_with("zz_")));
            let scr_w = scripts
                .get(&key)
                .is_some_and(|v| v.iter().any(|s| !s.starts_with("zz_")));
            if dlg_w || scr_w {
                continue;
            }
            total += 1;
            let tag = format!("{}:{} {}", entry.resref, f.id, f.name);
            let class: String = if f.id >= dragonage::script::funcs_plot::DERIVED_FLAG_BASE {
                "derived (0x80 and up)".into()
            } else if let Some(p) = by_pair
                .get(&key)
                .and_then(|v| v.iter().find(|p| p.var.contains("SET")))
            {
                format!("A trigger/area variable sets it ({} {})", p.resource, p.var)
            } else if let Some(p) = by_pair.get(&key).and_then(|v| v.first()) {
                format!("B template variable reads it ({} {})", p.resource, p.var)
            } else if let Some(m) = [&lower, &entry.resref.to_ascii_lowercase()]
                .iter()
                .filter_map(|k| mentions.get(*k))
                .flatten()
                .find(|m| {
                    m.ints.len() >= 3
                        && m.ints[m.ints.len() - 2] != 0
                        && m.ints.last() == Some(&f.id)
                        && !m.script.starts_with("zz_")
                })
            {
                format!("S a script sets it through the plot's resref or a form the sweep missed ({} {:?} then {})", m.script, m.ints, m.next)
            } else if scripts.contains_key(&key) {
                "C only the plot script or a zz_ debug script sets it".into()
            } else if mentions
                .get(&lower)
                .into_iter()
                .flatten()
                .any(|m| m.ints.last() == Some(&f.id))
            {
                let m = mentions[&lower]
                    .iter()
                    .find(|m| m.ints.last() == Some(&f.id))
                    .unwrap();
                format!(
                    "D a script names plot+flag, not as a set to true ({} {:?} then {})",
                    m.script, m.ints, m.next
                )
            } else if dlg_reads.contains_key(&key) {
                format!("E read or cleared by a dialogue line ({})", dlg_reads[&key])
            } else if mentions.contains_key(&entry.resref.to_ascii_lowercase()) {
                format!(
                    "F the plot's resref is a string in a script ({})",
                    mentions[&entry.resref.to_ascii_lowercase()][0].script
                )
            } else if mentions.get(&lower).is_some_and(|v| {
                v.iter()
                    .any(|m| m.ints.len() < 2 || m.ints.last().is_some_and(|x| *x < 0))
            }) {
                "G scripts name the plot but compute the flag".into()
            } else if live.contains(&lower) {
                "H a live plot (other flags have writers), this flag nowhere".into()
            } else if gff_mentions.contains_key(&lower) {
                "I the plot's GUID is in a template or area, no flag pair".into()
            } else {
                "J the whole plot is written nowhere".into()
            };
            // Dynamic: the plot's own script answers another flag's SET_PLOT by setting this one
            let mut class = class;
            if f.id >= dragonage::script::funcs_plot::DERIVED_FLAG_BASE {
                let errs = ctx.world.stats().errors.len();
                let v = dragonage::script::funcs_plot::plot_flag_value(
                    &mut ctx.world,
                    &entry.guid,
                    f.id,
                );
                derived_true += v as usize;
                derived_err += (ctx.world.stats().errors.len() > errs) as usize;
                if ctx.world.stats().errors.len() > errs {
                    eprintln!(
                        "WLDERR {}:{} {:?}",
                        entry.resref,
                        f.id,
                        ctx.world.stats().errors.last()
                    );
                }
                derived_n += 1;
            }
            if f.id < dragonage::script::funcs_plot::DERIVED_FLAG_BASE
                && !entry.script.is_empty()
                && !class.starts_with('A')
            {
                if ctx.world.party().len() != party0 {
                    let fresh = setup("12");
                    ctx.world = fresh.world;
                    ctx.hero = fresh.hero;
                }
                ctx.world.plot_flags_mut().set(&entry.guid, f.id, false);
                ctx.log.clear();
                if ctx.fire_siblings(&entry.guid, f.id) {
                    class = format!(
                        "P set by the plot's own script when a sibling flag is set ({})",
                        ctx.log.last().cloned().unwrap_or_default()
                    );
                    ctx.world.plot_flags_mut().set(&entry.guid, f.id, false);
                }
            }
            let mut who: Vec<String> = [&lower, &entry.resref.to_ascii_lowercase()]
                .iter()
                .filter_map(|k| mentions.get(*k))
                .flatten()
                .filter(|m| !m.script.starts_with("zz_"))
                .map(|m| m.script.clone())
                .collect();
            who.sort();
            who.dedup();
            who.truncate(4);
            // A mention whose flag is not a constant (a loop, a table row, an instance variable) can write any flag of the plot
            let computed = [&lower, &entry.resref.to_ascii_lowercase()]
                .iter()
                .filter_map(|k| mentions.get(*k))
                .flatten()
                .any(|m| {
                    !m.script.starts_with("zz_")
                        && m.next == "JSR"
                        && (m.ints.len() < 3 || m.ints.last().is_some_and(|x| *x < 0))
                });
            class = format!(
                "{class} [computed: {computed}] [scripts: {}]",
                who.join(",")
            );
            let head = class.split(" (").next().unwrap().to_string();
            classes
                .entry(head)
                .or_default()
                .push(format!("{tag} | {class}"));
        }
    }
    eprintln!("WL total {total}");
    eprintln!("WLDERIVED {derived_n} read once in the Slot_12 world: {derived_true} true, {derived_err} with a VM error");
    let mut keys: Vec<_> = classes.keys().cloned().collect();
    keys.sort();
    let out = std::env::var("WL_OUT").ok();
    let mut all = String::new();
    for k in &keys {
        let v = &classes[k];
        eprintln!("WLCLASS {:5} {k}", v.len());
        for x in v.iter().take(4) {
            eprintln!("WLEX     {x}");
        }
        for x in v {
            all.push_str(&format!("{k}\t{x}\n"));
        }
    }
    if let Some(p) = out {
        std::fs::write(p, all).expect("write");
    }
}

/// Pass 755: the GFF3 field labels with "plot" in them, per resource type (which templates carry a plot reference outside the
/// VarTable).
fn field_labels(
    s: aurora::gff3::Struct<'_>,
    ext: &str,
    out: &mut std::collections::HashMap<String, usize>,
) {
    use aurora::gff3::FieldType;
    for label in s.field_names() {
        if label.to_ascii_lowercase().contains("plot") {
            *out.entry(format!("{ext} {label}")).or_default() += 1;
        }
        match s.field_type(label) {
            Some(FieldType::List) => {
                if let Ok(l) = s.list(label) {
                    for c in l.iter() {
                        field_labels(c, ext, out);
                    }
                }
            }
            Some(FieldType::Struct) => {
                if let Ok(c) = s.strukt(label) {
                    field_labels(c, ext, out);
                }
            }
            _ => {}
        }
    }
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_plot_field_labels_of_the_templates() {
    let Setup { names, rm, .. } = setup("12");
    let mut out: std::collections::HashMap<String, usize> = Default::default();
    for (name, ty) in names.iter() {
        let ext = filetype::extension(*ty).trim_start_matches('.').to_string();
        if ![
            "utt", "utp", "utd", "utc", "ute", "uti", "are", "git", "utm", "uts", "utw",
        ]
        .contains(&ext.as_str())
        {
            continue;
        }
        let Ok(data) = rm.get(name, *ty) else {
            continue;
        };
        if let Ok(gff) = aurora::gff3::Gff3::parse(&data) {
            field_labels(gff.top(), &ext, &mut out);
        }
    }
    let mut v: Vec<_> = out.into_iter().collect();
    v.sort();
    for (k, n) in v {
        eprintln!("PLOTLABEL {n:6} {k}");
    }
}

/// Pass 755: every resource type of the install that holds a quest plot's GUID as text (ASCII or UTF-16), by extension:
/// the places other than scripts, dialogues and plot files a writer could hide in.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_resource_types_that_hold_a_plot_guid() {
    let Setup {
        plots, names, rm, ..
    } = setup("12");
    let guids: Vec<(String, String)> = plots
        .iter()
        .flat_map(|p| p.entries.iter())
        .map(|e| (e.guid.to_ascii_lowercase(), e.resref.clone()))
        .collect();
    let mut by_ext: std::collections::HashMap<String, (usize, std::collections::HashSet<String>)> =
        Default::default();
    for (name, ty) in names.iter() {
        let ext = filetype::extension(*ty).trim_start_matches('.').to_string();
        if [
            "ncs", "dlg", "plo", "ndb", "tlk", "dds", "tga", "mmh", "msh", "mao", "ani", "wav",
            "fsb", "bik",
        ]
        .contains(&ext.as_str())
        {
            continue;
        }
        let Ok(data) = rm.get(name, *ty) else {
            continue;
        };
        if data.len() > 8_000_000 {
            continue;
        }
        let ascii = String::from_utf8_lossy(&data).to_ascii_lowercase();
        let wide: String = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| if c[1] == 0 { c[0] as char } else { '\u{1}' })
            .collect::<String>()
            .to_ascii_lowercase();
        for (g, resref) in &guids {
            if ascii.contains(g.as_str()) || wide.contains(g.as_str()) {
                let e = by_ext.entry(ext.clone()).or_default();
                e.0 += 1;
                e.1.insert(format!("{name}->{resref}"));
            }
        }
    }
    let mut v: Vec<_> = by_ext.into_iter().collect();
    v.sort_by_key(|(k, _)| k.clone());
    for (ext, (n, ex)) in v {
        let mut ex: Vec<_> = ex.into_iter().collect();
        ex.sort();
        eprintln!("GUIDEXT {ext} {n} e.g. {:?}", &ex[..ex.len().min(3)]);
    }
}

/// Pass 788: the way into a topic. `CONV` (dialogue), `TARGET` (line) and `FROM` (comma list of lines): for each line
/// its children with their distance to the target, condition (flag or script) and once-only rule, and whether the line
/// is offered now. Prints `PATH` lines. `SLOT` (default 12).
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_way_into_a_topic() {
    let Setup {
        plots,
        names,
        mut world,
        hero,
        ..
    } = setup("12");
    let writers = dialogue_writers(&mut world, &names);
    let flag_name = |guid: &str, id: i64| flag_name_in(&plots, guid, id);
    let mut ctx = Ctx {
        world,
        hero,
        own: (String::new(), hero),
        writers,
        flag_name: &flag_name,
        plot_flags: Default::default(),
        log: Vec::new(),
    };
    let name = std::env::var("CONV").expect("CONV");
    let target: usize = std::env::var("TARGET").expect("TARGET").parse().unwrap();
    let conv = ctx.world.conversation(&name).expect("conversation");
    if let Some(&npc) = ctx
        .world
        .objects_with_tag(&format!("gen00fl_{name}"))
        .first()
    {
        ctx.own = (name.clone(), npc);
    }
    let dist = distances(&conv, target);
    if std::env::var("ROOTS").is_ok() {
        for &r in &conv.roots {
            let n = &conv.nodes[r];
            eprintln!(
                "PATH root {r} reply {} dist {:?} cond {:?} vis {}",
                n.is_reply, dist[r], n.cond, n.visibility
            );
        }
    }
    // WALK: follow the nearest child from the first FROM line down to the target
    if std::env::var("WALK").is_ok() {
        let mut at: usize = list("FROM", "")[0].parse().unwrap();
        while let Some(&next) = conv.nodes[at]
            .children
            .iter()
            .filter(|&&c| dist[c].is_some())
            .min_by_key(|&&c| dist[c])
        {
            let (why, _) = ctx.why_blocked(&conv, next);
            let a = &conv.nodes[next].action;
            eprintln!(
                "PATH walk {at} -> {next} reply {} {why} action script {:?} param {} flag {:?}",
                conv.nodes[next].is_reply,
                a.script,
                a.param,
                a.flag_use()
            );
            at = next;
        }
    }
    for from in list("FROM", "") {
        let from: usize = from.parse().unwrap();
        let n = &conv.nodes[from];
        eprintln!(
            "PATH {from}: reply {} dist {:?} cond {:?} {} vis {}",
            n.is_reply,
            dist[from],
            n.cond.script,
            ctx.why_blocked(&conv, from).0,
            n.visibility
        );
        for &c in &n.children {
            let (why, _) = ctx.why_blocked(&conv, c);
            let cn = &conv.nodes[c];
            let gate = cn
                .cond
                .flag_use()
                .map(|(g, f, w)| format!("{}={w}", (ctx.flag_name)(g, f)))
                .unwrap_or_default();
            eprintln!(
                "PATH   -> {c} reply {} dist {:?} script {:?} gate [{gate}] {why}",
                cn.is_reply, dist[c], cn.cond.script
            );
        }
    }
}

/// A world of save slot 12 standing in `goto`, with the harness's driver around it.
fn with_ctx(goto: &str, body: impl FnOnce(&mut Ctx<'_>, &dyn Fn(&str) -> String)) {
    std::env::set_var("GOTO", goto);
    let Setup {
        plots,
        names,
        mut world,
        hero,
        ..
    } = setup("12");
    let writers = dialogue_writers(&mut world, &names);
    let flag_name = |guid: &str, id: i64| flag_name_in(&plots, guid, id);
    let mut ctx = Ctx {
        world,
        hero,
        own: (String::new(), hero),
        writers,
        flag_name: &flag_name,
        plot_flags: plots
            .iter()
            .flat_map(|p| p.entries.iter())
            .map(|e| {
                (
                    e.guid.to_ascii_lowercase(),
                    e.flags.iter().map(|f| f.id).collect(),
                )
            })
            .collect(),
        log: Vec::new(),
    };
    body(&mut ctx, &|resref| guid_in(&plots, resref));
    std::env::remove_var("GOTO");
    assert!(
        ctx.world.stats().errors.is_empty(),
        "{:?}",
        ctx.world.stats().errors
    );
}

/// The companion `who` talks (its own conversation), is in the party with its IN_PARTY flag as the picker's join sets
/// it and at approval 100 (as gifts leave it); `clear` flags are put back to unset with their dialogues' once-only
/// lines unheard (the save has played those talks).
fn ready(ctx: &mut Ctx<'_>, guid_of: &dyn Fn(&str) -> String, who: &str, clear: &[(&str, i64)]) {
    let tag = format!("gen00fl_{who}");
    let npc = *ctx.world.objects_with_tag(&tag).first().expect("companion");
    let own = ctx
        .world
        .object(npc)
        .map(|o| o.conversation.clone())
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| format!("{who}_main"));
    ctx.own = (own.clone(), npc);
    ctx.world.set_follower_approval(npc, 100);
    ctx.world.join_party(npc);
    if let Some((_, in_party)) = dragonage::party::companion_camp_flags(&tag) {
        ctx.world
            .debug_set_plot_flag(&guid_of("gen00pt_party"), in_party as i32);
        let _ = ctx.run_requested();
    }
    for (plot, flag) in clear {
        let guid = guid_of(plot);
        ctx.world.plot_flags_mut().set(&guid, *flag, false);
        let writers = ctx
            .writers
            .get(&(guid.to_ascii_lowercase(), *flag))
            .cloned()
            .unwrap_or_default();
        for (name, _) in writers.iter().chain(std::iter::once(&(own.clone(), 0))) {
            let conv = ctx.world.conversation(name).expect("conversation");
            for line in conv.nodes.iter().filter(|l| l.visibility == 2) {
                ctx.world.plot_flags_mut().forget_heard(line.text.strref);
            }
        }
    }
}

/// Pass 788: the personal-quest steps that earlier passes bridged, each reached by the install's own dialogue start
/// (no `play plot`): Leliana's WANTS_NUG, Wynne's cure talk 11 and Aneirin's alive 14, Zevran's CROWS6, Oghren's
/// Felsi chain (mentioned 17, wingman 58, approaches 56, met 43, no mojo 3) at the inn and the failed quest 44 at the
/// estate. The gates found: the party must stand in the right place (Leliana's topic: an Orzammar area that is not
/// `orz5xx`; Zevran's and Oghren's 44: the Arl's estate; Oghren's wingman: `cir110ar_inn`), Wynne's flag 14 needs her
/// IN_PARTY flag, Oghren's hub needs the Orzammar plot done (`orzpt_main` 7 or 8).
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_bridged_personal_quest_steps_by_their_own_talks() {
    // Leliana: the earlier topics under her hub are spent one per talk, then node 536 sets WANTS_NUG
    with_ctx("orz200ar_commons", |ctx, guid_of| {
        ready(ctx, guid_of, "leliana", &[("genpt_leliana_main", 5)]);
        let guid = guid_of("genpt_leliana_main");
        assert!(ctx.achieve(&guid, 5, 3), "WANTS_NUG: {:?}", ctx.log);
    });
    // Wynne: the cure topic (11) and Sarel's reply (14, which reads her IN_PARTY flag)
    with_ctx("cam100ar_camp_plains", |ctx, guid_of| {
        ready(
            ctx,
            guid_of,
            "wynne",
            &[
                ("genpt_wynne_main", 3),
                ("genpt_wynne_main", 7),
                ("genpt_wynne_main", 11),
                ("genpt_wynne_main", 14),
            ],
        );
        let guid = guid_of("genpt_wynne_main");
        assert!(ctx.achieve(&guid, 11, 6), "cure topic: {:?}", ctx.log);
        assert!(ctx.achieve(&guid, 7, 6), "heard of Aneirin: {:?}", ctx.log);
        assert!(ctx.achieve(&guid, 14, 6), "Aneirin alive: {:?}", ctx.log);
    });
    // Zevran: CROWS6 under the estate root
    with_ctx("den211ar_arl_eamon_estate_1", |ctx, guid_of| {
        ready(ctx, guid_of, "zevran", &[("genpt_zevran_main", 28)]);
        let guid = guid_of("genpt_zevran_main");
        assert!(ctx.achieve(&guid, 28, 6), "CROWS6: {:?}", ctx.log);
    });
    // Oghren at the inn: the Orzammar plot done (the plot script's PLOT_DONE), then the hub, the wingman talk, Felsi
    with_ctx("cir110ar_inn", |ctx, guid_of| {
        ready(
            ctx,
            guid_of,
            "oghren",
            &[
                ("genpt_oghren_main", 17),
                ("genpt_oghren_main", 58),
                ("genpt_oghren_main", 56),
                ("genpt_oghren_main", 43),
                ("genpt_oghren_main", 57),
                ("genpt_oghren_main", 1),
                ("genpt_oghren_main", 3),
            ],
        );
        ctx.world.debug_set_plot_flag(&guid_of("orzpt_main"), 7);
        let _ = ctx.run_requested();
        let guid = guid_of("genpt_oghren_main");
        for flag in [17, 58, 56, 43] {
            assert!(ctx.achieve(&guid, flag, 8), "Oghren {flag}: {:?}", ctx.log);
        }
        assert!(ctx.achieve(&guid, 57, 8), "berserker 57: {:?}", ctx.log);
        let ending = ctx.achieve(&guid, 3, 10) || ctx.achieve(&guid, 1, 10);
        assert!(ending, "a mojo ending: {:?}", ctx.log);
    });
    // Oghren at the estate: Felsi known and met the player, not Oghren: the estate root says the quest failed
    with_ctx("den211ar_arl_eamon_estate_1", |ctx, guid_of| {
        ready(ctx, guid_of, "oghren", &[("genpt_oghren_main", 44)]);
        ctx.world.debug_set_plot_flag(&guid_of("orzpt_main"), 7);
        let guid = guid_of("genpt_oghren_main");
        for flag in [17, 50] {
            ctx.world.debug_set_plot_flag(&guid, flag);
        }
        let _ = ctx.run_requested();
        assert!(
            ctx.achieve(&guid, 44, 8),
            "FELSI_QUEST_FAILED: {:?}",
            ctx.log
        );
    });
}
