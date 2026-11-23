//! The Dwarf Noble's Proving against the install's scripts (pass 475).
//!
//! What the installed scripts do when a Proving bout ends, read with `tools ncs-dis` (gaps/proving-defeat.md,
//! "Pass 475"):
//!
//! - **A fighter's defeat is the authored win.** The fighters are put on team 10002 by `proving_core`
//!   (`Proving_SetupFighters`). A fighter that dies runs `creature_core`'s DEATH branch (code 0xD1E): it leaves its team
//!   (`SetTeamId -1`) and, when `GetTeam(10002)` is then empty, signals EVENT_TYPE_TEAM_DESTROYED (1019, integer 0 the
//!   team) to its area (code 0xF084). `bdn110ar_proving` answers a 1019 with team 10002 by setting
//!   `gen00pt_proving` PROVING__WIN (125), whose SET_PLOT branch is `Proving_Win`, and the fight's win flag
//!   (`bdn110pt_provings` 9 to 11 and 8, from the `proving_fights` row).
//! - **The authored loss is not reached by a fall.** `PROVING__LOSE` (126) is written by no installed script and no
//!   executable code: its only writers are the console script `proving_lose`, the debug script `zz_proving_arena` and the
//!   debug dialogue `temp_bdn110_fightguy`. The hero's fall in a bout is an ordinary party fall.
//!
//! The tests check the port runs those routes as they are installed. None of them is a fix: they pass on the tree
//! they were written against.
//!
//! Ignored: needs `DAO_PATH`. Run:
//! `DAO_PATH=... cargo test -p dragonage --release --test proving_real -- --ignored --nocapture`.

use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use dragonage::campaigns::Campaigns;
use dragonage::world::World;
use nwscript::ObjectId;

/// `gen00pt_proving`: the generic Proving plot (PROVING__ENTER 121, CLEAR_STATES 123, START 124, WIN 125, LOSE 126,
/// EXIT 127, and one flag per fight: 4 Aller Bemot, 5 Adal Helmi).
const PROVING: (&str, &str) = ("gen00pt_proving", "8A40B9BC907549CABC73786832385BC1");
/// `bdn110pt_provings`: 3 has fought, 4 the fight was lost, 8 champion, 9 to 11 rounds won, 12 done.
const PROVINGS: &str = "CD22E5ED238E4AEDA6CDEE374209C6CB";

const BEMOT_FIGHT: i32 = 4;
const ADAL_FIGHT: i32 = 5;

fn game_dir() -> PathBuf {
    PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"))
}

/// The Proving with the hero alone in the party.
fn proving_world() -> World {
    let dir = game_dir();
    let (rm, names) = index_dao_with_names(&dir).expect("index the install");
    let rm = Arc::new(rm);
    let campaigns = Campaigns::discover(&dir);
    let campaign = campaigns.playable.first().expect("a campaign");
    let node = campaign
        .areas()
        .into_iter()
        .find(|n| n.area.eq_ignore_ascii_case("bdn110ar_proving"))
        .expect("the Proving is in the campaign");
    let mut world = World::new(rm.clone());
    world.set_resource_names(&names);
    world.load_module(campaign).expect("load the module");
    let pc = world.create_fake_pc();
    world.set_player_class(pc, 1, 3);
    world.enter_module(pc);
    let data = dragonage::area::load_area(&rm, &node.area, &node.environment).expect("the area");
    world.enter_area(&data).expect("enter the area");
    world.set_party(vec![pc]);
    world
}

fn run(world: &mut World, seconds: f32) {
    for _ in 0..(seconds * 10.0) as usize {
        world.tick(0.1);
    }
}

fn proving_flag(world: &World, bit: i64) -> bool {
    world.plot_flags().get(PROVING.1, bit)
}

fn provings_flag(world: &World, bit: i64) -> bool {
    world.plot_flags().get(PROVINGS, bit)
}

/// What the master's dialogue actions do before a bout: clear the states, name the fight, enter, start.
fn start_bout(world: &mut World, fight: i32) {
    for bit in [123, fight, 121, 124] {
        assert!(world.debug_set_plot_flag(PROVING.0, bit));
        run(world, 3.0);
    }
    assert!(proving_flag(world, 124), "the bout is started");
}

fn fighter(world: &World, tag: &str) -> ObjectId {
    *world.objects_with_tag(tag).first().expect("the fighter")
}

#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn a_fighters_defeat_hands_off_to_the_authored_win() {
    let mut world = proving_world();
    let hero = world.hero().expect("the hero");
    start_bout(&mut world, BEMOT_FIGHT);
    let bemot = fighter(&world, "bdn110cr_aller_bemot");
    assert_eq!(
        world.object(bemot).map(|o| o.team),
        Some(Some(10002)),
        "proving_core puts the fighters on team 10002"
    );
    assert!(!proving_flag(&world, 125) && !provings_flag(&world, 9));

    assert!(world.kill_creature(bemot, hero));
    run(&mut world, 6.0);

    assert!(world.is_dead(bemot));
    assert!(
        proving_flag(&world, 125),
        "team 10002 destroyed: PROVING__WIN"
    );
    assert!(!proving_flag(&world, 124), "the start flag is cleared");
    assert!(provings_flag(&world, 9), "round 1 won");
    assert!(
        !proving_flag(&world, 126) && !provings_flag(&world, 4),
        "a win is not a loss"
    );
    assert!(
        !world.take_conversations().is_empty(),
        "the master's win dialogue is requested"
    );
    assert!(
        world.stats().errors.is_empty(),
        "{:?}",
        world.stats().errors
    );
}

/// The authored loss, invoked the way its console script does (it sets PROVING__LOSE).
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn the_authored_loss_route_runs_when_its_flag_is_set() {
    let mut world = proving_world();
    start_bout(&mut world, BEMOT_FIGHT);
    let bemot = fighter(&world, "bdn110cr_aller_bemot");
    assert_eq!(world.debug_group_of(bemot), 1, "the fighter is hostile");
    let _ = world.take_conversations();

    assert!(world.debug_set_plot_flag(PROVING.0, 126));
    run(&mut world, 6.0);

    assert!(proving_flag(&world, 126));
    assert!(!proving_flag(&world, 124), "the start flag is cleared");
    assert!(provings_flag(&world, 4), "the fight's loss flag");
    assert!(!provings_flag(&world, 9) && !proving_flag(&world, 125));
    assert!(!world.is_dead(bemot));
    assert_eq!(
        world.debug_group_of(bemot),
        3,
        "Proving_Lose makes the fighters non-hostile"
    );
    assert!(
        !world.take_conversations().is_empty(),
        "the master's loss dialogue is requested"
    );
    assert!(
        world.stats().errors.is_empty(),
        "{:?}",
        world.stats().errors
    );
}

/// The control: the hero's fall in a bout is an ordinary fall, not the authored loss.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn a_heros_fall_in_a_bout_is_not_the_authored_loss() {
    let mut world = proving_world();
    let hero = world.hero().expect("the hero");
    start_bout(&mut world, ADAL_FIGHT);
    let adal = fighter(&world, "bdn110cr_adal_helmi");
    assert!(world.kill_creature(hero, adal));
    assert!(world.is_down(hero));
    run(&mut world, 0.2);

    assert!(!proving_flag(&world, 126), "no script sets PROVING__LOSE");
    assert!(!provings_flag(&world, 4));
    assert!(!world.is_dead(adal), "the fighter has not been defeated");
}
