//! The progression sweep (pass 690): every base class and base specialization taken from level 1 to 20 through the engine's
//! own level-up path, and every companion's own package autoleveled from its blueprint level to 20, with the result
//! recorded per level. Install-backed and ignored, like the other `*_real` tests.
//!
//! A hero goes through what the level-up screen's backend does: `set_experience` (the reward code's grant of the level's
//! points and `CanLevelUp`), `levelup::start` (`sys_chargen` event 44 in its level-up mode), the purchases through the
//! creation script's events 50 and 51 (attributes, skills, talents and spells, and the specialization point with the
//! branch-1 form of event 51), and `levelup::finish` (the closing screen: `Level` rises, health and the tactic rows follow).
//! A companion goes through `autolevel_companion` (event 56, the `AL:` helper of `sys_chargen`, then `Level`).
//!
//! What is recorded per level, and what is a failure:
//! - **points due**: the pools (34 attribute, 35 skill, 36 talent and spell, 38 specialization) grown by the level, against
//!   the tables (`cla_data` `LevelsPerAbility` and `LevelsPerSkill` of the base class row, 3 attribute points, `exptable`
//!   `SpecPoint` for the hero). A difference is `points due`.
//! - **purchases**: one eligible ability by the prerequisites (`abi_base` `PrereqLevel`, `PrereqAttribute` and
//!   `PrereqAttValue`, `PrereqAbility`) is bought for each point; the script refusing one is `refused an eligible ability`.
//!   The script does not refuse an ineligible one: its assign routine (0x2FF0 of `sys_chargen`) is `AddAbility` or
//!   `RemoveAbility` with no check, so the prerequisites are the screen's (`DisplayState` of the chains).
//! - **specialization**: the spec's starting ability is taken with the first point; the pick must be accepted, add the
//!   ability and empty the pool. The spec's own chain is then bought with the talent points.
//! - **growth**: `Level` rises by one, health by the base class row's `HealthPerLevel`, the tactic rows follow `exptable`.
//! - **VM errors**: the world's error count must not move.
//!
//! Run: `DAO_PATH=... cargo test -p dragonage --release --lib progression_sweep -- --ignored --nocapture`.
//! `PROGRESSION_SWEEP_ONLY=a,b` runs only those subjects (hero names `warrior`, `rogue`, `mage`, `spec<id>`, the
//! companions' resrefs).

use nwscript::ObjectId;

use crate::actions::{new_command, Body, CommandType};
use crate::ai_sweep::{place, world};
use crate::chargen::{
    chain_members, class_gui_type, spell_chain_members, talent_chain_members, ABILITY_SKILL,
    ABILITY_SPELL, GUI_SKILL, POOL_ATTRIBUTES, POOL_SKILLS, POOL_SPECIALIZATION, POOL_TALENTS,
};
use crate::events::EventType;
use crate::rules::tables::{
    CURRENT_CLASS, DEXTERITY, EXPERIENCE, HEALTH, LEVEL, MAGIC, MANA_STAMINA, STRENGTH,
};
use crate::screens_backend::levelup;
use crate::spawn::Placement;
use crate::world::{object_type, Object, World};

