//! Conversation sweep (pass 682): every base-game `.dlg` loaded through the port's own conversation path
//! (`World::conversation`, so the blank-string marks apply), and for every line: whether its condition and action run
//! with no VM error (a world of a real save, the conversation's speaker spawned as the NPC), whether its voice-over
//! resolves (the sample the app would queue: `line_voice`, then the sound index's `voices`), whether its subtitle
//! string resolves to text, whether its speaker and listener name something the install can hold, and whether its
//! line cut loads (the named `.cut` resource, or the embedded cut's shot).
//!
//! Ignored: needs `DAO_PATH` and a COPY of a real save folder in `DAO_SAVES` (default the sample folder, read only).
//! Env: `SLOT` (default 5), `ONLY` (comma list of conversation name prefixes), `LIMIT` (conversations), `SKIP_RUN`
//! (set: skip the script runs, read only the resources).
//! Run: `DAO_PATH=... DAO_SAVES=<copy> cargo test -p origins-engine --release talk_sweep -- --ignored --nocapture`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use aurora::dao::index_dao_with_names;
use aurora::filetype;
use dragonage::area::load_area;
use dragonage::campaign::Campaign;
use dragonage::conversation::{Conversation, ConversationRunner, ScriptCallbacks, PLAYER};
use dragonage::cutscene::Cutscene;
use dragonage::das;
use dragonage::events::{Event, EventType};
use dragonage::plot::PlotFlags;
use dragonage::save_session::restore_from_tree;
use dragonage::script::funcs_sound::line_voice;
use dragonage::world::World;
use nwscript::ObjectId;

use crate::audio::{AppAudio, BusGains};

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

/// One tally per kind of check: how many lines it applied to, and how many failed.
#[derive(Default)]
struct Tally {
    checked: usize,
    failed: usize,
}

impl Tally {
    fn note(&mut self, ok: bool) -> bool {
        self.checked += 1;
        self.failed += usize::from(!ok);
        ok
    }
}

#[derive(Default)]
struct Report {
    conversations: usize,
    lines: usize,
    conds: Tally,
    /// A line's plot-flag condition read as the runner reads it (a derived flag runs its plot's script).
    flag_conds: Tally,
    /// A line's plot-flag action: the flag set and the plot's SET_PLOT script run.
    flag_actions: Tally,
    actions: Tally,
    walks: Tally,
    voices: Tally,
    silent: BTreeMap<&'static str, usize>,
    voice_why: BTreeMap<&'static str, usize>,
    /// Voiced lines by the samples a male and a female player hear: (male sample, female sample) -> lines, where the
    /// sample is "_m" or "_f" (the engine appends `_f` for a female player when that event exists, `0x7f2c2c`).
    voice_by_gender: BTreeMap<(String, String), usize>,
    /// Voice misses by hundred-thousands of the string reference (the install's later additions are unvoiced).
    voice_miss_range: BTreeMap<u32, usize>,
    /// Banks a conversation names that the install lacks, with the lines that ask for them.
    missing_banks: BTreeMap<String, usize>,
    bare_tags: BTreeMap<String, usize>,
    /// Bare tags found on an object of an area (the area), and those found nowhere.
    placed_tags: BTreeMap<String, String>,
    unplaced_tags: Vec<String>,
    subtitles: Tally,
    blank: usize,
    tags: Tally,
    named_cuts: Tally,
    embedded_cuts: Tally,
    /// Failures per conversation, by kind.
    per_conv: BTreeMap<String, BTreeMap<&'static str, usize>>,
    /// The first few examples of each failing kind.
    examples: BTreeMap<&'static str, Vec<String>>,
    /// VM error texts, by the script they name, counted.
    vm_errors: BTreeMap<String, usize>,
    /// Stage camera names made of digits (`cam2_1_2`, `1_2_1`): per name, lines spoken by the player and by an NPC.
    numbered_cameras: BTreeMap<String, [usize; 2]>,
    unimplemented: BTreeMap<String, u64>,
}

impl Report {
    fn fail(&mut self, conv: &str, kind: &'static str, what: String) {
        *self
            .per_conv
            .entry(conv.to_string())
            .or_default()
            .entry(kind)
            .or_default() += 1;
        let list = self.examples.entry(kind).or_default();
        if list.len() < 12 {
            list.push(format!("{conv}: {what}"));
        }
    }
}

fn saves_dir() -> PathBuf {
    std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").expect("HOME");
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        })
}

