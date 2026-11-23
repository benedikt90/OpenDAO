//! The creature AI sweep (pass 684): every creature blueprint placed in a base-game area, run through one AI tick of
//! the engine's own path (perception, `UpdateThreatTable`, the scripts' `ai_main` target choice) beside a hostile party
//! member, with the result recorded per AI kind. Install-backed and ignored, like the other `*_real` tests.
//!
//! The AI kind of a creature is what the engine reads to pick its behaviour: the blueprint's `EventScript` (the
//! creature's own event script; `creature_core` for most), `Package` (the `packages_base` row, whose class and
//! `Strategy` build the stats and the tactic list), `PackageAI` (the number `rules_core` tests at 0x1E0A, 0x2B5F, 0x11E7C and
//! 0x271BB for the special rounds), the creature's `AI_BEHAVIOR` property (an `aibehaviors` row, 18), the size of its
//! tactic list after the spawn script has run, and whether `AI_CUSTOM_AI_ACTIVE` is set (`rules_core` then runs event
//! 1016, the creature script's own round, instead of the default round 0x20DF1).
//!
//! The test world has no area geometry, so "can be walked" means the walk made progress: the foe closed on its target,
//! or its target was hurt, or it cast. A creature stuck on a route is the area's matter (`ai_sweep_stuck_attack` is the
//! ridge case, in a real area).
//!
//! Run: `DAO_PATH=... cargo test -p dragonage --release --lib ai_sweep -- --ignored --nocapture` (about 40 s for the
//! 2191 blueprints). `AI_SWEEP_ONLY=a,b,c*` runs only those blueprints (a trailing `*` is a prefix);
//! `AI_SWEEP_VERBOSE=resref` prints that creature's state every second.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use aurora::erf::Archive;
use aurora::gff3::Gff3;
use nwscript::ObjectId;

use crate::actions::Body;
use crate::rules::tables::{AI_BEHAVIOR, HEALTH};
use crate::spawn::Placement;
use crate::world::{object_type, World};

/// How the sweep sees one creature after its AI ticked.
#[derive(Debug, Default, Clone)]
struct Outcome {
    /// New VM errors while the creature was alive.
    errors: Vec<String>,
    /// The creature chose a target (an attack record, or an Attack or Ability command at the head of its queue).
    picked: bool,
    /// ... and the target is a party member.
    party_target: bool,
    /// The blueprint's `Combatant` (1 = a non-combatant: `rules_core` 0x20DF1 leaves the round at once).
    combatant: i32,
    /// VM faults the engine worked around while the creature was alive (an out-of-range array read and the like).
    warnings: u64,
    /// The creature perceived the party member at some tick.
    perceived: bool,
    /// The walk made progress (closed in, hurt the target, cast, or had a swing out).
    progressed: bool,
    /// The creature was dead at the end (the party member's blows).
    died: bool,
}

/// `PackageAI` of the civilians: `rules_core` 0x1E0A calls its own handler (0x3A6FC) for it, and they do not fight.
const CIVILIAN_PACKAGE_AI: i32 = 10130;

/// The combatants that do not fight a hostile party member in the test world, each by its own script's rule (pass 684):
/// the three NPCs and the Broodmother's tentacles run a custom round (event 1016 with `AI_CUSTOM_AI_ACTIVE`) that waits
/// for the plot to start it, and the two cutscene actors have event scripts of their own with no combat at all.
const SCRIPTED_WAITERS: [&str; 7] = [
    "den300cr_saritor:",
    "den300cr_veras:",
    "den500cr_upperwatch:",
    "orz550cr_bmother_tentacle:",
    "orz550cr_bmother_tent_block:",
    "cir240cr_irving:",
    "orz540cr_spirit_app_head:",
];

/// What identifies an AI kind.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Kind {
    event_script: String,
    package: i32,
    package_ai: i32,
    behavior: i32,
    tactics: usize,
    /// The creature's `AI_CUSTOM_AI_ACTIVE` local after its spawn (0 = the default round).
    custom_active: i32,
    /// What the creature's own event script holds of the custom AI (see [`script_markers`]).
    markers: String,
}

pub(crate) fn game_dir() -> PathBuf {
    PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"))
}

