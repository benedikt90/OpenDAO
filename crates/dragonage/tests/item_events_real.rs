//! The item events against the install's scripts (inventory events 6 and 7, `player_core`'s 1020).
//!
//! The exe sends INVENTORY_ADDED (6) to an item's new holder and INVENTORY_REMOVED (7) to its old one (0x763100,
//! 0x763240). The module's item-acquired event (1020) is not the engine's: the hero's `player_core` signals it for an
//! item whose `ITEM_SEND_ACQUIRED_EVENT` is set (code 0x607C). The Taig merc captain's signet ring
//! (`bdn200im_trian_ring`) has it set, and the Taig's `bdnev_item_acquired` answers its 1020 with `bdn120pt_gorim` 13
//! (FOUND_TRIANS_RING).
//!
//! Ignored: needs `DAO_PATH`. Run:
//! `DAO_PATH=... cargo test -p dragonage --release --test item_events_real -- --ignored --nocapture`.

use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use dragonage::campaigns::Campaigns;
use dragonage::screens_backend::inventory::{apply, Command, View};
use dragonage::world::World;

fn taig_world() -> World {
    let dir = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&dir).expect("index the install");
    let rm = Arc::new(rm);
    let campaigns = Campaigns::discover(&dir);
    let campaign = campaigns.playable.first().expect("a campaign");
    let node = campaign
        .areas()
        .into_iter()
        .find(|n| n.area.eq_ignore_ascii_case("bdn200ar_ruined_taig"))
        .expect("the Taig is in the campaign");
    let mut world = World::new(rm.clone());
    world.set_resource_names(&names);
    world.load_module(campaign).expect("load the module");
    let pc = world.create_fake_pc();
    // The hero's blueprint (`default_player`) and a save give it `player_core`; the stand-in has no script of its own.
    let hero = world.object_mut(pc).expect("the hero");
    hero.script = Some("player_core".to_string());
    hero.enable_events(true);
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

#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn looting_the_signet_ring_reaches_the_taigs_item_acquired_script() {
    let mut world = taig_world();
    let hero = world.hero().expect("the hero");
    let captain = *world
        .objects_with_tag("bdn200cr_merc_captain")
        .first()
        .expect("the captain");
    assert!(world.kill_creature(captain, hero));
    run(&mut world, 3.0);
    let found = |world: &World| {
        world
            .script_plot_flags()
            .contains(&("bdn120pt_gorim".to_string(), 13))
    };
    assert!(!found(&world));
    // The droppable items, the ring among them, go into the body bag; the worn gear stays on the body.
    let bag = world.body_bag_of(captain).expect("the captain's body bag");
    let line = apply(
        &mut world,
        View {
            owner: hero,
            container: Some(bag),
        },
        Command::TakeAll,
    );
    run(&mut world, 2.0);
    assert!(found(&world), "FOUND_TRIANS_RING after `{line}`");
    assert!(
        world.stats().errors.is_empty(),
        "{:?}",
        world.stats().errors
    );
}

/// A specialization manual carries `ITEM_SEND_ACQUIRED_EVENT` 1 and `ITEM_SPECIALIZATION_FLAG` n (the `achievements` row
/// of its `SPC_*`: the bard's 16, the ranger's 17, the spirit healer's 12). The hero's acquire signals 1020 at the module,
/// and `module_core` (its item-acquired branch, flag read at 0xF2B, helper at 0x79CD) reads the flag and calls the unlock helper, which is
/// `UnlockAchievement(GetM2DAString(268, "AchievementID", n))` and `ShowSpecUnlockedNotification`. The same helper
/// runs in the companions' plot scripts (`genpt_leliana_main` flag 39 unlocks `SPC_BARD`, pass 576).
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn acquiring_a_manual_unlocks_its_specialization() {
    let mut world = taig_world();
    for (manual, achievement) in [
        ("gen_im_manual_bard", "SPC_BARD"),
        ("gen_im_manual_ranger", "SPC_RANGER"),
        ("gen_im_manual_spirithealer", "SPC_SPIRIT_HEALER"),
    ] {
        assert!(!world.game().achievements.named.contains(achievement));
        world.acquire_hero_item(manual).expect("the manual");
        run(&mut world, 2.0);
        assert!(
            world.game().achievements.named.contains(achievement),
            "{manual} unlocks {achievement}"
        );
    }
    assert!(!world.game().achievements.named.contains("SPC_TEMPLAR"));
}

