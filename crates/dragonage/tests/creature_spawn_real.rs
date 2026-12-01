//! A spawned creature's stats against the install's scripts and the 21 real saves (pass 396).
//!
//! `creature_core` (`AS_InitCreature`, 0xFC1F) builds a creature's stats from its class, its race, its package's
//! `Strategy` and the autoscale row of its rank. The class is its package's `StartingClass` (`packages_base`), not the
//! blueprint's `CurrentClass` base: the saves hold class 19 (Monster - Tank) for the Redcliffe undead, whose blueprint
//! says base 1 (Warrior). The expected bases for the undead come from the original Redcliffe castle save
//! (`sample_saves` Slot_13, hero level 19): the undead record `arl101cr_undead.utc` has level 12 (the area's
//! `MaxLevel` 13 less the rank's `nLevelScale` -1), Strength 36, Dexterity 30, Willpower 23, Magic 11, Cunning 12,
//! Constitution 40. The other saved bases are Health 171.9, Mana or stamina 78.75, Attack 60 and Defense 40.
//! The derived Attack and Defense totals also include the bonuses from effective Strength and Dexterity.
//!
//! Ignored: needs `DAO_PATH` (the install). Run:
//! `DAO_PATH=... cargo test -p dragonage --release --test creature_spawn_real -- --ignored --nocapture`.

use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use dragonage::campaigns::Campaigns;
use dragonage::rules::stats::{PROPERTY_BASE, PROPERTY_TOTAL};
use dragonage::rules::tables::{
    ATTACK, CONSTITUTION, CUNNING, CURRENT_CLASS, DEFENSE, DEXTERITY, EXPERIENCE, HEALTH, LEVEL,
    MAGIC, MANA_STAMINA, STRENGTH, WILLPOWER,
};
use dragonage::world::World;

fn game_dir() -> PathBuf {
    PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"))
}

/// `area` with a hero of `level`, as the harness's `start` builds it.
fn area_with_hero(area: &str, level: i32) -> World {
    let dir = game_dir();
    let (rm, names) = index_dao_with_names(&dir).expect("index the install");
    let rm = Arc::new(rm);
    let campaigns = Campaigns::discover(&dir);
    let campaign = campaigns.playable.first().expect("a campaign");
    let node = campaign
        .areas()
        .into_iter()
        .find(|n| n.area.eq_ignore_ascii_case(area))
        .expect("the area is in the campaign");
    let mut world = World::new(rm.clone());
    world.set_resource_names(&names);
    world.load_module(campaign).expect("load the module");
    let pc = world.create_fake_pc();
    world.set_player_class(pc, 1, level);
    world.enter_module(pc);
    let data = dragonage::area::load_area(&rm, &node.area, &node.environment).expect("the area");
    world.enter_area(&data).expect("enter the area");
    world
}

#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn the_redcliffe_undead_has_the_stats_the_original_saved() {
    let mut world = area_with_hero("arl101ar_redcliffe_night", 19);
    let undead = *world
        .objects_with_tag("arl101cr_undead")
        .first()
        .expect("an undead in the night area");
    let get = |world: &mut World, prop| world.creature_property(undead, prop, 1);
    // The class: Monster - Tank (package 2), not the blueprint's Warrior
    assert_eq!(get(&mut world, CURRENT_CLASS), 19.0, "class");
    assert_eq!(get(&mut world, LEVEL), 12.0, "level");
    assert_eq!(get(&mut world, EXPERIENCE), 49501.0, "experience");
    for (prop, expected, name) in [
        (STRENGTH, 36.0, "strength"),
        (DEXTERITY, 30.0, "dexterity"),
        (WILLPOWER, 23.0, "willpower"),
        (MAGIC, 11.0, "magic"),
        (CUNNING, 12.0, "cunning"),
        (CONSTITUTION, 40.0, "constitution"),
        (ATTACK, 83.0, "attack with Strength and Dexterity"),
        (DEFENSE, 60.0, "defense with Dexterity"),
    ] {
        assert_eq!(get(&mut world, prop), expected, "{name}");
    }
    assert_eq!(world.creature_property(undead, ATTACK, PROPERTY_BASE), 60.0);
    assert_eq!(
        world.creature_property(undead, DEFENSE, PROPERTY_BASE),
        40.0
    );
    // The saved base: 125 (the class row) times the rank's 0.9, with the level's growth; the stored maximum adds
    // 5 per point of Constitution above 10
    let health_base = world.creature_property(undead, HEALTH, 2);
    assert!(
        (health_base - 171.9).abs() < 0.01,
        "health base {health_base}"
    );
    let mana_base = world.creature_property(undead, MANA_STAMINA, 2);
    assert!((mana_base - 78.75).abs() < 0.01, "mana base {mana_base}");
}