/// Every creature blueprint named by a `CreatureList` of a base-game area, with how many entries name it. The base
/// areas are `designerareas.erf` of the base module; the DLC and promo areas live in other packages and are not read.
fn placed_blueprints() -> BTreeMap<String, usize> {
    let path = game_dir().join("modules/single player/data/designerareas.erf");
    let archive = Archive::open_path(&path).expect("designerareas.erf");
    let are = aurora::filetype::from_extension("are").expect("are");
    let mut found = BTreeMap::new();
    for entry in archive.resources().iter().filter(|e| e.type_id == are) {
        let bytes = archive.read(entry.index).expect("read an area");
        let Ok(gff) = Gff3::parse_expecting(&bytes, u32::from_be_bytes(*b"ARE ")) else {
            continue;
        };
        let top = gff.top();
        if !top.has_field("CreatureList") {
            continue;
        }
        let list = top.list("CreatureList").expect("CreatureList");
        for e in list.iter() {
            if let Ok(Some(template)) = e.get_string("TemplateResRef") {
                *found.entry(template.to_lowercase()).or_insert(0) += 1;
            }
        }
    }
    found
}

pub(crate) fn world() -> World {
    let (rm, names) = index_dao_with_names(&game_dir()).expect("index the install");
    let mut world = World::new(Arc::new(rm));
    world.set_resource_names(&names);
    world.ensure_module();
    world.set_difficulty(1);
    world.set_perception(true);
    world
}

pub(crate) fn place(x: f32) -> Placement {
    Placement {
        area: None,
        position: [x, 0.0, 0.0],
        orientation: [0.0, 0.0, 0.0, 1.0],
    }
}

impl World {
    /// Whom the creature's head command aims at: an attack or an ability on someone, or an ability on a place (a
    /// breath or a blast at a point), which counts as aimed at a party member within 6 m of it.
    fn head_aim(&self, id: ObjectId, party: &[ObjectId]) -> Option<(ObjectId, bool)> {
        let head = self.current_command(id)?;
        let cmd = head.borrow();
        let near = |at: [f32; 3]| {
            party.iter().copied().find(|&p| {
                self.object(p)
                    .is_some_and(|o| (o.position[0] - at[0]).hypot(o.position[1] - at[1]) < 6.0)
            })
        };
        match &cmd.body {
            Body::Attack { target } => Some((*target, party.contains(target))),
            Body::Ability(a) if a.target.0 != 0 && a.target != id => {
                Some((a.target, party.contains(&a.target)))
            }
            Body::Ability(a) => a.location.and_then(near).map(|p| (p, true)),
            _ => None,
        }
    }
}

/// A creature's integer local, as `GetLocalInt` answers it.
pub(crate) fn local_int(w: &mut World, id: ObjectId, name: &str) -> i32 {
    use crate::script::host::{testing::invoke, DaHost};
    use nwscript::Variable;
    let mut h = DaHost::dao(w);
    match invoke(
        &mut h,
        "GetLocalInt",
        vec![Variable::Object(id), Variable::String(name.into())],
    ) {
        Variable::Int(n) => n,
        _ => 0,
    }
}

/// The creature's own event script says whether it takes part in the custom AI: the names and event numbers its
/// disassembly holds (`AI_CUSTOM_AI_ACTIVE`, event 1016, the 5000x user events).
fn script_markers(w: &World, script: &str) -> BTreeSet<String> {
    let mut marks = BTreeSet::new();
    let Some(ncs) = aurora::filetype::from_extension("ncs") else {
        return marks;
    };
    let Ok(bytes) = w.resources.get(script, ncs) else {
        return marks;
    };
    let text = nwscript::disasm::disassemble(&bytes);
    if text.contains("\"AI_CUSTOM_AI_ACTIVE\"") {
        marks.insert("AI_CUSTOM_AI_ACTIVE".to_string());
    }
    for line in text
        .lines()
        .filter(|l| l.contains("CONST") && l.contains(" int "))
    {
        if let Some(n) = line
            .split_whitespace()
            .last()
            .and_then(|n| n.parse::<i32>().ok())
        {
            if n == 1016 || (50000..50100).contains(&n) {
                marks.insert(n.to_string());
            }
        }
    }
    marks
}