/// A manual is spent by the pickup that unlocks it (pass 734): `module_core`'s item-acquired branch destroys the book once it has
/// read `ITEM_SPECIALIZATION_FLAG`, so no manual stays in the pack to be used (the checklist's "no use handler" has nothing to
/// handle), and a book bought from the proprietor goes the same way.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn a_manual_is_spent_by_the_pickup_that_unlocks_it() {
    let mut world = taig_world();
    let manual = world
        .acquire_hero_item("gen_im_manual_bard")
        .expect("the manual");
    run(&mut world, 2.0);
    assert!(world.game().achievements.named.contains("SPC_BARD"));
    assert!(!world.contains(manual), "the book is gone");
}

/// Wynne's Spirit Healer manual is sold by the Denerim proprietor (`den230sr_proprietor`, stock line 14, not infinite):
/// buying it takes it into the backpack through the same path as a pickup (INVENTORY_ADDED at the hero, then 1020), so
/// `SPC_SPIRIT_HEALER` unlocks by the purchase. A manual has `AbilityID` -1 and no use (pass 652): `use_item` refuses
/// it, and the exe's use of an item runs the item's ability only, so there is nothing else a use could do.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn buying_the_spirit_healer_manual_unlocks_its_specialization() {
    let mut world = taig_world();
    world.give_party_gold(1_000_000);
    assert!(!world
        .game()
        .achievements
        .named
        .contains("SPC_SPIRIT_HEALER"));
    let line = world
        .debug_trade("den230sr_proprietor", "gen_im_manual_spirithealer", true)
        .expect("the proprietor sells the manual");
    eprintln!("{line}");
    run(&mut world, 2.0);
    assert!(world
        .game()
        .achievements
        .named
        .contains("SPC_SPIRIT_HEALER"));
}

/// The camp's rest is the camp area's script, not the port's: `cam000ar_all_camps` answers AREA_LOAD_POST_LOAD_EXIT (39,
/// 0x129F) with a loop over `GetPartyPoolList` (0xB7C6) that, for each member (0xB85E), removes the injury effects whose
/// `injuries` row has `auto_remove` set (`GetM2DAInt(160, "auto_remove")`, 0xB936). All 13 injury rows have it. The
/// script restores no health and no mana or stamina (its only `SetCreatureProperty` calls are the camp-visit counter
/// 2019 and the chapter's own bookkeeping). So entering the camp area cures an injured hero with no port code.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn entering_the_camp_area_cures_injuries_through_its_script() {
    let mut world = taig_world();
    let hero = world.hero().expect("the hero");
    assert!(world.add_injury(hero, 7), "the Gaping Wound");
    assert!(world.add_injury(hero, 1), "the Cracked Skull");
    let injured = world.effect_summary(hero);
    assert!(injured.iter().any(|&(_, a)| a == 500_007));
    let dir = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let campaigns = Campaigns::discover(&dir);
    let node = campaigns
        .playable
        .first()
        .expect("a campaign")
        .areas()
        .into_iter()
        .find(|n| n.area.eq_ignore_ascii_case("cam100ar_camp_plains"))
        .expect("the camp is in the campaign");
    let data = dragonage::area::load_area(world.resources(), &node.area, &node.environment)
        .expect("the camp area");
    world.enter_area(&data).expect("enter the camp");
    run(&mut world, 2.0);
    let left: Vec<_> = world
        .effect_summary(hero)
        .into_iter()
        .filter(|&(_, a)| (500_001..500_014).contains(&a))
        .collect();
    assert!(
        left.is_empty(),
        "the camp script cured the injuries: {left:?}"
    );
    assert!(
        world.stats().errors.is_empty(),
        "{:?}",
        world.stats().errors
    );
}