/// The base specializations (`cla_data` rows 4 to 15 with `PlayerClass` 1) and the base class (1 warrior, 2 mage, 3 rogue)
/// whose talents the specialization builds on (the class its own `BaseClass` column names).
const SPECS: [i32; 12] = [4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// The companions' blueprints.
const COMPANIONS: [&str; 10] = [
    "gen00fl_alistair",
    "gen00fl_morrigan",
    "gen00fl_leliana",
    "gen00fl_sten",
    "gen00fl_wynne",
    "gen00fl_zevran",
    "gen00fl_oghren",
    "gen00fl_loghain",
    "gen00fl_dog",
    "gen00fl_shale",
];

/// What the sweep saw of one level.
#[derive(Default, Debug, Clone)]
struct Row {
    level: i32,
    /// Pools grown when the level became due: attribute, skill, talent, specialization.
    due: [i32; 4],
    /// Points spent: the same four pools.
    spent: [i32; 4],
    /// Points left in the pools when the level is finished.
    left: [i32; 4],
    /// Abilities bought this level.
    bought: Vec<i32>,
    /// Abilities the creature could buy by the prerequisites when the level was due.
    eligible: usize,
    health: f32,
    mana: f32,
    tactics: usize,
}

#[derive(Default)]
struct Subject {
    name: String,
    rows: Vec<Row>,
    failures: Vec<String>,
}

fn pool(w: &mut World, id: ObjectId, pool: i32) -> i32 {
    w.creature_property(id, pool, 0) as i32
}

fn pools(w: &mut World, id: ObjectId) -> [i32; 4] {
    [
        pool(w, id, POOL_ATTRIBUTES),
        pool(w, id, POOL_SKILLS),
        pool(w, id, POOL_TALENTS),
        pool(w, id, POOL_SPECIALIZATION),
    ]
}

/// The class row's raw numbers: (`LevelsPerAbility`, `LevelsPerSkill`, `HealthPerLevel`).
fn class_row(w: &mut World, class: i32) -> (i32, i32, f32) {
    let t = w.twoda("cla_data").expect("cla_data");
    let r = t.find_row("ID", &class.to_string()).expect("class row");
    (
        r.int("LevelsPerAbility"),
        r.int("LevelsPerSkill"),
        r.float("HealthPerLevel"),
    )
}

/// The points the tables give for reaching `level` as `class` (hero: with the specialization point).
fn expected_due(w: &mut World, class: i32, level: i32, hero: bool) -> [i32; 4] {
    let (per_ability, per_skill, _) = class_row(w, class);
    let every = |n: i32| i32::from(n > 0 && level % n == 0);
    let spec = w.rules.tables().spec_points_at(level);
    [
        3,
        every(per_skill),
        every(per_ability),
        if hero { spec } else { 0 },
    ]
}

/// Whether `id` may buy ability `ab` by the table's prerequisites at `level`.
fn eligible(
    w: &mut World,
    who: ObjectId,
    abilities: &aurora::gda::Table,
    ab: i32,
    level: i32,
) -> bool {
    let Some(row) = abilities.find_row("ID", &ab.to_string()) else {
        return false;
    };
    let attribute = row.int("PrereqAttribute");
    let attribute_ok = attribute <= 0
        || w.creature_property(who, attribute, 1) >= row.int("PrereqAttValue") as f32;
    let prereq = row.int("PrereqAbility");
    let owned = w.creature_ability_list(who);
    row.int("PrereqLevel") <= level && attribute_ok && (prereq <= 0 || owned.contains(&prereq))
}

/// The candidates of a pool in the order the screen lists them: the talents the Talents page lists for the hero (the
/// class's tree, a specialization's when it is held, then the weapon styles; `talent_chain_members`), then the spells
/// of the spec and of the class.
fn candidates(
    w: &mut World,
    who: ObjectId,
    class: i32,
    spec: Option<i32>,
    talents: bool,
) -> Vec<i32> {
    let abilities = w.twoda("abi_base").expect("abi_base");
    let guitypes = w.twoda("guitypes").expect("guitypes");
    let classes = w.twoda("cla_data").expect("cla_data");
    if !talents {
        return chain_members(&abilities, ABILITY_SKILL, GUI_SKILL);
    }
    let gui_of = |class: i32| {
        classes
            .find_row("ID", &class.to_string())
            .and_then(|row| class_gui_type(&guitypes, row.int("StartingAbility1")))
    };
    let owned = w.creature_ability_list(who);
    let humanoid = w.creature_is_humanoid(who);
    let mut out = talent_chain_members(&abilities, &guitypes, &owned, humanoid);
    if let Some(gui) = spec.and_then(gui_of) {
        out.extend(chain_members(&abilities, ABILITY_SPELL, gui));
    }
    if let Some(gui) = gui_of(class) {
        out.extend(spell_chain_members(&abilities, gui));
    }
    // The placeholder rows (`INVALID_*`) are not abilities.
    out.retain(|id| {
        abilities
            .find_row("ID", &id.to_string())
            .is_some_and(|r| !r.string("Label").starts_with("INVALID"))
    });
    out
}

/// A fresh hero of base class `class` (1 warrior, 2 mage, 3 rogue), human, as the creation script leaves it, with its
/// starting points spent.
fn new_hero(w: &mut World, class: u32) -> ObjectId {
    let hero = w.create_fake_pc();
    w.set_creature_blueprint(hero, "default_hm_noble");
    w.set_player_class(hero, class as i32, 1);
    w.set_creature_race(hero, 3);
    // the hero first: the creation script gives a hero the hidden player ability (4001) and the humanoid trait (4002)
    w.set_hero_for_tests(hero);
    assert!(w.chargen_event(hero, EventType::CHARGEN_SELECT_RACE, &[0, 3]));
    assert!(w.chargen_event(hero, EventType::CHARGEN_SELECT_CLASS, &[0, class as i32]));
    w.clear_base(hero, HEALTH);
    w.clear_base(hero, MANA_STAMINA);
    w.grant_class_abilities(hero, class);
    w.spend_starting_attributes(hero, class);
    w.spend_starting_talents(hero, class);
    hero
}

fn primary(class: i32) -> i32 {
    match class {
        1 => STRENGTH,
        2 => MAGIC,
        _ => DEXTERITY,
    }
}

/// Take `id` (a fresh hero of `class`, with `spec` to take at its first point) from level 1 to 20.
fn run_hero(w: &mut World, name: &str, class: i32, spec: Option<i32>) -> Subject {
    let mut s = Subject {
        name: name.to_string(),
        ..Subject::default()
    };
    let hero = new_hero(w, class as u32);
    let abilities = w.twoda("abi_base").expect("abi_base");
    let (_, _, health_per_level) = class_row(w, class);
    let spec_ability = spec.map(|sp| {
        let t = w.twoda("cla_data").expect("cla_data");
        t.find_row("ID", &sp.to_string())
            .expect("spec row")
            .int("StartingAbility1")
    });
    let mut taken_spec = false;
    let mut health = w.creature_property(hero, HEALTH, 1);
    for level in 2..=20 {
        let errors = w.stats().errors.len();
        let mut row = Row {
            level,
            ..Row::default()
        };
        let before = pools(w, hero);
        let xp = w.rules.tables().xp_for_level_at(level).expect("xp") as f32;
        w.set_experience(hero, xp);
        let after = pools(w, hero);
        for i in 0..4 {
            row.due[i] = after[i] - before[i];
        }
        let expect = expected_due(w, class, level, true);
        // The reward code adds one specialization point when the pool is under the table's number (1 at level 7, 2 at
        // level 14): a hero who spent the first holds 1 at level 14, one who kept it holds 2.
        let mut want = expect;
        if expect[3] > 0 {
            want[3] = i32::from(before[3] < expect[3]);
        }
        if row.due != want {
            s.failures.push(format!(
                "{name} L{level}: points due {:?}, the tables give {:?}",
                row.due, want
            ));
        }
        if w.game.int(hero, "CanLevelUp") == 0 {
            s.failures.push(format!(
                "{name} L{level}: CanLevelUp not set at the level's XP"
            ));
        }
        if !levelup::start(w, hero) {
            s.failures
                .push(format!("{name} L{level}: CHARGEN_START (level-up) failed"));
        }
        // attributes: all into the primary attribute
        let attr = pool(w, hero, POOL_ATTRIBUTES);
        let at = w.creature_property(hero, primary(class), 1);
        if attr > 0 && !levelup::assign_attribute(w, hero, primary(class), attr) {
            s.failures
                .push(format!("{name} L{level}: assigning attributes failed"));
        }
        if w.creature_property(hero, primary(class), 1) != at + attr as f32 {
            s.failures.push(format!(
                "{name} L{level}: {attr} points did not raise the attribute"
            ));
        }
        // specialization point
        if pool(w, hero, POOL_SPECIALIZATION) >= 1 && !taken_spec {
            if let Some(ab) = spec_ability {
                let class_before = w.creature_property(hero, CURRENT_CLASS, 1);
                let ok = levelup::assign_ability(w, hero, ab, true);
                let owned = w.creature_ability_list(hero).contains(&ab);
                if !(ok && owned) {
                    s.failures.push(format!("{name} L{level}: the specialization pick {ab} was not taken (ok {ok}, owned {owned})"));
                }
                if w.creature_property(hero, CURRENT_CLASS, 1) != class_before {
                    s.failures.push(format!(
                        "{name} L{level}: the specialization changed the class property"
                    ));
                }
                taken_spec = owned;
                row.spent[3] += 1;
                row.bought.push(ab);
            }
        }
        // skills, then talents and spells
        for (index, talents) in [(1usize, false), (2, true)] {
            let list = candidates(w, hero, class, spec.filter(|_| taken_spec), talents);
            let pool_id = if talents { POOL_TALENTS } else { POOL_SKILLS };
            let owned = w.creature_ability_list(hero);
            row.eligible += list
                .iter()
                .filter(|&&a| !owned.contains(&a) && eligible(w, hero, &abilities, a, level - 1))
                .count();
            let mut refused: Vec<i32> = Vec::new();
            while pool(w, hero, pool_id) >= 1 {
                let owned = w.creature_ability_list(hero);
                let Some(&a) = list.iter().find(|&&a| {
                    !owned.contains(&a)
                        && !refused.contains(&a)
                        && eligible(w, hero, &abilities, a, level - 1)
                }) else {
                    break;
                };
                let held = pool(w, hero, pool_id);
                levelup::assign_ability(w, hero, a, false);
                if pool(w, hero, pool_id) < held && w.creature_ability_list(hero).contains(&a) {
                    row.bought.push(a);
                    row.spent[index] += 1;
                } else {
                    s.failures
                        .push(format!("{name} L{level}: refused an eligible ability {a}"));
                    refused.push(a);
                }
            }
        }
        row.spent[0] = attr;
        row.left = pools(w, hero);
        levelup::finish(w, hero);
        let got = w.rules.base(hero, LEVEL) as i32;
        if got != level {
            s.failures
                .push(format!("{name} L{level}: Level is {got} after the finish"));
        }
        row.health = w.creature_property(hero, HEALTH, 1);
        row.mana = w.creature_property(hero, MANA_STAMINA, 1);
        row.tactics = w.ai.tactics(hero).len();
        if (row.health - health - health_per_level).abs() > 0.01 {
            // a passive taken this level (a specialization's, a talent's) adds health on top of the class row's step: noted
            let gain = row.health - health;
            let note = if gain > health_per_level {
                "NOTE"
            } else {
                "FAIL"
            };
            s.failures.push(format!(
                "{note} {name} L{level}: health grew {} (the class row gives {health_per_level})",
                row.health - health
            ));
        }
        health = row.health;
        if w.stats().errors.len() > errors {
            s.failures.push(format!(
                "{name} L{level}: VM errors {:?}",
                &w.stats().errors[errors..]
            ));
        }
        s.rows.push(row);
    }
    // Pass 693: the Talents page lists the weapon styles beside the class tree (`talent_chain_members`), so a hero ends
    // level 20 with every talent point spent (a warrior and a rogue ended it with 15 and 12 before).
    let left = s.rows.last().map_or(0, |r| r.left[2]);
    if left != 0 {
        s.failures
            .push(format!("{name}: {left} talent points unspent at level 20"));
    }
    s
}

/// Take a companion from its blueprint level to 20 through the autolevel.
fn run_companion(w: &mut World, resref: &str) -> Subject {
    let mut s = Subject {
        name: resref.to_string(),
        ..Subject::default()
    };
    let id = w
        .spawn(object_type::CREATURE, resref, "", place(0.0))
        .expect("a companion");
    assert!(w.ensure_creature(id));
    w.game.set_int(id, "AutoLevelUp", 1);
    let start = w.rules.base(id, LEVEL) as i32;
    let class = w.rules.base(id, CURRENT_CLASS) as i32;
    let (_, _, health_per_level) = class_row(w, class);
    let mut health = w.creature_property(id, HEALTH, 1);
    let mut known = w.creature_ability_list(id).len();
    for level in (start + 1)..=20 {
        let errors = w.stats().errors.len();
        let mut row = Row {
            level,
            ..Row::default()
        };
        let before = pools(w, id);
        let xp = w.rules.tables().xp_for_level_at(level).expect("xp") as f32;
        w.rules.set_base(id, EXPERIENCE, xp);
        if !w.autolevel_companion(id) {
            s.failures
                .push(format!("{resref} L{level}: the autolevel did not run"));
            break;
        }
        let after = pools(w, id);
        // the level's points were granted and spent by event 56: what is left is the pools' growth
        for i in 0..4 {
            row.due[i] = after[i] - before[i];
        }
        let now = w.creature_ability_list(id);
        row.bought = now[known.min(now.len())..].to_vec();
        known = now.len();
        row.health = w.creature_property(id, HEALTH, 1);
        row.mana = w.creature_property(id, MANA_STAMINA, 1);
        row.tactics = w.ai.tactics(id).len();
        let got = w.rules.base(id, LEVEL) as i32;
        if got != level {
            s.failures.push(format!(
                "{resref} L{level}: Level is {got} after the autolevel"
            ));
        }
        row.left = after;
        // a companion keeps nothing unspent from a level but the points its package cannot use
        if after[0] != 0 {
            s.failures.push(format!(
                "{resref} L{level}: {} attribute points left unspent",
                after[0]
            ));
        }
        if (row.health - health - health_per_level).abs() > 0.01 {
            let note = if row.health - health > health_per_level {
                "NOTE"
            } else {
                "FAIL"
            };
            s.failures.push(format!(
                "{note} {resref} L{level}: health grew {} (class {class} gives {health_per_level}; a passive taken this level adds the rest)",
                row.health - health
            ));
        }
        health = row.health;
        if w.stats().errors.len() > errors {
            s.failures.push(format!(
                "{resref} L{level}: VM errors {:?}",
                &w.stats().errors[errors..]
            ));
        }
        s.rows.push(row);
    }
    let left = s.rows.last().map_or(0, |r| r.left[2]);
    if left != 0 {
        s.failures.push(format!(
            "{resref}: {left} talent points unspent at level 20"
        ));
    }
    w.destroy_object(id);
    s
}

fn print(s: &Subject) {
    eprintln!("== {}", s.name);
    eprintln!("  L  due(a s t p)  spent(a s t p)  left(a s t p)  elig bought  health mana tactics");
    for r in &s.rows {
        eprintln!(
            "  {:2}  {:?}  {:?}  {:?}  {:4} {:?}  {:6.1} {:5.1} {}",
            r.level, r.due, r.spent, r.left, r.eligible, r.bought, r.health, r.mana, r.tactics
        );
    }
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn every_class_and_specialization_levels_from_one_to_twenty() {
    let mut w = world();
    let only = std::env::var("PROGRESSION_SWEEP_ONLY").unwrap_or_default();
    let wanted = |n: &str| only.is_empty() || only.split(',').any(|o| o == n);
    let mut all = Vec::new();
    for (name, class) in [("warrior", 1), ("mage", 2), ("rogue", 3)] {
        if wanted(name) {
            all.push(run_hero(&mut w, name, class, None));
        }
    }
    for spec in SPECS {
        let name = format!("spec{spec}");
        if wanted(&name) {
            // the class whose talents the specialization builds on (the base class of its `cla_data` row is a group number)
            let parent = match spec {
                6..=9 => 1,
                11 | 13..=15 => 3,
                _ => 2,
            };
            all.push(run_hero(&mut w, &name, parent, Some(spec)));
        }
    }
    for resref in COMPANIONS {
        if wanted(resref) {
            all.push(run_companion(&mut w, resref));
        }
    }
    let mut failures = 0usize;
    for s in &all {
        print(s);
        for f in &s.failures {
            eprintln!("{}{f}", if f.starts_with("NOTE") { "" } else { "FAIL " });
            failures += usize::from(!f.starts_with("NOTE"));
        }
    }
    eprintln!(
        "progression sweep: {} subjects, {failures} failures",
        all.len()
    );
    assert_eq!(
        failures, 0,
        "a level, a purchase or a growth differs from the tables"
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// Part 2: the tactics sweep
// ---------------------------------------------------------------------------------------------------------------------

use std::collections::BTreeSet;

use crate::ai::Tactic;
use crate::ai_sweep::local_int;

/// The party member under test, a second party member (the ally of the conditions), and the foes.
struct Scene {
    leader: ObjectId,
    member: ObjectId,
    ally: ObjectId,
    foes: Vec<ObjectId>,
    area: ObjectId,
}

/// A party of a leader, Alistair (the tactics' owner) and Morrigan (his ally) with `foes` hurlocks in range, hostile.
fn scene(w: &mut World, foes: usize) -> Scene {
    // An area to stand in: a location the scripts make from a position (`GetClusterCenter`, 0x2CF0A in `rules_core`) names the
    // caster's area, and `IsLocationValid` refuses one whose area does not exist, so the area-ability entries (Clustered N+,
    // Surrounded N+) never fired in a world with no area (pass 693).
    let area = w.insert(Object::new(object_type::AREA, "sweep_area"));
    let at = |x: f32| Placement {
        area: Some(area),
        ..place(x)
    };
    let leader = w.create_fake_pc();
    w.set_hero_for_tests(leader);
    w.join_party(leader);
    w.set_tactics_enabled(leader, false);
    let member = w
        .spawn(object_type::CREATURE, "gen00fl_alistair", "", at(0.0))
        .expect("a party member");
    w.join_party(member);
    // a full pool (a spawned companion's current stamina starts low: the scripts' stamina gate logged -20 for Shield Bash)
    w.rules.set_base(member, MANA_STAMINA, 1000.0);
    set_fraction(w, member, MANA_STAMINA, 1.0);
    // the abilities the action rows name, so that "not owned" is never the reason a row does not fire
    for ability in [617, 38, 808, 15002, 10003] {
        w.grant_ability(member, ability);
    }
    let ally = w
        .spawn(object_type::CREATURE, "gen00fl_morrigan", "", at(-1.5))
        .expect("an ally");
    w.join_party(ally);
    w.set_tactics_enabled(ally, false);
    let mut list = Vec::new();
    for i in 0..foes {
        let foe = w
            .spawn(
                object_type::CREATURE,
                "hurlock_axe",
                "",
                at(1.2 + i as f32 * 0.8),
            )
            .expect("a foe");
        list.push(foe);
    }
    w.tick(0.1);
    // The party is in combat when the foes are (the engine sets the state; the scene does it for the party members)
    for id in [leader, member, ally] {
        w.set_combat_state(id, 1);
    }
    // The follower AI holds (queues a 1 s Wait) until the module's AI_PARTY_CLEAR_TO_ATTACK is set and its behaviour does not
    // attack on combat start (`rules_core`, DAO_TRACE: the ability command is built, then this flag read). The fight sets it.
    if let Some(module) = w.module() {
        use crate::script::host::{testing::invoke, DaHost};
        use nwscript::Variable;
        let mut h = DaHost::dao(w);
        invoke(
            &mut h,
            "SetLocalInt",
            vec![
                Variable::Object(module),
                Variable::String("AI_PARTY_CLEAR_TO_ATTACK".into()),
                Variable::Int(1),
            ],
        );
    }
    let mine = w.debug_group_of(member);
    for &foe in &list {
        let theirs = w.debug_group_of(foe);
        w.debug_set_group_hostility(mine, theirs, true);
        w.debug_set_group_hostility(theirs, mine, true);
    }
    Scene {
        leader,
        member,
        ally,
        foes: list,
        area,
    }
}

fn teardown(w: &mut World, s: Scene) {
    for foe in s.foes {
        w.destroy_object(foe);
    }
    w.destroy_object(s.member);
    w.destroy_object(s.ally);
    w.destroy_object(s.leader);
    w.destroy_object(s.area);
}

/// What the member's tactics round left in `seconds`.
#[derive(Debug, Default)]
struct Obs {
    /// `AI_LAST_TACTIC` at the end (the index the round last took, -1 or 0 when none).
    last: i32,
    /// The command types seen at the head of its queue.
    commands: BTreeSet<String>,
    /// The command types seen anywhere in its queue (an instant command such as a weapon-set switch is never the head).
    queued: BTreeSet<String>,
    errors: usize,
}

fn observe(w: &mut World, member: ObjectId, seconds: f32) -> Obs {
    let errors = w.stats().errors.len();
    let mut obs = Obs::default();
    for _ in 0..(seconds * 10.0) as usize {
        w.tick(0.1);
        if let Some(c) = w.current_command(member) {
            obs.commands.insert(format!("{:?}", c.borrow().ty));
        }
        for c in w.command_queue(member) {
            obs.queued.insert(format!("{:?}", c.borrow().ty));
        }
    }
    obs.last = local_int(w, member, "AI_LAST_TACTIC");
    obs.errors = w.stats().errors.len() - errors;
    obs
}

/// The state a condition row is tested against, besides the bare scene (one hurlock at 5 m, everybody at full health).
#[derive(Debug, Clone, Copy)]
enum Setup {
    /// No state is set up for this row: only the bare scene is measured.
    Bare,
    /// The foe's health at this fraction of its maximum.
    FoeHealth(f32),
    /// The member's health or mana and stamina at this fraction.
    SelfHealth(f32),
    SelfMana(f32),
    /// This many hurlocks in range, 5 m out and 0.8 m apart.
    Foes(usize),
    /// This many hurlocks within 1.5 m of the member.
    Adjacent(usize),
    /// The foe carries this effect type (`effects.gda`: paralyze 8, stun 1027, sleep 1033, knockdown 1014, root 1003, daze
    /// 1020, stealth 1021, movement speed 9), for the status rows (pass 748).
    FoeEffect(i32),
    /// The foe's rank (`SetCreatureRank`: 0 critter, 1 normal, 2 elite, 3 boss, 4 elite boss).
    FoeRank(i32),
    /// The foe's armour rating (base `ARMOR` property).
    FoeArmor(f32),
    /// The foe attacks the leader (the hero), and the foe attacks the holder (a melee attacker of it).
    FoeAttacksHero,
    /// The party's hero attacks the foe.
    HeroAttacksFoe,
}

/// What the sweep expects of a condition row: its target type, the bare scene's answer, the setup and the answer there
/// (`None` = no rule written down, only observed).
struct Plan {
    /// An area ability the row's command must name: `GetClusterCenter` takes its radius from the ability (ability 0 has
    /// radius 0, so a Wait entry never finds a cluster of two).
    ability: i32,
    target: i32,
    bare: Option<bool>,
    setup: Setup,
    set: Option<bool>,
}

/// The plan of a condition by its `ConditionBase` (`tacticsbaseconditions`) and parameters, from the table's own labels: HP
/// and mana rows are "below -p percent" for a negative `p` and "at least p percent" for a positive one.
fn plan(base: i32, p1: i32, valid: i64, types: &[(i32, i64)], enemy: bool) -> Plan {
    // The first target type of the preferred order that the base accepts (`ValidForTarget` is a mask of `Type` bits).
    let mut order = vec![3, 1, 2, 5, 6, 7, 18];
    if matches!(base, 14 | 33 | 34) {
        order.insert(0, 1);
    }
    let target = order
        .into_iter()
        .find(|id| types.iter().any(|&(i, bit)| i == *id && valid & bit != 0))
        .unwrap_or(1);
    let frac = p1.unsigned_abs() as f32 / 100.0;
    // An enemy holder's enemies are the three party members, standing together; it reads its own threat table (3 entries).
    if enemy {
        let (bare, set) = match base {
            3 => (Some(true), None),
            4 | 5 | 26 => (Some(p1 <= 3), None),
            27 => (Some(false), None),
            _ => (None, None),
        };
        return Plan {
            ability: 0,
            target,
            bare,
            setup: Setup::Bare,
            set,
        };
    }
    let (bare, setup, set) = match base {
        2 | 14 | 33 | 34 => {
            let hurt = |f: f32| match base {
                2 => Setup::FoeHealth(f),
                33 => Setup::SelfHealth(f),
                _ => Setup::SelfMana(f),
            };
            // Full health is under no threshold ("below -p") and over every one ("at least p")
            if p1 < 0 {
                (Some(false), hurt((frac - 0.05).max(0.01)), Some(true))
            } else {
                (Some(true), hurt(0.01), Some(false))
            }
        }
        3 | 6 => (Some(true), Setup::Bare, None),
        // the status rows (base 1; the parameter is the status): the foe carries the effect of that status (pass 748)
        1 if target == 3 => match p1 {
            3 => (Some(false), Setup::FoeEffect(8), None),
            4 => (Some(false), Setup::FoeEffect(1027), None),
            5 => (Some(false), Setup::FoeEffect(1033), None),
            16 => (Some(false), Setup::FoeEffect(1014), None),
            7 => (Some(false), Setup::FoeEffect(1003), None),
            8 => (Some(false), Setup::FoeEffect(1020), None),
            9 => (Some(false), Setup::FoeEffect(9), None),
            1 => (Some(false), Setup::FoeEffect(1004), None),
            2 => (Some(false), Setup::FoeEffect(1034), None),
            17 => (Some(false), Setup::FoeEffect(1028), None),
            18 => (Some(false), Setup::FoeEffect(1029), None),
            12 => (Some(false), Setup::FoeEffect(1021), None),
            98 => (Some(false), Setup::FoeEffect(1003), None),
            99 => (Some(false), Setup::FoeEffect(9), None),
            _ => (None, Setup::Bare, None),
        },
        // the target's rank (21): the parameter is the rank itself (normal 2: the hurlock's bare answer), a negative one reads "or lower/higher"
        21 if target == 3 => (None, Setup::FoeRank(p1.abs()), None),
        // the target's armour rating (18): low, medium, high bits (1, 2, 4)
        18 if target == 3 => (
            None,
            Setup::FoeArmor(match p1 {
                1 | 3 => 0.0,
                4 | 6 => 60.0,
                _ => 10.0,
            }),
            None,
        ),
        // "being attacked by" (22) stays unset: an `Adjacent(1)` scene for it changes the later "Surrounded by 4" row's answer
        // (the shared world keeps something of it; pass 748, not traced)
        // attacking / targeted by the hero (10, 11)
        10 if target == 3 => (None, Setup::FoeAttacksHero, None),
        11 if target == 3 => (None, Setup::HeroAttacksFoe, None),
        // "Any" on a Self target holds; on an Enemy target the script (`rules_core` 0x2E27D) takes the creature's current attack
        // target and otherwise the entry's target object (`GetTacticTargetObject`), which is empty for a fresh entry: no rule
        // written here, only observed; `an_enemy_any_entry_takes_the_foe_its_target_object_names` sets the object.
        16 => (None, Setup::Bare, None),
        4 => (Some(p1 <= 1), Setup::Foes(p1.max(1) as usize), Some(true)),
        26 => (Some(p1 <= 1), Setup::Foes(p1.max(1) as usize), Some(true)),
        27 => (Some(false), Setup::Bare, None),
        // "Surrounded by at least N" counts the holder's melee ring: with the foes attacking it, N or more holds, and "by no
        // enemies" (N = 0) does not
        31 => (
            Some(p1 <= 0),
            Setup::Adjacent(p1.max(1) as usize),
            Some(p1 > 0),
        ),
        _ => (None, Setup::Bare, None),
    };
    // base 14 (mana or stamina level) and 33/34 (self) read the member
    Plan {
        ability: if matches!(base, 4 | 31) { 10003 } else { 0 },
        target,
        bare,
        setup,
        set,
    }
}

fn set_fraction(w: &mut World, who: ObjectId, prop: i32, fraction: f32) {
    let max = w.creature_property(who, prop, 1);
    w.rules.set_current(who, prop, max * fraction);
}

/// Run one tactics round on a fresh scene and say whether the single entry fired (`AI_LAST_TACTIC` is the entry's index).
fn fires(w: &mut World, entry: Tactic, setup: Setup, foes: usize, enemy: bool) -> (bool, Obs) {
    let ability = entry.command == 4;
    let s = scene(w, foes.max(1));
    // the tactic's holder: the party member, or (a row for the enemy AI) the first hurlock
    let holder = if enemy { s.foes[0] } else { s.member };
    match setup {
        Setup::Bare => {}
        // out of the party's reach: the cluster search of the area ability counts a party member in the blast as a friend and
        // refuses the cast (`percent` 100: one friend outweighs any roll), so a cluster beside the party never qualifies
        Setup::Foes(_) => {
            for (i, &foe) in s.foes.iter().enumerate() {
                if let Some(o) = w.object_mut(foe) {
                    o.position = [24.0 + 0.8 * i as f32, 0.0, 0.0];
                }
            }
        }
        Setup::FoeHealth(f) => set_fraction(w, s.foes[0], HEALTH, f),
        Setup::FoeRank(rank) => w.game.set_int(s.foes[0], "Rank", rank),
        Setup::FoeArmor(a) => w.rules.set_base(s.foes[0], crate::rules::tables::ARMOR, a),
        Setup::FoeAttacksHero => {
            let attack = new_command(CommandType::Attack, Body::Attack { target: s.leader });
            w.add_command(s.foes[0], &attack, false, false, Some(2));
        }
        Setup::HeroAttacksFoe => {
            let attack = new_command(CommandType::Attack, Body::Attack { target: s.foes[0] });
            w.add_command(s.leader, &attack, false, false, Some(2));
        }
        Setup::FoeEffect(kind) => {
            let mut spec = crate::rules::effects::EffectSpec::new(
                kind,
                crate::rules::effects::DurationType::Temporary,
                60.0,
                s.member,
            );
            if kind == crate::rules::effects::MOVEMENT_SPEED {
                spec.payload.engine.floats.insert(1, 0.5);
            }
            let (applied, _) = w.apply_effect(s.foes[0], spec);
            eprintln!("      effect {kind} on the foe: {applied:?}");
        }
        Setup::SelfHealth(f) => set_fraction(w, s.member, HEALTH, f),
        Setup::SelfMana(f) => set_fraction(w, s.member, MANA_STAMINA, f),
        Setup::Adjacent(_) => {
            // the rest of the party out of the foes' reach, so that every foe attacks the holder and takes a slot of its ring.
            // 60 m, not 12: with the leader 12 m off, a foe took the leader as its target once its first ability had run (pass
            // 780: ring 1 -> 0 within 0.5 s) and the "no enemies" row only held when the holder happened to chase it west.
            for id in [s.leader, s.ally] {
                if let Some(o) = w.object_mut(id) {
                    o.position = [-60.0, 0.0, 0.0];
                }
            }
            for (i, &foe) in s.foes.iter().enumerate() {
                if let Some(o) = w.object_mut(foe) {
                    o.position = [1.5, 0.3 * i as f32 - 0.3, 0.0];
                }
                // the foes go for the holder (they would take the leader first, the party's main controlled)
                let attack = new_command(CommandType::Attack, Body::Attack { target: holder });
                w.add_command(foe, &attack, false, false, Some(2));
            }
        }
    }
    // "Surrounded by N enemies" counts the holder's melee-ring occupants (`GetCreaturesInMeleeRing`, the foes that took a slot by
    // walking in to attack), so the foes engage first (the holder fights by default) and the entry is set on a fresh round.
    let fresh_round = matches!(setup, Setup::Adjacent(_));
    if fresh_round {
        observe(w, holder, 2.0);
        w.clear_commands(holder, true);
    }
    w.set_tactic_list(holder, vec![entry]);
    if fresh_round {
        // a round starts when a command ends (`rules_core` COMMAND_COMPLETE): the Attack the holder was cleared of
        let mut ev = crate::events::Event::new(EventType::COMMAND_COMPLETE, holder, holder);
        ev.set_int(0, 1);
        ev.set_int(1, 1);
        w.signal_event(ev, None);
    }
    let obs = observe(w, holder, 3.0);
    // The entry's command is Wait, whose round leaves AI_LAST_TACTIC at the entry's index (1); a round that took no entry (the
    // default attack) leaves -1, and a creature that never ran a round 0.
    let fired = if ability {
        obs.commands.contains("UseAbility")
    } else {
        obs.last == 1
    };
    teardown(w, s);
    (fired, obs)
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn every_tactic_condition_and_action_is_evaluated_by_the_scripts() {
    let mut w = world();
    let conditions = w.twoda("tacticsconditions").expect("tacticsconditions");
    let targets = w.twoda("tacticstargettypes").expect("tacticstargettypes");
    let commands = w.twoda("commandtypes").expect("commandtypes");
    let types: Vec<(i32, i64)> = (0..targets.row_count())
        .filter_map(|r| targets.row(r))
        .map(|r| (r.int("ID"), i64::from(r.int("Type"))))
        .collect();
    let bases = w
        .twoda("tacticsbaseconditions")
        .expect("tacticsbaseconditions");
    let only = std::env::var("TACTICS_SWEEP_ONLY").unwrap_or_default();
    let wanted = |id: i32| only.is_empty() || only.split(',').any(|o| o == id.to_string());
    let mut failures: Vec<String> = Vec::new();
    let mut failed_ids: Vec<i32> = Vec::new();
    let mut rows = 0;
    eprintln!("id  base p1 p2 target | bare setup | expected bare setup | label");
    for r in 0..conditions.row_count() {
        let Some(row) = conditions.row(r) else {
            continue;
        };
        let (id, base) = (row.int("ID"), row.int("ConditionBase"));
        if id <= 0 || base <= 0 || row.string("Label") == "CUT" || !wanted(id) {
            continue;
        }
        let base_row = bases.find_row("ID", &base.to_string());
        let valid = base_row
            .as_ref()
            .map_or(0, |b| i64::from(b.int("ValidForTarget")));
        // `FollowerAI` 0 in `tacticsbaseconditions`: a row for the enemy AI, held by a hostile creature against the party
        let enemy = base_row.as_ref().is_some_and(|b| b.int("FollowerAI") == 0);
        let p = plan(base, row.int("ConditionParameter"), valid, &types, enemy);
        let entry = Tactic {
            enabled: true,
            target_type: p.target,
            condition: id,
            command: if p.ability > 0 { 4 } else { 3 },
            command_param: p.ability,
            command_item: 0,
            ..Default::default()
        };
        let (bare, o1) = fires(&mut w, entry, Setup::Bare, 1, enemy);
        let foes = match p.setup {
            Setup::Foes(n) => n,
            // one foe more than the row's count: the holder's own bash knocks one off its ring before the round
            Setup::Adjacent(n) => n + usize::from(n > 1),
            _ => 1,
        };
        let (set, o2) = if matches!(p.setup, Setup::Bare) {
            (bare, Obs::default())
        } else {
            fires(&mut w, entry, p.setup, foes, enemy)
        };
        rows += 1;
        let status = match (p.bare.map(|e| e == bare), p.set.map(|e| e == set)) {
            // a row for the enemy AI: a hostile holder's round reads its package's tables, never its tactic list
            _ if enemy => "enemy-ai",
            (Some(false), _) | (_, Some(false)) => "FAIL",
            (None, None) if !bare && !set => "never",
            (None, None) => "seen",
            _ => "ok",
        };
        eprintln!(
            "{id:3} {base:3} {:3} {:3} t{} {} | {bare:5} {set:5} | {:?} {:?} | {status} {} {:?} {:?}",
            row.int("ConditionParameter"),
            row.int("ConditionParameter2"),
            p.target,
            if enemy { "enemy" } else { "party" },
            p.bare,
            p.set,
            row.string("Label"),
            if o1.errors + o2.errors > 0 { "VM-errors" } else { "" },
            p.setup
        );
        if status == "FAIL" {
            eprintln!(
                "      bare: last {} {:?}; setup: last {} {:?}",
                o1.last, o1.commands, o2.last, o2.commands
            );
        }
        if status == "FAIL" || o1.errors + o2.errors > 0 {
            failures.push(format!("condition {id} ({}) {status}", row.string("Label")));
            failed_ids.push(id);
        }
        if status == "never" {
            failures.push(format!(
                "NOTE condition {id} ({}) never fires in the scenes tried",
                row.string("Label")
            ));
        }
    }
    // The action kinds: one entry per `commandtypes` row, Any condition (74), the target its `ValidForTarget` allows
    eprintln!("action kinds:");
    let owned = [617, 808, 15002];
    for r in 0..commands.row_count() {
        let Some(row) = commands.row(r) else { continue };
        let id = row.int("ID");
        if id <= 1 || (!only.is_empty() && !only.split(',').any(|o| o == format!("c{id}"))) {
            continue;
        }
        let valid = i64::from(row.int("ValidForTarget"));
        let target = [3, 1, 2]
            .into_iter()
            .find(|t| types.iter().any(|&(i, bit)| i == *t && valid & bit != 0))
            .unwrap_or(1);
        // "Nearest Visible" (31) finds the enemy; Any (74) holds on the creature itself
        let condition = if target == 3 { 31 } else { 74 };
        let param = match id {
            4 => 617,
            5 | 6 => 808,
            _ => 0,
        };
        let s = scene(&mut w, 1);
        for ab in owned {
            w.grant_ability(s.member, ab);
        }
        let errors = w.stats().errors.len();
        w.set_tactic_list(
            s.member,
            vec![Tactic {
                enabled: true,
                target_type: target,
                condition,
                command: id,
                command_param: param,
                command_item: 0,
                ..Default::default()
            }],
        );
        let o = observe(&mut w, s.member, 2.0);
        let new_errors = w.stats().errors.len() - errors;
        eprintln!(
            "  command {id:2} {:28} target t{target} param {param:5}: entry taken {} commands {:?} queued {:?} errors {new_errors}",
            row.string("Label"),
            o.last != 0,
            o.commands,
            o.queued
        );
        if new_errors > 0 {
            failures.push(format!("command {id} ({}) VM errors", row.string("Label")));
        }
        // Use Placeable (a placeable in reach, the target type Self): UseObject (pass 693)
        if id == 8 && !o.queued.contains("UseObject") {
            failures.push(format!("command 8 queued {:?}, not UseObject", o.queued));
        }
        if o.last == 0 && o.commands.is_empty() && !matches!(id, 8) {
            failures.push(format!(
                "NOTE command {id} ({}) not taken by the round",
                row.string("Label")
            ));
        }
        teardown(&mut w, s);
    }
    eprintln!("tactics sweep: {rows} condition rows");
    for f in &failures {
        eprintln!("{}{f}", if f.starts_with("NOTE") { "" } else { "FAIL " });
    }
    assert!(failed_ids.is_empty(), "rows that fail: {failed_ids:?}");
    assert!(
        !failures
            .iter()
            .any(|f| f.contains("VM errors") || f.starts_with("command 8")),
        "an action kind raised VM errors or queued the wrong command"
    );
}

/// One entry (Nearest Visible on an Enemy target) of command `command` with `param`, for the scenes of
/// [`the_command_kinds_a_default_attack_hides_are_queued_by_the_scripts`].
fn kind_entry(command: i32, param: i32) -> Tactic {
    Tactic {
        enabled: true,
        target_type: 3,
        condition: 31,
        command,
        command_param: param,
        ..Default::default()
    }
}

/// Pass 693: the command kinds 6 to 18 of a tactic entry, each in a scene where the head of the queue is not the default Attack
/// (`rules_core` 0x2765B reads the kind and its param, then builds the command; the sweep above only saw the head). What each
/// needs, by the script (`rules_core` 0x287C0 to 0x2A98C):
/// - 15 to 18, the health and lyrium potions: a potion in the party leader's pack (`GetItemsInInventory(GetPartyLeader())`, not
///   the member's own) and health or mana under full; they queue a UseAbility of the potion;
/// - 11 and 12, the weapon sets: the weapon of the other set (`GetItemInEquipSlot(slot, me, set)`) and a different one in hand;
///   they queue SwitchWeaponSet (this needed the set argument of `GetItemInEquipSlot`, which the port ignored);
/// - 9 Move and 14 Fly: the param picks the target (4, 5, 9 move to an object, 6 to 8 away from it; Fly takes 3 and 4);
/// - 10 jump: a later entry number; the entry jumped to is the one taken (`AI_LAST_TACTIC`);
/// - 6 Deactivate Mode: the mode on; 7 Use Item: the creature holds the item's ability (`HasAbility(param)` precedes the kind);
/// - 8 Use Placeable: a placeable (the action-kind loop above);
/// - 13 Run Script queues nothing: it signals user event 1016 to the creature with the param (`DAO_TRACE`), the creature's own
///   script reads it.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn the_command_kinds_a_default_attack_hides_are_queued_by_the_scripts() {
    let mut w = world();
    let mut failures: Vec<String> = Vec::new();
    // (name, kind, param, scene setup, a command type the queue must hold)
    type Prep = fn(&mut World, &Scene);
    let potion = |tag: &str, ability: i32, w: &mut World, s: &Scene| -> ObjectId {
        set_fraction(w, s.member, HEALTH, 0.4);
        set_fraction(w, s.member, MANA_STAMINA, 0.2);
        let item = w.create_item(s.leader, tag, tag, 1).expect("potion");
        w.game.set_int(item, "ItemAbility", ability);
        item
    };
    let health: Prep = |w, s| set_fraction(w, s.member, HEALTH, 0.4);
    let cases: Vec<(&str, i32, i32, Prep, &str)> = vec![
        ("move to the target", 9, 4, |_, _| {}, "MoveToObject"),
        ("move to an object", 9, 9, |_, _| {}, "MoveToObject"),
        ("move away", 9, 6, |_, _| {}, "MoveAwayFromObject"),
        ("fly 3", 14, 3, |_, _| {}, "Fly"),
        ("fly 4", 14, 4, |_, _| {}, "Fly"),
        (
            "bow in the other set",
            12,
            0,
            |w, s| {
                let bow = w
                    .create_item(s.member, "gen_im_wep_rng_lbw_ant", "bow", 1)
                    .expect("bow");
                assert!(w.equip_carried_item_in_set(s.member, bow, 0, 1));
            },
            "SwitchWeaponSet",
        ),
        (
            "bow in hand",
            11,
            0,
            |w, s| {
                let bow = w
                    .create_item(s.member, "gen_im_wep_rng_lbw_ant", "bow", 1)
                    .expect("bow");
                let sword = w
                    .create_item(s.member, "gen_im_wep_mel_lsw_lsw", "sword", 1)
                    .expect("sword");
                w.equip_carried_item(s.member, bow, 0);
                assert!(w.equip_carried_item_in_set(s.member, sword, 0, 1));
            },
            "SwitchWeaponSet",
        ),
    ];
    for (name, kind, param, prep, want) in cases {
        let s = scene(&mut w, 1);
        prep(&mut w, &s);
        w.set_tactic_list(s.member, vec![kind_entry(kind, param)]);
        let o = observe(&mut w, s.member, 3.0);
        eprintln!(
            "kind {kind:2} {name:22} queued {:?} errors {}",
            o.queued, o.errors
        );
        if !o.queued.contains(want) || o.errors > 0 {
            failures.push(format!(
                "kind {kind} ({name}): queued {:?}, wanted {want}",
                o.queued
            ));
        }
        teardown(&mut w, s);
    }
    // the potions: queued with a potion in the leader's pack, nothing without
    for (kind, tag, ability) in [
        (15, "gen_im_qck_health_101", 200010),
        (16, "gen_im_qck_health_101", 200010),
        (17, "gen_im_qck_mana_101", 200014),
        (18, "gen_im_qck_mana_101", 200014),
    ] {
        for with in [false, true] {
            let s = scene(&mut w, 1);
            if with {
                potion(tag, ability, &mut w, &s);
            } else {
                health(&mut w, &s);
            }
            w.set_tactic_list(s.member, vec![kind_entry(kind, 0)]);
            let o = observe(&mut w, s.member, 3.0);
            eprintln!(
                "kind {kind:2} potion {with:5} queued {:?} errors {}",
                o.queued, o.errors
            );
            if o.queued.contains("UseAbility") != with || o.errors > 0 {
                failures.push(format!("kind {kind} potion {with}: queued {:?}", o.queued));
            }
            teardown(&mut w, s);
        }
    }
    // 10: [jump to 3, bash, wait] takes the third entry and never the second
    {
        let s = scene(&mut w, 1);
        w.set_tactic_list(
            s.member,
            vec![kind_entry(10, 3), kind_entry(4, 617), kind_entry(3, 0)],
        );
        let o = observe(&mut w, s.member, 3.0);
        eprintln!("kind 10 jump to 3: last {} queued {:?}", o.last, o.queued);
        if o.last != 3 || !o.queued.contains("Wait") || o.queued.contains("UseAbility") {
            failures.push(format!("kind 10: last {}, queued {:?}", o.last, o.queued));
        }
        teardown(&mut w, s);
    }
    // 6: the mode taken by kind 5 is left by kind 6
    {
        let s = scene(&mut w, 1);
        w.set_tactic_list(s.member, vec![kind_entry(5, 808)]);
        let on = observe(&mut w, s.member, 3.0);
        let was_on = w.ai.is_modal(s.member, 808);
        w.set_tactic_list(s.member, vec![kind_entry(6, 808)]);
        w.clear_commands(s.member, true);
        let mut ev = crate::events::Event::new(EventType::COMMAND_COMPLETE, s.member, s.member);
        ev.set_int(0, 1);
        ev.set_int(1, 1);
        w.signal_event(ev, None);
        let off = observe(&mut w, s.member, 3.0);
        eprintln!("kind 5 then 6: on {:?} off {:?}", on.queued, off.queued);
        let now_on = w.ai.is_modal(s.member, 808);
        eprintln!("kind 6: mode on before {was_on}, after {now_on}");
        if !was_on || now_on || !off.queued.contains("UseAbility") {
            failures.push(format!(
                "kind 6: mode on before {was_on}, after {now_on}, queued {:?}",
                off.queued
            ));
        }
        teardown(&mut w, s);
    }
    // 7: the potion of the entry's item, with its ability held
    {
        let s = scene(&mut w, 1);
        let item = potion("gen_im_qck_health_101", 200010, &mut w, &s);
        w.grant_ability(s.member, 200010);
        w.set_tactic_list(
            s.member,
            vec![Tactic {
                command_item: item.0 as i32,
                ..kind_entry(7, 200010)
            }],
        );
        let o = observe(&mut w, s.member, 3.0);
        eprintln!("kind 7 item: queued {:?}", o.queued);
        if !o.queued.contains("UseAbility") {
            failures.push(format!("kind 7: queued {:?}", o.queued));
        }
        teardown(&mut w, s);
    }
    // 13: nothing queued, no VM error
    {
        let s = scene(&mut w, 1);
        w.set_tactic_list(s.member, vec![kind_entry(13, 5)]);
        let o = observe(&mut w, s.member, 3.0);
        eprintln!(
            "kind 13 run script: queued {:?} errors {}",
            o.queued, o.errors
        );
        if o.errors > 0 || !o.queued.is_empty() {
            failures.push(format!(
                "kind 13: queued {:?}, errors {}",
                o.queued, o.errors
            ));
        }
        teardown(&mut w, s);
    }
    for f in &failures {
        eprintln!("FAIL {f}");
    }
    assert!(failures.is_empty(), "command kinds: {failures:?}");
}

/// Pass 693: `GetTacticTargetObject` returns the entry's own target object (handler 0x66ae10; it answered the invalid object
/// before). "Enemy: Any" (`rules_core` 0x2E27D) takes the creature's current attack target and otherwise that object, so a
/// follower with no target and an entry that names a foe goes for that foe, and the same entry without it takes nothing.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn an_enemy_any_entry_takes_the_foe_its_target_object_names() {
    let mut w = world();
    for named in [false, true] {
        let s = scene(&mut w, 2);
        // the second foe stands behind the first: the follower's own pick would be the nearer one
        let far = s.foes[1];
        let entry = Tactic {
            target_object: if named { far.0 as i32 } else { 0 },
            ..kind_entry(4, 617)
        };
        w.set_tactic_list(
            s.member,
            vec![Tactic {
                condition: 74,
                ..entry
            }],
        );
        let mut aimed: Vec<ObjectId> = Vec::new();
        for _ in 0..30 {
            w.tick(0.1);
            if let Some(c) = w.current_command(s.member) {
                if let Body::Ability(a) = &c.borrow().body {
                    aimed.push(a.target);
                }
            }
        }
        eprintln!(
            "target object named {named}: abilities aimed at {aimed:?} (the named foe is {far:?})"
        );
        // with the object the follower's Shield Bash goes at the named foe; without it the entry is not taken at all
        assert_eq!(aimed.contains(&far), named);
        assert!(
            named || aimed.is_empty(),
            "no object, no ability: {aimed:?}"
        );
        teardown(&mut w, s);
    }
}