/// Spawn `resref` 8 m from the party member `bait`, make the groups hostile, tick `seconds`, and report.
fn probe(w: &mut World, resref: &str, seconds: f32) -> Option<(Kind, Outcome)> {
    // A new party member for each probe: a foe that downs the old one would leave the next with nobody to fight.
    let bait = w
        .spawn(object_type::CREATURE, "gen00fl_alistair", "", place(0.0))
        .expect("a party member");
    w.join_party(bait);
    w.set_tactics_enabled(bait, false);
    let errors_before = w.stats().errors.len();
    let warnings_before = w.stats().warnings;
    let casts_before = w.abilities.casts;
    let foe = w
        .spawn(object_type::CREATURE, resref, "", place(8.0))
        .ok()?;
    // The spawn script runs on the first tick and may change the creature's group (the militia do), so the groups are
    // made hostile after it.
    w.tick(0.1);
    // The party stands in group 0. A creature whose blueprint puts it in the party's own group (the militia, the
    // knights: plots turn them hostile with SetGroupId) is moved to the monsters' group 1 for the probe.
    let mine = w.debug_group_of(bait);
    if w.debug_group_of(foe) == mine {
        w.script.state.cache_group(foe, mine + 1);
    }
    let theirs = w.debug_group_of(foe);
    w.debug_set_group_hostility(mine, theirs, true);
    w.debug_set_group_hostility(theirs, mine, true);
    // In range of the creature's own perception class (`ranges.gda`; classes 14 and 15 see less than 8 m).
    let at = (w.perception_range(foe) * 0.7).clamp(2.0, 8.0);
    if let Some(o) = w.object_mut(foe) {
        o.position[0] = at;
    }
    let event_script = w
        .object(foe)
        .and_then(|o| o.script.clone())
        .unwrap_or_default();
    let kind = Kind {
        event_script: event_script.clone(),
        package: w.blueprint_int(foe, "Package"),
        package_ai: w.blueprint_int(foe, "PackageAI"),
        behavior: w.rules.base(foe, AI_BEHAVIOR) as i32,
        tactics: w.ai.tactics(foe).iter().filter(|t| t.enabled).count(),
        custom_active: local_int(w, foe, "AI_CUSTOM_AI_ACTIVE"),
        markers: script_markers(w, &event_script)
            .into_iter()
            .collect::<Vec<_>>()
            .join(","),
    };
    let start = |w: &World| w.object(foe).map(|o| o.position[0]).unwrap_or(at);
    let health = |w: &mut World| w.rules.current(bait, HEALTH);
    let bait_health = health(w);
    let mut out = Outcome {
        combatant: w.blueprint_int(foe, "Combatant"),
        ..Outcome::default()
    };
    let mut closest = start(w);
    let mut farthest = closest;
    let mut swung = false;
    let party = w.party();
    let verbose = std::env::var("AI_SWEEP_VERBOSE").is_ok_and(|v| v == resref);
    for step in 0..(seconds * 10.0) as usize {
        w.tick(0.1);
        if w.is_dead(foe) {
            out.died = true;
            break;
        }
        out.perceived |= w.ai.perceives(foe, bait);
        swung |= w.activity(foe).swings;
        farthest = farthest.max(w.object(foe).map(|o| o.position[0]).unwrap_or(farthest));
        closest = closest.min(w.object(foe).map(|o| o.position[0]).unwrap_or(closest));
        if verbose && step % 10 == 9 {
            let o = w.object(foe);
            eprintln!(
                "  {resref} t={:.1} pos {:?} active {:?} static {:?} head {:?} record {:?} threat {:?} hostile {}",
                (step + 1) as f32 / 10.0,
                o.map(|o| o.position),
                o.map(|o| o.active),
                o.map(|o| o.static_creature),
                w.current_command(foe).map(|c| c.borrow().ty),
                w.attack_target_record(foe),
                w.ai.threat_ranked(foe),
                w.is_hostile_to(foe, bait)
            );
        }
        let aim = w
            .head_aim(foe, &party)
            .or_else(|| w.attack_target_record(foe).map(|t| (t, party.contains(&t))));
        if let Some((_, in_party)) = aim {
            out.picked = true;
            out.party_target |= in_party;
        }
        // A creature that waits or casts on itself (the dragons' state machines) has still chosen: the party member is
        // in its threat table, which the scripts' target choice reads.
        if w.ai
            .threat_ranked(foe)
            .iter()
            .any(|(t, _)| party.contains(t))
        {
            out.picked = true;
            out.party_target = true;
        }
    }
    out.progressed = swung
        || closest < at - 0.5
        || farthest > at + 0.5
        || health(w) < bait_health
        || w.abilities.casts > casts_before;
    out.warnings = w.stats().warnings - warnings_before;
    out.errors = w.stats().errors[errors_before.min(w.stats().errors.len())..].to_vec();
    w.destroy_object(foe);
    w.destroy_object(bait);
    Some((kind, out))
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn every_placed_creature_ai_kind_ticks_through_the_engine_path() {
    let placed = placed_blueprints();
    assert!(placed.len() > 500, "only {} blueprints", placed.len());
    let mut w = world();
    let mut per_kind: BTreeMap<Kind, Vec<(String, Outcome)>> = BTreeMap::new();
    let mut skipped = Vec::new();
    let only = std::env::var("AI_SWEEP_ONLY").unwrap_or_default();
    for resref in placed.keys() {
        if !only.is_empty()
            && !only.split(',').any(|o| match o.strip_suffix('*') {
                Some(prefix) => resref.starts_with(prefix),
                None => o == resref,
            })
        {
            continue;
        }
        let Some((kind, out)) = probe(&mut w, resref, 6.0) else {
            skipped.push(resref.clone());
            continue;
        };
        let entry = per_kind.entry(kind).or_default();
        entry.push((resref.clone(), out));
    }
    eprintln!(
        "AI sweep: {} blueprints placed in the base areas, {} kinds, {} did not spawn: {skipped:?}",
        placed.len(),
        per_kind.len(),
        skipped.len()
    );
    eprintln!("event_script package package_ai behavior tactics custom | n err picked party progressed died");
    let mut failures = Vec::new();
    let mut civilians = 0;
    let mut faulty = Vec::new();
    for (kind, list) in &per_kind {
        let n = list.len();
        let count = |f: &dyn Fn(&Outcome) -> bool| list.iter().filter(|(_, o)| f(o)).count();
        eprintln!(
            "{:28} {:3} {:6} {:2} {:2} {} | {n:3} {:3} {:3} {:3} {:3} {:3} {}",
            kind.event_script,
            kind.package,
            kind.package_ai,
            kind.behavior,
            kind.tactics,
            kind.custom_active,
            count(&|o| !o.errors.is_empty()),
            count(&|o| o.picked),
            count(&|o| o.party_target),
            count(&|o| o.progressed),
            count(&|o| o.died),
            kind.markers
        );
        for (resref, o) in list {
            let seen = if o.perceived {
                "perceived"
            } else {
                "not perceived"
            };
            if o.warnings > 0 {
                faulty.push(format!(
                    "{resref} ({}): {} warnings",
                    kind.event_script, o.warnings
                ));
            }
            if !o.errors.is_empty() {
                failures.push(format!("{resref}: VM error {:?}", o.errors));
            } else if o.combatant == 1 || kind.package_ai == CIVILIAN_PACKAGE_AI {
                // A non-combatant leaves the round at once (rules_core 0x20DF1): it is expected to do nothing.
                civilians += 1;
                if o.progressed {
                    failures.push(format!("{resref}: non-combatant fights ({seen})"));
                }
            } else if !o.picked {
                failures.push(format!("{resref}: no target ({seen})"));
            } else if !o.party_target {
                failures.push(format!("{resref}: target outside the party"));
            } else if !o.progressed && !o.died {
                failures.push(format!("{resref}: picked a target, no progress ({seen})"));
            }
        }
    }
    eprintln!("{civilians} non-combatants ran without errors");
    let stats = w.stats();
    eprintln!(
        "unimplemented routines hit: {:?}; {} warnings: {:?}",
        stats.unimplemented, stats.warnings, stats.warning_texts
    );
    eprintln!(
        "{} creatures ran a script past a worked-around VM fault:",
        faulty.len()
    );
    for f in faulty.iter().take(40) {
        eprintln!("  {f}");
    }
    eprintln!("{} failures:", failures.len());
    for f in &failures {
        eprintln!("  {f}");
    }
    assert!(stats.unimplemented.is_empty(), "unimplemented routines hit");
    let unexpected: Vec<_> = failures
        .iter()
        .filter(|f| !SCRIPTED_WAITERS.iter().any(|name| f.starts_with(name)))
        .collect();
    assert!(unexpected.is_empty(), "unexpected failures: {unexpected:?}");
}

/// The staff swing of a mage is the script's 0.3 s alone (pass 684): the attack command (type 1, 0x7a87c0) lasts the
/// attack record's `+0x64` (SetAttackDuration), and the aim loop `+0x60` that `rules_core` also sets (0x16AF7) is the
/// total of a command type nothing queues for an attack. Round 108 had added the aim: 0.4 s.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn a_staff_mage_swings_for_the_scripts_attack_duration() {
    use crate::rules::combat::Action;
    let mut w = world();
    let mage = w
        .spawn(object_type::CREATURE, "gen00fl_morrigan", "", place(0.0))
        .expect("mage");
    w.join_party(mage);
    let foe = w
        .spawn(object_type::CREATURE, "hurlock_axe", "", place(3.0))
        .expect("foe");
    assert!(w.start_attack(mage, foe));
    let Some(Action::Attack { remaining, .. }) = w.rules.creatures[&mage].action else {
        panic!("no swing out");
    };
    assert!(
        (remaining - 0.3).abs() < 1e-5,
        "a staff swing lasts {remaining} s"
    );
}