/// The Dalish mirror's bereskarn (`bed110cr_bereskarn`, rank 3, package 2) at hero level 1 (pass 401). Its class is its
/// package's 19 (Monster - Tank, as the undead's); its level is the hero's, 1 (rank 3's `nLevelScale` is 0); the rank's
/// `fHealthScale` is 2.0 on the class's base 125, so the base is 250, and Constitution 16 adds 30: a maximum of 280.
/// Attack 60 and Defense 40 are the class row's. The spawn is hostile: the scenario fights it (`scripts/origin_dalish.txt`).
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn the_dalish_bereskarn_is_a_class_19_rank_3_boss_at_level_1() {
    let mut world = area_with_hero("bed110ar_elven_ruins", 1);
    let id = *world
        .objects_with_tag("bed110cr_bereskarn")
        .first()
        .expect("the bereskarn in the ruins");
    assert_eq!(world.creature_property(id, CURRENT_CLASS, 1), 19.0, "class");
    assert_eq!(world.creature_property(id, LEVEL, 1), 1.0, "level");
    assert_eq!(world.creature_property(id, STRENGTH, 1), 15.0, "strength");
    assert_eq!(
        world.creature_property(id, CONSTITUTION, 1),
        16.0,
        "constitution"
    );
    // The class row's Attack 60 is the base; the blueprint's TalentList holds 90078 (DARKSPAWN_PROPERTIES, passive
    // row 3: +7 Attack). Strength 15 and its Dexterity contribute separately from the passive.
    assert_eq!(world.creature_property(id, ATTACK, 2), 60.0, "attack base");
    assert_eq!(world.creature_property(id, DEXTERITY, PROPERTY_TOTAL), 13.0);
    assert_eq!(
        world.creature_property(id, ATTACK, PROPERTY_TOTAL),
        71.0,
        "attack"
    );
    // 150001 (TRAIT_FRAGILE, passive row 1001: Health -20, Defense -10, property 33 -5) is in its TalentList too.
    assert_eq!(
        world.creature_property(id, DEFENSE, 2),
        40.0,
        "defense base"
    );
    assert_eq!(
        world.creature_property(id, DEFENSE, PROPERTY_TOTAL),
        33.0,
        "defense"
    );
    let base = world.creature_property(id, HEALTH, 2);
    assert!((base - 250.0).abs() < 0.01, "health base {base}");
    let maximum = world.creature_property(id, HEALTH, 1);
    // 280 from the base and Constitution, less the TRAIT_FRAGILE passive's 20.
    assert!((maximum - 260.0).abs() < 0.01, "health maximum {maximum}");
}