/// Whether the install has a blueprint or object resource of this resref (a speaker or listener the area can hold).
fn has_blueprint(rm: &aurora::resman::ResMan, resref: &str) -> bool {
    ["utc", "utp", "utd", "uts", "utt", "utw", "ute"]
        .iter()
        .filter_map(|ext| filetype::from_extension(ext))
        .any(|ty| rm.has(resref, ty))
}

/// How a line's speaker or listener tag resolves: empty and `PLAYER` are the party, a tag that is a creature
/// blueprint is spawned, anything else is a bare tag (an object some area places under a tag of its own).
fn tag_kind(rm: &aurora::resman::ResMan, tag: &str) -> &'static str {
    if tag.is_empty() {
        "empty"
    } else if tag.eq_ignore_ascii_case(PLAYER) {
        "player"
    } else if tag.eq_ignore_ascii_case("OWNER") {
        // the conversation's owner object: whoever the talk was started on
        "owner"
    } else if has_blueprint(rm, tag) {
        "blueprint"
    } else {
        "bare tag"
    }
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install and a copy of the saves in DAO_SAVES"]
fn every_base_conversation_runs_with_its_voice_subtitles_and_cuts() {
    // The app runs the world on the main thread (8 MB); the test thread's 2 MB is less
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(sweep)
        .expect("spawn")
        .join()
        .expect("the sweep");
}