/// Ranged creatures keep their distance (pass 748): a hostile archer or mage put 2 m from a party member walks away from
/// it, by the scripts' own tactic branches (`CommandMoveAwayFromObject` sites of `rules_core`: 0x215C1, 0x21A78, 0x29A45,
/// 0x29B48, 0x350B5, 0x3A774, 0x3A873) that the engine path runs; no engine rule makes it. The test prints, per blueprint,
/// the farthest the foe got from the bait in 8 s and whether it shot or cast, and asserts that at least one retreated. The
/// exe's own retreat rule was not read: which blueprints kite is what the scripts decide (GUESSED to be the original's).
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn ranged_enemies_walk_away_from_a_party_member_that_closes_in() {
    let mut w = world();
    let mut retreated = Vec::new();
    for resref in [
        "bandit_human_archer",
        "bhn200cr_howe_archer",
        "bhn200cr_howe_mage",
        "cir210cr_blood_mage_01",
        "cir330cr_mage_1",
        "arl220cr_circle_mage",
    ] {
        let bait = w
            .spawn(object_type::CREATURE, "gen00fl_alistair", "", place(0.0))
            .expect("a party member");
        w.join_party(bait);
        w.set_tactics_enabled(bait, false);
        let Ok(foe) = w.spawn(object_type::CREATURE, resref, "", place(2.0)) else {
            eprintln!("{resref}: not spawnable");
            w.destroy_object(bait);
            continue;
        };
        w.tick(0.1);
        let (mine, theirs) = (w.debug_group_of(bait), w.debug_group_of(foe));
        if mine == theirs {
            w.script.state.cache_group(foe, mine + 1);
        }
        let theirs = w.debug_group_of(foe);
        w.debug_set_group_hostility(mine, theirs, true);
        w.debug_set_group_hostility(theirs, mine, true);
        if let Some(o) = w.object_mut(foe) {
            o.position[0] = 2.0;
        }
        let casts = w.abilities.casts;
        let mut far = 2.0f32;
        let mut shot = false;
        for _ in 0..80 {
            w.tick(0.1);
            if w.is_dead(foe) {
                break;
            }
            shot |= w.activity(foe).swings;
            far = far.max(w.object(foe).map_or(far, |o| o.position[0]));
        }
        let cast = w.abilities.casts > casts;
        eprintln!("{resref}: farthest {far:.1} m from the bait, shot {shot}, cast {cast}");
        if far > 4.0 {
            retreated.push(resref);
        }
        w.destroy_object(foe);
        w.destroy_object(bait);
    }
    assert!(
        !retreated.is_empty(),
        "no ranged foe walked away from a party member 2 m off"
    );
}