/// Two live skeletons are staged as bodies. The real trigger wakes them, while
/// decorative dead skeletons in the same room stay dead and keep their own state.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn dalish_ambush_wakes_simulated_deaths_without_reviving_corpses() {
    use dragonage::events::{Event, EventType};

    let mut world = area_with_hero("bed110ar_elven_ruins", 1);
    let hero = world.hero().unwrap();
    let sleepers: Vec<_> = ["bed110cr_skeleton", "bed110cr_skeleton2"]
        .into_iter()
        .flat_map(|tag| world.objects_with_tag(tag))
        .copied()
        .filter(|&id| world.creature_dormant(id) && world.object(id).unwrap().position[0] > -80.0)
        .collect();
    assert_eq!(sleepers.len(), 2);
    let corpses: Vec<_> = world
        .objects_with_tag("bed110cr_skeleton")
        .iter()
        .copied()
        .filter(|&id| world.is_dead(id))
        .collect();
    assert!(!corpses.is_empty());
    for &sleeper in &sleepers {
        assert!(!world.is_dead(sleeper));
        assert!(world.is_disabled(sleeper));
        assert_eq!(world.disabled_by(sleeper), Some(1045));
    }
    world.tick_simulation(0.05); // Seed the presentation's held effect.
    let trigger = world.objects_with_tag("bed110tr_skeleton")[0];
    world.dispatch(Event::new(EventType::ENTER, hero, hero).delivered_to(trigger));
    world.tick_simulation(0.05);
    for sleeper in sleepers {
        assert!(!world.creature_dormant(sleeper), "the trigger released {sleeper:?}");
        assert!(!world.is_dead(sleeper));
        assert_eq!(world.activity_animation(sleeper).map(|(id, _)| id), Some(263));
    }
    assert!(corpses.into_iter().all(|corpse| world.is_dead(corpse)));
}

/// The spider trigger requests the appearance row. Both fresh and placed
/// creatures use the same animation and hold movement while it runs.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn dalish_spider_trigger_plays_the_authored_appearance() {
    use dragonage::events::{Event, EventType};

    let mut world = area_with_hero("bed110ar_elven_ruins", 1);
    let hero = world.hero().unwrap();
    world.object_mut(hero).unwrap().position = [12.2, 0.0, 0.0];
    let trigger = world.objects_with_tag("bed110tr_spider_north")[0];
    world.dispatch(Event::new(EventType::ENTER, hero, hero).delivered_to(trigger));
    let spiders: Vec<_> = world
        .objects_with_tag("bed110cr_weak_spider")
        .iter()
        .copied()
        .filter(|&id| world.object(id).unwrap().active)
        .collect();
    assert!(!spiders.is_empty(), "the trigger activates the area's spiders");
    for &id in &spiders {
        let (animation, time) = world.activity_animation(id).expect("the spider appears");
        assert_eq!((animation, time), (648, 0.0));
        assert!(world.is_disabled(id), "no ordinary move can replace appearance");
        assert_eq!(
            world.animation_entry_of(id, animation).and_then(|entry| entry.ani).as_deref(),
            Some("c_spidera.appr.ani")
        );
    }
    // Leave the timed animation body state and its movement hold together.
    for _ in 0..34 {
        world.tick_simulation(0.1);
    }
    for id in spiders {
        assert!(world.activity_animation(id).is_none());
    }
}

/// Ostagar's darkspawn against the Slot_2 save (the hero was level 4 when they spawned; the area band is levels 3 to
/// 7 and the rank's `nLevelScale` is -1, so level 3). `genlock_mace` is class 3 by its package 30 (the blueprint says
/// base 1): Strength 15, Dexterity 19, Willpower 16, Magic 10, Cunning 14, Constitution 14, Attack 55, Defense 50,
/// maximum health 110. `hurlock_mace` is class 1: 19, 18, 14, 10, 10, 17, Attack 60, Defense 45, health 135.8.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn ostagars_darkspawn_have_the_stats_the_original_saved() {
    let mut world = area_with_hero("pre100ar_kings_camp_night", 4);
    for (resref, class, attrs, attack, defense, attack_total, defense_total, health) in [
        (
            "genlock_mace",
            3.0,
            [15.0, 19.0, 16.0, 10.0, 14.0, 14.0],
            55.0,
            50.0,
            68.5,
            58.0,
            110.0,
        ),
        (
            "hurlock_mace",
            1.0,
            [19.0, 18.0, 14.0, 10.0, 10.0, 17.0],
            60.0,
            45.0,
            75.0,
            52.0,
            135.8,
        ),
    ] {
        let id = world
            .debug_spawn_creature(resref, "spawn_test", 300.0, 300.0)
            .expect("spawn");
        assert_eq!(world.creature_property(id, LEVEL, 1), 3.0, "{resref} level");
        assert_eq!(
            world.creature_property(id, CURRENT_CLASS, 1),
            class,
            "{resref} class"
        );
        for (prop, expected) in [STRENGTH, DEXTERITY, WILLPOWER, MAGIC, CUNNING, CONSTITUTION]
            .into_iter()
            .zip(attrs)
        {
            assert_eq!(
                world.creature_property(id, prop, 2),
                expected,
                "{resref} attribute {prop}"
            );
        }
        // The complete Slot_2 records for both templates hold Dexterity modifier -1, Attack
        // modifier +7 (DARKSPAWN_PROPERTIES) and Defense modifier 0. Their attribute bonuses
        // use the effective Dexterity. The saved base and the derived total are distinct checks.
        assert_eq!(world.creature_property(id, ATTACK, PROPERTY_BASE), attack);
        assert_eq!(world.creature_property(id, DEFENSE, PROPERTY_BASE), defense);
        assert_eq!(
            world.creature_property(id, DEXTERITY, PROPERTY_TOTAL),
            attrs[1] - 1.0
        );
        assert!(world.creature_ability_list(id).contains(&90078));
        assert_eq!(
            world.creature_property(id, ATTACK, PROPERTY_TOTAL),
            attack_total,
            "{resref} attack"
        );
        assert_eq!(
            world.creature_property(id, DEFENSE, PROPERTY_TOTAL),
            defense_total,
            "{resref} defense"
        );
        let maximum = world.creature_property(id, HEALTH, 1);
        assert!(
            (maximum - health).abs() < 0.01,
            "{resref} health {maximum} against {health}"
        );
    }
}