fn sweep() {
    let Some(dir) = std::env::var_os("DAO_PATH") else {
        eprintln!("DAO_PATH is not set, nothing to test");
        return;
    };
    let game = PathBuf::from(dir);
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let names = Arc::new(names);

    // The world of a real save, with the hero in it
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let slot = std::env::var("SLOT").unwrap_or_else(|_| "5".into());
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

    let (mut audio, _rx) =
        AppAudio::offline(Arc::clone(&rm), Arc::clone(&names), BusGains::default());

    let dlg = filetype::from_extension("dlg").expect("the dlg type");
    let cut_ty = filetype::from_extension("cut").expect("the cut type");
    let only: Vec<String> = std::env::var("ONLY")
        .unwrap_or_default()
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let limit: usize = std::env::var("LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);
    let skip_run = std::env::var_os("SKIP_RUN").is_some();
    let mut dlgs: Vec<&String> = names
        .iter()
        .filter(|(n, t)| {
            *t == dlg
                && (only.is_empty() || only.iter().any(|p| n.to_ascii_lowercase().starts_with(p)))
        })
        .map(|(n, _)| n)
        .collect();
    // Not conversations a player meets: the test copies (`zz_`), the sound-set templates, and the Stone Prisoner's
    // (`str5`; its talk table is not in the base install)
    dlgs.retain(|n| {
        let n = n.to_ascii_lowercase();
        !(n.starts_with("zz_") || n.starts_with("soundset_template") || n.starts_with("str5"))
    });
    dlgs.sort();
    dlgs.truncate(limit);

    let mut report = Report::default();
    let started = Instant::now();
    for (done, name) in dlgs.into_iter().enumerate() {
        let Some(conv) = world.conversation(name) else {
            report.fail(name, "does not load", String::new());
            continue;
        };
        if std::env::var_os("TRACE").is_some() {
            eprintln!("talk sweep: {name}");
        }
        report.conversations += 1;
        report.lines += conv.nodes.len();
        sweep_resources(
            &mut report,
            name,
            &conv,
            &rm,
            &mut world,
            &mut audio,
            cut_ty,
        );
        if !skip_run {
            sweep_scripts(&mut report, name, &conv, &mut world, hero);
        }
        if (done + 1) % 250 == 0 {
            eprintln!(
                "talk sweep: {} conversations, {} lines, {:.0?}",
                done + 1,
                report.lines,
                started.elapsed()
            );
        }
    }
    // The bare tags: an object some area places under that tag (creature, placeable or waypoint of an area's ARE)
    let mut wanted: std::collections::BTreeSet<String> = report.bare_tags.keys().cloned().collect();
    let campaigns = dragonage::campaigns::Campaigns::discover(&game);
    for node in campaigns.playable.iter().flat_map(|c| c.areas()) {
        if wanted.is_empty() {
            break;
        }
        let Ok(area) = load_area(&rm, &node.area, &node.environment) else {
            continue;
        };
        let tags = area
            .creatures
            .iter()
            .map(|c| &c.tag)
            .chain(area.placeables.iter().map(|p| &p.tag))
            .chain(area.waypoints.iter().map(|w| &w.tag));
        for tag in tags {
            if wanted.remove(&tag.to_ascii_lowercase()) {
                report
                    .placed_tags
                    .insert(tag.to_ascii_lowercase(), node.area.clone());
            }
        }
    }
    report.unplaced_tags = wanted.into_iter().collect();
    report.tags.failed = report
        .unplaced_tags
        .iter()
        .map(|t| report.bare_tags[t])
        .sum();
    print_report(&report, started.elapsed());
}

/// The resource checks of every line of `conv`: voice-over, subtitle, speaker and listener tags, line cut.
fn sweep_resources(
    report: &mut Report,
    name: &str,
    conv: &Conversation,
    rm: &aurora::resman::ResMan,
    world: &mut World,
    audio: &mut AppAudio,
    cut_ty: u16,
) {
    for (i, line) in conv.nodes.iter().enumerate() {
        // Voice-over: the sample the app queues for the line
        match line_voice(conv, i) {
            // A line whose string is empty in the table is blank to the exe (`Line::blank_in_table`): nothing to voice
            Some(_) if line.blank_in_table => {
                *report.silent.entry("blank string").or_default() += 1;
            }
            Some((bank, str_ref)) => {
                if audio.line_has_voice(bank, str_ref) {
                    let index = audio.index();
                    let suffix = |female: bool| {
                        index
                            .voice_waves_for(bank, str_ref, female)
                            .first()
                            .map_or(String::new(), |w| {
                                w.wave.rsplit('_').next().unwrap_or("").to_string()
                            })
                    };
                    *report
                        .voice_by_gender
                        .entry((suffix(false), suffix(true)))
                        .or_default() += 1;
                }
                if !report.voices.note(audio.line_has_voice(bank, str_ref)) {
                    let stem = format!("{str_ref}_m");
                    let index = audio.index();
                    let elsewhere = index.banks_with_stem(&stem, bank);
                    let why = match (index.has_bank(bank), elsewhere.is_empty()) {
                        (false, true) => "bank not in install, sample nowhere",
                        (false, false) => "bank not in install, sample in another bank",
                        (true, true) => "sample nowhere",
                        (true, false) => "sample in another bank",
                    };
                    *report.voice_why.entry(why).or_default() += 1;
                    *report
                        .voice_miss_range
                        .entry(str_ref / 100_000)
                        .or_default() += 1;
                    if why.starts_with("bank not in install") {
                        *report
                            .missing_banks
                            .entry(format!("{bank} (in {name})"))
                            .or_default() += 1;
                    }
                    report.fail(
                        name,
                        "voice",
                        format!(
                            "line {i} bank {bank} strref {str_ref}: {why} {elsewhere:?}; the bank holds {} samples, e.g. {:?}",
                            index.bank_stems(bank).len(),
                            index.bank_stems(bank).iter().take(6).collect::<Vec<_>>()
                        ),
                    );
                }
            }
            None => {
                let why = if line.speaker.eq_ignore_ascii_case(PLAYER) {
                    "player's line"
                } else if line.no_vo_ingame {
                    "marked no voice"
                } else if line.text.strref == u32::MAX {
                    "no string"
                } else {
                    "no voice bank"
                };
                *report.silent.entry(why).or_default() += 1;
            }
        }
        // Subtitle: a string reference has text in the talk tables, or the line carries its own text
        if line.text.text.is_empty() && line.text.strref != 0 && line.text.strref != u32::MAX {
            let text = world.string_table_text(line.text.strref as i32);
            let ok = text.as_ref().is_some_and(|t| !t.is_empty());
            if line.blank_in_table {
                report.blank += 1;
            } else if !report.subtitles.note(ok) {
                report.fail(
                    name,
                    "subtitle",
                    format!("line {i} strref {}", line.text.strref),
                );
            }
        }
        // Speaker and listener: a bare tag (neither the party, the owner nor a blueprint) must be an object some area
        // places, which the sweep looks up once all conversations are read
        for tag in [&line.speaker, &line.listener] {
            if !tag.is_empty() {
                report.tags.checked += 1;
                if tag_kind(rm, tag) == "bare tag" {
                    *report
                        .bare_tags
                        .entry(tag.to_ascii_lowercase())
                        .or_default() += 1;
                }
            }
        }
        if let Some(shot) = &line.shot {
            let digits = shot.camera.trim_start_matches("cam");
            if !digits.is_empty()
                && digits
                    .split('_')
                    .all(|d| d.bytes().all(|b| b.is_ascii_digit()))
            {
                report
                    .numbered_cameras
                    .entry(shot.camera.clone())
                    .or_default()[usize::from(line.is_reply)] += 1;
            }
        }
        // Line cut: the named resource loads, or the embedded cut gave its shot
        if !line.cut_resref.is_empty() {
            let resref = line
                .cut_resref
                .rsplit_once('.')
                .map_or(line.cut_resref.as_str(), |(s, _)| s);
            let loads = rm
                .get(resref, cut_ty)
                .ok()
                .is_some_and(|d| Cutscene::parse(&d).is_ok());
            if !report.named_cuts.note(loads) {
                report.fail(name, "named cut", format!("line {i} {}", line.cut_resref));
            }
        } else if line.has_cut && !report.embedded_cuts.note(line.shot.is_some()) {
            report.fail(name, "embedded cut", format!("line {i} has no shot"));
        }
    }
}

/// The script checks of `conv`: every line's condition and action run in the world with the speaker spawned as the
/// NPC, then one walk through the real runner (first reply each time).
fn sweep_scripts(
    report: &mut Report,
    name: &str,
    conv: &Conversation,
    world: &mut World,
    hero: ObjectId,
) {
    let speaker = conv
        .nodes
        .iter()
        .find(|l| !l.is_reply && !l.speaker.is_empty())
        .map(|l| l.speaker.clone());
    let spawned = speaker
        .as_deref()
        .and_then(|s| world.spawn_cutscene_creature(s, [0.0, 0.0, 0.0]).ok());
    let npc = spawned.unwrap_or(hero);
    for (i, line) in conv.nodes.iter().enumerate() {
        if let Some((guid, flag, _)) = line.cond.flag_use() {
            let before = Snapshot::take(world);
            dragonage::script::funcs_plot::plot_flag_value(world, guid, flag);
            let ok = before.finish(report, world, &format!("flag {guid}:{flag}"));
            if !report.flag_conds.note(ok) {
                report.fail(name, "flag condition", format!("line {i} {guid}:{flag}"));
            }
        }
        if let Some((guid, flag, value)) = line.action.flag_use() {
            let before = Snapshot::take(world);
            Scripts { world, npc, hero }
                .plot_flags()
                .set(guid, flag, value);
            Scripts { world, npc, hero }.plot_set(guid, flag, value);
            let ok = before.finish(report, world, &format!("flag {guid}:{flag}"));
            if !report.flag_actions.note(ok) {
                report.fail(name, "flag action", format!("line {i} {guid}:{flag}"));
            }
        }
        if !line.cond.script.is_empty() {
            let before = Snapshot::take(world);
            let mut cb = Scripts { world, npc, hero };
            cb.condition(&line.cond.script, line.cond.param);
            let ok = before.finish(report, world, &line.cond.script);
            if !report.conds.note(ok) {
                report.fail(name, "condition", format!("line {i} {}", line.cond.script));
            }
        }
        if !line.action.script.is_empty() {
            let before = Snapshot::take(world);
            let mut cb = Scripts { world, npc, hero };
            cb.action(&line.action.script, line.action.param);
            let ok = before.finish(report, world, &line.action.script);
            if !report.actions.note(ok) {
                report.fail(name, "action", format!("line {i} {}", line.action.script));
            }
        }
    }
    // The real runner, walked: the first reply at each step
    let before = Snapshot::take(world);
    {
        let mut cb = Scripts { world, npc, hero };
        let mut runner = ConversationRunner::new(conv, &mut cb);
        if runner.start().is_some() {
            for _ in 0..300 {
                let Some(&pick) = runner.replies().first() else {
                    break;
                };
                if runner.choose(pick).is_err() {
                    break;
                }
            }
        }
        runner.end();
    }
    let walked = before.finish(report, world, "(walk)");
    if !report.walks.note(walked) {
        report.fail(name, "walk", String::new());
    }
    if let Some(id) = spawned {
        world.destroy_object(id);
    }
}

/// The VM error count before a script ran.
struct Snapshot {
    errors: usize,
    unimplemented: BTreeMap<String, u64>,
}

impl Snapshot {
    fn take(world: &World) -> Snapshot {
        Snapshot {
            errors: world.stats().errors.len(),
            unimplemented: world.stats().unimplemented.clone(),
        }
    }

    /// Whether the run since `self` had no VM error; the errors and the routines the host lacks are tallied.
    fn finish(self, report: &mut Report, world: &World, what: &str) -> bool {
        let stats = world.stats();
        for e in &stats.errors[self.errors..] {
            let key = e.chars().take(110).collect::<String>();
            *report
                .vm_errors
                .entry(format!("{what}: {key}"))
                .or_default() += 1;
        }
        for (routine, n) in &stats.unimplemented {
            let was = self.unimplemented.get(routine).copied().unwrap_or(0);
            if *n > was {
                *report.unimplemented.entry(routine.clone()).or_default() += n - was;
            }
        }
        stats.errors.len() == self.errors
    }
}

fn print_report(r: &Report, elapsed: std::time::Duration) {
    let row = |label: &str, t: &Tally| {
        eprintln!(
            "TALKSWEEP {label:<28} checked {:>7}  failed {:>6}",
            t.checked, t.failed
        )
    };
    eprintln!(
        "TALKSWEEP {} conversations, {} lines, {:.0?}",
        r.conversations, r.lines, elapsed
    );
    row("condition scripts run", &r.conds);
    row("action scripts run", &r.actions);
    row("flag conditions read", &r.flag_conds);
    row("flag actions (SET_PLOT)", &r.flag_actions);
    row("runner walks", &r.walks);
    row("voice-over resolves", &r.voices);
    for (why, n) in &r.silent {
        eprintln!("TALKSWEEP   no voice asked for: {why}: {n}");
    }
    eprintln!(
        "TALKSWEEP voiced lines by (male hero, female hero) sample suffix: {:?}",
        r.voice_by_gender
    );
    for (why, n) in &r.voice_why {
        eprintln!("TALKSWEEP   voice miss: {why}: {n}");
    }
    row("subtitle string resolves", &r.subtitles);
    eprintln!("TALKSWEEP   lines blank in the table: {}", r.blank);
    row("speaker, listener resolve", &r.tags);
    row("named line cut loads", &r.named_cuts);
    row("embedded line cut has shot", &r.embedded_cuts);
    eprintln!(
        "TALKSWEEP voice misses by strref/100000: {:?}",
        r.voice_miss_range
    );
    eprintln!(
        "TALKSWEEP bare tags: {} distinct, {} placed by an area, {} nowhere: {:?}",
        r.bare_tags.len(),
        r.placed_tags.len(),
        r.unplaced_tags.len(),
        r.unplaced_tags
    );
    let mut banks: Vec<_> = r.missing_banks.iter().collect();
    banks.sort_by_key(|a| std::cmp::Reverse(*a.1));
    for (bank, n) in banks.iter().take(40) {
        eprintln!("TALKSWEEP missing bank x{n}: {bank}");
    }
    let mut bare: Vec<_> = r.bare_tags.iter().collect();
    bare.sort_by_key(|a| std::cmp::Reverse(*a.1));
    for (tag, n) in bare.iter().take(40) {
        eprintln!("TALKSWEEP bare tag x{n}: {tag}");
    }
    let mut worst: Vec<(usize, &String, &BTreeMap<&'static str, usize>)> = r
        .per_conv
        .iter()
        .map(|(n, k)| (k.values().sum::<usize>(), n, k))
        .collect();
    worst.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (total, name, kinds) in worst.iter().take(25) {
        eprintln!("TALKSWEEP worst {total:>5} {name}: {kinds:?}");
    }
    for (kind, list) in &r.examples {
        for e in list {
            eprintln!("TALKSWEEP example {kind}: {e}");
        }
    }
    let mut cams: Vec<_> = r.numbered_cameras.iter().collect();
    cams.sort_by_key(|(_, n)| std::cmp::Reverse(n[0] + n[1]));
    for (cam, [npc, player]) in cams.iter().take(30) {
        eprintln!("TALKSWEEP numbered camera {cam}: NPC lines {npc}, player lines {player}");
    }
    let mut errors: Vec<_> = r.vm_errors.iter().collect();
    errors.sort_by_key(|a| std::cmp::Reverse(*a.1));
    for (e, n) in errors.iter().take(40) {
        eprintln!("TALKSWEEP vm error x{n}: {e}");
    }
    let mut missing: Vec<_> = r.unimplemented.iter().collect();
    missing.sort_by_key(|a| std::cmp::Reverse(*a.1));
    for (routine, n) in missing.iter().take(30) {
        eprintln!("TALKSWEEP unimplemented routine x{n}: {routine}");
    }
}