/// The Ruined Taig's darkspawn take the rank of their area INSTANCE (`Rank` in the `.are`'s CreatureList), not their
/// blueprint's (pass 421). `genlock_sbow_dagger`'s blueprint is rank 2; the instance at (-342.9, -155.3) is rank 1.
/// The original's saves hold rank 1 for this template (the tower areas: `genlock_sbow_dagger` rank 1, class 1,
/// hp_base 42.4 at level 2 = (100 + 6 x 1) x 0.4, Constitution 14), and a dead Taig body keeps its instance rank 1
/// while its blueprint's is 0. At hero level 1 the instance's level is max(1, 1 - 3) = 1: base (100) x 0.4 = 40, and
/// Constitution 13 adds 5 x 3, a maximum of 55.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn the_taig_darkspawn_take_their_instance_rank_not_their_blueprint_rank() {
    let mut world = area_with_hero("bdn200ar_ruined_taig", 1);
    let target = [-342.9_f32, -155.3];
    let id = *world
        .objects_with_tag("genlock_sbow_dagger")
        .iter()
        .find(|&&id| {
            let p = world.object(id).expect("the object").position;
            (p[0] - target[0]).abs() < 0.5 && (p[1] - target[1]).abs() < 0.5
        })
        .expect("the rank 1 genlock_sbow_dagger of the ambush group");
    assert_eq!(world.creature_property(id, CURRENT_CLASS, 1), 1.0, "class");
    assert_eq!(world.creature_property(id, LEVEL, 1), 1.0, "level");
    let base = world.creature_property(id, HEALTH, 2);
    assert!(
        (base - 40.0).abs() < 0.01,
        "health base {base} (rank 1: 100 x 0.4)"
    );
    let maximum = world.creature_property(id, HEALTH, 1);
    assert!((maximum - 55.0).abs() < 0.01, "health maximum {maximum}");
}

#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn the_taigs_dead_genlock_bodies_spawn_dead() {
    let world = area_with_hero("bdn200ar_ruined_taig", 1);
    let bodies = world.objects_with_tag("bdn200cr_dead_genlock_cut1");
    assert_eq!(bodies.len(), 1, "the body at the signet door");
    assert!(
        world.is_dead(bodies[0]),
        "CREATURE_SPAWN_DEAD 1 spawns it dead"
    );
    let live = world.objects_with_tag("genlock_alpha_dual_axes");
    assert!(!world.is_dead(live[0]), "an ordinary darkspawn is alive");
}

/// Pass 671: a creature moves at its appearance row's speeds (`Game_WalkSpeed`, `Game_RunSpeed`, `Game_CbtSpeed`; exe
/// `0xa6b2b0` reads them, the movement controller `0xa63120` picks one), not at one walk and one run for every body. The
/// hurlock row (`Hurlock - Normal`, id 16) is 1.54, 6.0 and 4.66 as the install's `appearance` table says; a sheathed
/// hurlock runs at 6.0 and one with its weapons drawn (the combat stance) at 4.66 whether it walks or runs.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn a_hurlock_moves_at_its_appearance_rows_speeds() {
    let mut world = area_with_hero("pre100ar_kings_camp_night", 4);
    let id = world
        .debug_spawn_creature("hurlock_mace", "spawn_test", 300.0, 300.0)
        .expect("spawn");
    let speeds = world.appearance_speeds(id).expect("the appearance row");
    assert_eq!((speeds.walk, speeds.run, speeds.combat), (1.54, 6.0, 4.66));
    assert_eq!(speeds.of_move(true, false), 6.0);
    assert_eq!(speeds.of_move(false, false), 1.54);
    assert_eq!(speeds.of_move(true, true), 4.66);
    assert_eq!(speeds.of_move(false, true), 4.66);
}

/// Original Slot 2's two level-one team-6 soldiers have 40 health, base armour zero and
/// an armour modifier of 7 from their gear. The native load of a fresh Rust night camp
/// kept property 11 missing when the port had omitted that equipment-only row.
#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn a_fresh_ostagar_raid_saves_the_soldiers_worn_armour() {
    use dragonage::rules::tables::ARMOR;
    use dragonage::save_session::restore_from_tree;
    use dragonage::save_snapshot::Clock;

    let world = area_with_hero("pre100ar_kings_camp_night", 4);
    let soldiers = world.objects_with_tag("pre100cr_soldier_2");
    assert_eq!(soldiers.len(), 2);
    for &soldier in soldiers {
        assert_eq!(
            world.creature_property_read(soldier, HEALTH, PROPERTY_TOTAL),
            40.0
        );
        assert_eq!(
            world.creature_property_read(soldier, ARMOR, PROPERTY_TOTAL),
            7.0
        );
    }
    let snapshot = world.snapshot(Clock { seconds: 0 }).expect("save the camp");
    let saved = restore_from_tree(&snapshot).expect("read the saved camp");
    let soldiers: Vec<_> = saved
        .creatures
        .iter()
        .filter(|creature| creature.template == "pre100cr_soldier_2_combat")
        .collect();
    assert_eq!(soldiers.len(), 2);
    for soldier in soldiers {
        assert!(
            soldier.modifiers.contains(&(ARMOR, 7.0)),
            "saved armour modifiers: {:?}",
            soldier.modifiers
        );
    }
}

#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn both_dalish_elfroot_plants_transfer_their_authored_loot_once() {
    use dragonage::actions::{new_command, Body, CommandType, Status};

    let mut world = area_with_hero("bed100ar_forest_clearing", 1);
    let hero = world.hero().unwrap();
    let plants = world.objects_with_tag("genip_herb_07_autoloot").to_vec();
    assert_eq!(plants.len(), 2);
    let elfroot_units = |world: &World| {
        world.debug_backpack_items("gen_im_cft_reg_elfroot")
            .into_iter()
            .map(|(item, _, _)| world.item_stack_of(item).unwrap_or(1))
            .sum::<i32>()
    };
    let mut expected = elfroot_units(&world);
    for plant in plants {
        assert!(world.is_lootable(plant));
        let [x, y, z] = world.object(plant).unwrap().position;
        world.object_mut(hero).unwrap().position = [x, y + 0.6, z];
        for newly_looted in [true, false] {
            world.take_requests();
            assert!(!world.click_placeable(hero, plant));
            let use_plant = new_command(CommandType::UseObject, Body::Use { target: plant });
            world.add_command(hero, &use_plant, true, false, None);
            for _ in 0..10 {
                world.tick(0.03);
            }
            assert_eq!(use_plant.borrow().status, Status::Done);
            assert_eq!(use_plant.borrow().result, 1);
            expected += i32::from(newly_looted);
            assert_eq!(elfroot_units(&world), expected);
            assert!(!world.is_lootable(plant));
            assert!(world.take_requests().iter().all(|request| request.routine != "OpenInventory"));
        }
    }
}
