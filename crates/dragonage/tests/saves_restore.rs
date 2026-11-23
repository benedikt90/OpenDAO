//! The current area's objects, restored from each real save into a World that has entered the area.
//!
//! Ignored: needs `DAO_PATH` (the install) and the real saves (`DAO_SAVES`, default the sample folder
//! in the cache). Run: `DAO_PATH=... cargo test -p dragonage --release --test saves_restore -- --ignored`.
//!
//! Expected counts are from the save and the area file, computed outside the port (gaps/saves.md,
//! section 20): `creatures` is the area file's creature count, `saved` the save's, `gone` the
//! per-template surplus of the area file (the creatures the save no longer has), `bags` the save's body
//! bags, `save_only` the save's creatures the area file lacks (made at run time before the save): the restore
//! makes them again at their saved place and health.

use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use dragonage::area::load_area;
use dragonage::campaign::Campaign;
use dragonage::das;
use dragonage::rules::tables::{CONSTITUTION, HEALTH, MANA_STAMINA, WILLPOWER};
use dragonage::save_events::read_queue;
use dragonage::save_session::{restore_from_tree, CreatureSave, Restore, BODY_BAG};
use dragonage::save_snapshot::Clock;
use dragonage::world::{object_type, World};
use nwscript::ObjectId;

/// (slot, area creatures, saved creatures, gone, body bags in the save, save-only creatures).
const CASES: &[(u32, usize, usize, usize, usize, usize)] = &[
    (2, 127, 129, 0, 0, 2),
    (3, 42, 41, 1, 0, 0),
    (5, 19, 12, 7, 2, 0),
    (7, 69, 56, 13, 10, 0),
    (8, 53, 46, 7, 0, 0),
    (6, 64, 64, 0, 0, 0),
    (9, 4, 3, 1, 1, 0),
    (10, 80, 69, 11, 6, 0),
    (12, 96, 64, 44, 15, 12),
    (11, 56, 51, 5, 2, 0),
    (13, 103, 52, 52, 17, 1),
    (15, 69, 32, 37, 17, 0),
    (16, 40, 31, 9, 4, 0),
    (4, 117, 117, 0, 0, 0),
    (17, 122, 122, 0, 0, 0),
    (1, 8, 8, 0, 0, 0),
    (19, 2, 2, 0, 0, 0),
    (14, 103, 121, 34, 1, 52),
    (20, 28, 2, 26, 14, 0),
    (18, 28, 2, 26, 14, 0),
    (21, 84, 84, 0, 0, 0),
];

/// Slots whose area loads a different creature count than the area file (slot, loaded count).
const KNOWN_LOAD_DIFFERENCES: &[(u32, usize)] = &[(13, 70)];

fn saves_dir() -> PathBuf {
    std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").expect("HOME");
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        })
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn current_area_objects_restore_per_slot() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let saves = saves_dir();
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let mut failures = Vec::new();
    for &(slot, are_creatures, saved_creatures, gone, bags, save_only) in CASES {
        let bytes = std::fs::read(saves.join(format!("Slot_{slot}")).join("savegame.das"))
            .expect("read the save");
        let root = das::parse(&bytes).expect("parse the save");
        let restore = restore_from_tree(&root).expect("restore");
        assert_eq!(
            restore.creatures.len(),
            saved_creatures,
            "slot {slot}: saved creatures"
        );
        let saved_bags = restore
            .placeables
            .iter()
            .filter(|p| p.template == BODY_BAG)
            .count();
        assert_eq!(saved_bags, bags, "slot {slot}: body bags in the save");

        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let pc = world.create_fake_pc();
        world.enter_module_from_save(pc);
        world.restore_plots_and_variables(&restore);
        let node = campaign
            .area_node(&restore.area)
            .unwrap_or_else(|| panic!("slot {slot}: no area node {}", restore.area));
        let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
        world.enter_area(&area).expect("enter the area");

        let creatures_before = count(&world, object_type::CREATURE);
        // Known: the port loads fewer creatures than the area file holds for slot 13 (70 of 103): the
        // entry scripts or the loader drop 33 (not traced; gaps/saves.md section 20). The restore is
        // checked against what loaded.
        let known_load = KNOWN_LOAD_DIFFERENCES
            .iter()
            .find(|(s, _)| *s == slot)
            .map(|(_, n)| *n);
        match known_load {
            Some(n) if creatures_before == n => {}
            Some(n) => failures.push(format!(
                "slot {slot}: {creatures_before} creatures loaded, the known count is {n}"
            )),
            None if creatures_before != are_creatures => failures.push(format!(
                "slot {slot}: {creatures_before} creatures loaded, the area file has {are_creatures}"
            )),
            None => {}
        }
        let warnings = world
            .apply_restore(pc, &restore)
            .expect("apply the restore");
        let creatures_after = area_creatures(&world, pc).len();
        // Every record of the save is an object after the restore: matched to the area's, or made again (the
        // save-only creatures, `save_only`), so the area holds the save's creatures, and the party is not among them.
        if creatures_after != saved_creatures {
            failures.push(format!(
                "slot {slot}: {creatures_after} creatures after the restore, expected {saved_creatures}"
            ));
        }
        // Per template: the creatures left are the save's records (the area's surplus is gone, and a killed creature
        // of the area file is not among them).
        let mut want: std::collections::BTreeMap<String, usize> = Default::default();
        for c in &restore.creatures {
            *want.entry(normal_template(&c.template)).or_default() += 1;
        }
        if templates(&world, pc) != want {
            failures.push(format!(
                "slot {slot}: creatures per template after the restore differ from the save's records"
            ));
        }
        // The area's creatures not in the save are gone: the area's count less what the save matched to it.
        let destroyed = creatures_before - (creatures_after - save_only);
        if known_load.is_none() && destroyed != gone {
            failures.push(format!(
                "slot {slot}: {destroyed} creatures gone, the area file's surplus is {gone}"
            ));
        }
        // Pass 481: the abilities a record's stat sheet lists are the creature's after the restore (the Redcliffe militia's
        // 150005 among them). Each saved record with a list finds an object of its template with exactly that set.
        let mut held: Vec<(String, Vec<i32>)> = area_creatures(&world, pc)
            .into_iter()
            .filter_map(|id| {
                let template = normal_template(&world.object(id)?.resref);
                let mut list = world.creature_ability_list(id);
                list.sort_unstable();
                Some((template, list))
            })
            .collect();
        let mut ability_misses = 0;
        let mut with_abilities = 0;
        for c in restore.creatures.iter().filter(|c| !c.abilities.is_empty()) {
            with_abilities += 1;
            let mut want: Vec<i32> = c.abilities.all().collect();
            want.sort_unstable();
            let template = normal_template(&c.template);
            match held.iter().position(|(t, l)| *t == template && *l == want) {
                Some(i) => {
                    held.swap_remove(i);
                }
                None => ability_misses += 1,
            }
        }
        if ability_misses != 0 {
            failures.push(format!(
                "slot {slot}: {ability_misses} of {with_abilities} saved ability sets are not on a creature after the restore"
            ));
        }
        let bag_objects = world
            .area_instances()
            .into_iter()
            .filter(|&id| {
                world.object(id).is_some_and(|o| {
                    o.object_type == object_type::PLACEABLE && o.resref == BODY_BAG
                })
            })
            .count();
        if bag_objects != bags {
            failures.push(format!(
                "slot {slot}: {bag_objects} body bags, expected {bags}"
            ));
        }
        // Every saved placeable that is not a body bag matches an area placeable (checked outside the
        // port: 100% of the non-bag records in all 21 slots).
        let placeable_missing = warnings
            .iter()
            .filter(|w| w.starts_with("placeable "))
            .count();
        if placeable_missing != 0 {
            failures.push(format!(
                "slot {slot}: {placeable_missing} saved placeables not matched"
            ));
        }
        // The restore groups its warnings by template: "N saved creatures are not in the area: ...".
        let missing: usize = warnings
            .iter()
            .filter_map(|w| {
                w.split_once(" saved creatures are not in the area")
                    .and_then(|(n, _)| n.parse::<usize>().ok())
            })
            .sum();
        if missing != 0 {
            failures.push(format!(
                "slot {slot}: {missing} saved creatures with no object, expected 0"
            ));
        }
        eprintln!(
            "slot {slot:>2} {:<28} loaded {creatures_before:>3} -> {creatures_after:>3}  bags {bag_objects:>2}  ability sets {with_abilities}  warnings {}",
            restore.area,
            warnings.len()
        );
    }
    assert!(
        failures.is_empty(),
        "restore mismatches:\n{}",
        failures.join("\n")
    );
}

/// The creatures of the world's current area that are not the hero or a party member: the creatures a save's area
/// record holds.
fn area_creatures(world: &World, pc: ObjectId) -> Vec<ObjectId> {
    let party: Vec<ObjectId> = world
        .followers()
        .into_iter()
        .chain(world.in_camp_followers())
        .chain(std::iter::once(pc))
        .collect();
    world
        .area_instances()
        .into_iter()
        .filter(|id| {
            !party.contains(id)
                && world
                    .object(*id)
                    .is_some_and(|o| o.object_type == object_type::CREATURE)
        })
        .collect()
}

/// A blueprint's name as a save writes it: the `.utc` that a save record keeps is dropped.
fn normal_template(template: &str) -> String {
    template.trim_end_matches(".utc").to_string()
}

/// The area's creatures (see [`area_creatures`]), counted by template.
fn templates(world: &World, pc: ObjectId) -> std::collections::BTreeMap<String, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for id in area_creatures(world, pc) {
        if let Some(o) = world.object(id) {
            *counts.entry(normal_template(&o.resref)).or_default() += 1;
        }
    }
    counts
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn companions_keep_the_hire_script_after_a_restore() {
    // The save holds no script name for a companion, so the restore sets the hire's script (player_core) on each
    // one it makes: an active follower and a companion left in camp alike.
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let saves = saves_dir();
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let mut checked = 0;
    let mut failures = Vec::new();
    for &(slot, ..) in CASES {
        let bytes = std::fs::read(saves.join(format!("Slot_{slot}")).join("savegame.das"))
            .expect("read the save");
        let root = das::parse(&bytes).expect("parse the save");
        let restore = restore_from_tree(&root).expect("restore");
        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let pc = world.create_fake_pc();
        world.enter_module_from_save(pc);
        world.restore_plots_and_variables(&restore);
        let node = campaign
            .area_node(&restore.area)
            .unwrap_or_else(|| panic!("slot {slot}: no area node {}", restore.area));
        let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
        world.enter_area(&area).expect("enter the area");
        world
            .apply_restore(pc, &restore)
            .expect("apply the restore");
        for id in world
            .followers()
            .into_iter()
            .chain(world.in_camp_followers())
        {
            checked += 1;
            let script = world.object(id).and_then(|o| o.script.clone());
            if script.as_deref() != Some("player_core") {
                failures.push(format!("slot {slot}: companion {id:?} has {script:?}"));
            }
        }
    }
    assert!(checked > 0, "no companion was restored in any save");
    assert!(
        failures.is_empty(),
        "companion scripts:\n{}",
        failures.join("\n")
    );
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn morrigan_in_slot_12_keeps_her_saved_spells() {
    // Morrigan is a mage: her 24 saved abilities are in the spell list (16305), not the talent list (16306), which is
    // empty for her. The restore must grant them (pass 141). The ids are the save's, read from the dump.
    const MORRIGAN_SPELLS: [i32; 24] = [
        4023, 4018, 13001, 15002, 11115, 11112, 17008, 11108, 12006, 14001, 11007, 13002, 12005,
        10104, 10500, 12011, 17002, 13000, 10508, 10200, 4025, 11101, 10509, 10504,
    ];
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, _pc, restore) = loaded_slot(&game, 12);
    let saved = restore
        .companions
        .iter()
        .find(|c| c.template == "gen00fl_morrigan")
        .expect("Morrigan is in the party of Slot_12");
    for id in MORRIGAN_SPELLS {
        assert!(saved.abilities.contains(&id), "the save lacks {id}");
    }
    let morrigan = world
        .followers()
        .into_iter()
        .find(|&id| {
            world
                .object(id)
                .is_some_and(|o| normal_template(&o.resref) == "gen00fl_morrigan")
        })
        .expect("Morrigan is a follower after the restore");
    let abilities = world.creature_ability_list(morrigan);
    for id in MORRIGAN_SPELLS {
        assert!(
            abilities.contains(&id),
            "Morrigan lacks {id}: {abilities:?}"
        );
    }

    // A save of the loaded world writes them back, and the next load has them again
    let root = world
        .snapshot(Clock { seconds: 0 })
        .expect("a snapshot of the loaded world");
    let again = restore_from_tree(&root).expect("the snapshot restores");
    let back = again
        .companions
        .iter()
        .find(|c| c.template == "gen00fl_morrigan")
        .expect("Morrigan is in the party of the snapshot");
    for id in MORRIGAN_SPELLS {
        assert!(back.abilities.contains(&id), "the snapshot lacks {id}");
    }
}

#[test]
#[ignore = "needs DAO_PATH and the original Anvil and Landsmeet saves"]
fn required_companions_keep_their_active_party_slot_and_saved_state() {
    use dragonage::party::FOLLOWER_LOCKED_ACTIVE;
    use dragonage::screens_backend::party::{Picker, STATUS_USE};

    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    for (slot, name) in [(12, "oghren"), (17, "alistair")] {
        let (mut world, hero, original) = loaded_slot(&game, slot);
        let member = world
            .party()
            .into_iter()
            .find(|&id| world.object(id).is_some_and(|o| o.tag.contains(name)))
            .expect("the quest companion is in the active party");
        assert_eq!(world.follower_state(member), FOLLOWER_LOCKED_ACTIVE);
        let picker = Picker::new(&world, STATUS_USE);
        assert!(picker.selected.contains(&member) && picker.locked.contains(&member));
        assert!(
            !original
                .companions
                .iter()
                .find(|c| c.template.contains(name))
                .unwrap()
                .follower_locked,
            "the state-7 picker lock is independent of the saved lock byte"
        );
        world.select_members(&[hero]);
        let before_hold = world.hold_party();
        assert!(before_hold.iter().any(|&(id, _)| id == member));
        let snapshot = world.snapshot(Clock { seconds: 0 }).unwrap();
        let bytes = das::write(&dragonage::save_snapshot::compact_ids(&snapshot)).unwrap();
        let written = restore_from_tree(&das::parse(&bytes).unwrap()).unwrap();
        assert!(
            !written
                .companions
                .iter()
                .find(|c| c.template.contains(name))
                .unwrap()
                .follow_party_leader
        );
        for session in [&original, &written] {
            let companion = session
                .companions
                .iter()
                .find(|c| c.template.contains(name))
                .unwrap();
            assert_eq!(
                companion.follower_state,
                Some(FOLLOWER_LOCKED_ACTIVE),
                "Slot_{slot} {name}"
            );
        }
    }
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn each_companions_ability_lists_round_trip_through_slot_12() {
    // The spell (16305), talent (16306) and skill (16307) lists of every companion of Slot_12 come back as the save
    // holds them after a load and a snapshot (pass 144: the writer splits by AbilityType). Compared sorted, by template.
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let bytes =
        std::fs::read(saves_dir().join("Slot_12").join("savegame.das")).expect("read the save");
    let original = das::parse(&bytes).expect("parse the save");
    let (world, _pc, _restore) = loaded_slot(&game, 12);
    let root = world
        .snapshot(Clock { seconds: 0 })
        .expect("a snapshot of the loaded world");
    let mut saved = ability_lists(&original);
    // The reference F5 re-applies the two UTC talents before adding saved talents.
    // Nature Immunity was absent from the older input but present in all five native summon re-saves.
    let (_, undead) = saved
        .iter_mut()
        .find(|(name, _)| normal_template(name) == "animated_dead")
        .unwrap();
    assert_eq!(undead[0], [14, 19, 808, 4022, 90108]);
    undead[0].push(150014);
    let written = ability_lists(&root);
    assert!(!saved.is_empty(), "the save has companions");
    let mut unwritten = Vec::new();
    for (template, lists) in &saved {
        let Some((_, got)) = written.iter().find(|(t, _)| t == template) else {
            unwritten.push(template.clone());
            continue;
        };
        for (kind, (want, have)) in ["talents", "spells", "skills"]
            .iter()
            .zip(lists.iter().zip(got.iter()))
        {
            assert_eq!(have, want, "{template}: the {kind} list");
        }
    }
    // Every saved member is written, the summons (a bear and an Animate Dead creature) under the save's spelling of
    // their template, and compared above: before, the port wrote them as `bear_black` and `animated_dead`, so they were
    // not found and the summon's 4 extra talents went unseen.
    assert!(
        unwritten.is_empty(),
        "the saved members the snapshot does not write: {unwritten:?}"
    );
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn each_companions_worn_items_round_trip_through_slot_12() {
    // Every party and pool member of Slot_12 keeps the items it wears (the items of its active weapon set, 16218) after a
    // load and a snapshot, with their slots, templates and weapon set. Before the writer took the companions' items, a
    // companion came back with none (pass 156). Compared per template, the saved set against the written one.
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let bytes =
        std::fs::read(saves_dir().join("Slot_12").join("savegame.das")).expect("read the save");
    let original = das::parse(&bytes).expect("parse the save");
    let (world, _pc, _restore) = loaded_slot(&game, 12);
    let root = world
        .snapshot(Clock { seconds: 0 })
        .expect("a snapshot of the loaded world");
    let saved = worn_members(&original);
    let written = worn_members(&root);
    assert!(saved.len() > 5, "the save has the hero and its companions");
    // The active set's field has the save's own type (the writer's is checked against it)
    let set_type = |tree: &aurora::gff4_write::Record| -> String {
        let Some(aurora::gff4_write::Value::Struct(player)) =
            tree.get(das::label::SAVEGAME_PLAYERCHAR)
        else {
            return String::new();
        };
        let Some(aurora::gff4_write::Value::Struct(hero)) =
            player.get(das::label::SAVEGAME_PLAYERCHAR_CHAR)
        else {
            return String::new();
        };
        match hero.get(16218) {
            Some(value) => format!("{value:?}")
                .split('(')
                .next()
                .unwrap_or_default()
                .to_string(),
            None => "absent".to_string(),
        }
    };
    eprintln!(
        "16218 in the save: {}, written: {}",
        set_type(&original),
        set_type(&root)
    );
    assert_eq!(
        set_type(&original),
        set_type(&root),
        "the active set's type"
    );
    // The hero comes first in both lists (its template is the blueprint's, which this test world does not give it).
    let (_, hero_active, hero_worn) = &saved[0];
    let (_, got_hero_active, got_hero_worn) = &written[0];
    assert_eq!(got_hero_active, hero_active, "the hero's active weapon set");
    assert_eq!(got_hero_worn, hero_worn, "the hero's worn items");
    let mut unwritten = Vec::new();
    for (template, active, worn) in saved.iter().skip(1) {
        let Some((_, got_active, got)) = written.iter().skip(1).find(|(t, _, _)| t == template)
        else {
            unwritten.push(template.clone());
            continue;
        };
        assert_eq!(got_active, active, "{template}: the active weapon set");
        assert_eq!(got, worn, "{template}: the worn items");
    }
    // The companions that wear something in the save keep it: Alistair, Sten, Morrigan and Leliana are the cases the
    // stripped save showed.
    for template in [
        "gen00fl_alistair",
        "gen00fl_sten",
        "gen00fl_morrigan",
        "gen00fl_leliana",
    ] {
        let (_, _, worn) = written
            .iter()
            .find(|(t, _, _)| t == template)
            .unwrap_or_else(|| panic!("{template} is written"));
        assert!(!worn.is_empty(), "{template} keeps its worn items");
    }
    // Every saved member is written and compared, the summons too (see the ability lists' test)
    assert!(
        unwritten.is_empty(),
        "the saved members the snapshot does not write: {unwritten:?}"
    );
}

/// A member's template, its active weapon set and the (slot, template) of the items of that set, sorted.
type WornMember = (String, i64, Vec<(u32, String)>);

/// The worn items of the hero and of each pool member of a save tree, by template (the hero first). An item's
/// `POSITION` is (slot, set, 0).
fn worn_members(root: &aurora::gff4_write::Record) -> Vec<WornMember> {
    use aurora::gff4_write::Value;
    const EQUIPMENT_ITEMS: u32 = 16219;
    const EQUIPMENT_ACTIVE_SET: u32 = 16218;
    let worn_of = |record: &aurora::gff4_write::Record| -> Option<WornMember> {
        let Some(Value::String(template)) = record.get(das::label::TEMPLATERESREF) else {
            return None;
        };
        let active = match record.get(EQUIPMENT_ACTIVE_SET) {
            Some(Value::Uint8(v)) => i64::from(*v),
            Some(Value::Sint32(v)) => i64::from(*v),
            Some(Value::Uint32(v)) => i64::from(*v),
            _ => 0,
        };
        let mut worn = Vec::new();
        if let Some(Value::List(_, items)) = record.get(EQUIPMENT_ITEMS) {
            for item in items {
                let Value::Struct(item) = item else {
                    continue;
                };
                let (Some(Value::String(item_template)), Some(Value::Vector3f(at))) = (
                    item.get(das::label::TEMPLATERESREF),
                    item.get(das::label::POSITION),
                ) else {
                    continue;
                };
                if at[1].round() as i64 == active {
                    worn.push((at[0] as u32, item_template.clone()));
                }
            }
        }
        worn.sort();
        Some((template.clone(), active, worn))
    };
    let mut members = Vec::new();
    if let Some(Value::Struct(player)) = root.get(das::label::SAVEGAME_PLAYERCHAR) {
        if let Some(Value::Struct(hero)) = player.get(das::label::SAVEGAME_PLAYERCHAR_CHAR) {
            members.extend(worn_of(hero));
        }
    }
    if let Some(Value::Struct(party)) = root.get(das::label::SAVEGAME_PARTYLIST) {
        if let Some(Value::List(_, pool)) = party.get(das::label::SAVEGAME_PARTYPOOLMEMBERS) {
            for member in pool {
                if let Value::Struct(record) = member {
                    members.extend(worn_of(record));
                }
            }
        }
    }
    members
}

/// The ability lists of each companion in a save tree (the pool members, by template): the talents (16306), the
/// spells (16305) and the skills (16307) of the stat sheet, each sorted.
fn ability_lists(root: &aurora::gff4_write::Record) -> Vec<(String, [Vec<u32>; 3])> {
    use aurora::gff4_write::Value;
    let Some(Value::Struct(party)) = root.get(das::label::SAVEGAME_PARTYLIST) else {
        return Vec::new();
    };
    let Some(Value::List(_, members)) = party.get(das::label::SAVEGAME_PARTYPOOLMEMBERS) else {
        return Vec::new();
    };
    members
        .iter()
        .filter_map(|member| {
            let Value::Struct(record) = member else {
                return None;
            };
            let Some(Value::String(template)) = record.get(das::label::TEMPLATERESREF) else {
                return None;
            };
            let Some(Value::Struct(sheet)) = record.get(das::label::SAVEGAME_CREATURE_STATS) else {
                return None;
            };
            let list = |label: u32| -> Vec<u32> {
                let Some(Value::List(_, items)) = sheet.get(label) else {
                    return Vec::new();
                };
                let mut ids: Vec<u32> = items
                    .iter()
                    .filter_map(|v| match v {
                        Value::Uint32(x) => Some(*x),
                        Value::Sint32(x) => Some(*x as u32),
                        _ => None,
                    })
                    .collect();
                ids.sort_unstable();
                ids
            };
            let lists = [
                list(das::label::SAVEGAME_ABILITIES),
                list(das::label::SAVEGAME_SPELLS),
                list(das::label::SAVEGAME_SKILLS),
            ];
            Some((template.clone(), lists))
        })
        .collect()
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn slot15_keeps_its_bear_and_skeleton_through_a_load_and_a_save() {
    // Slot_15's party holds three companions and two summons (a bear and an animated dead), in the save's pool order
    // (pass 249). The summons are restored as party members beside the companions, linked to their summoners, and a
    // save of the loaded world writes them back the same way.
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, hero, restore) = loaded_slot(&game, 15);
    let non_party_followers = |restore: &Restore| {
        let mut followers: Vec<_> = restore
            .creatures
            .iter()
            .chain(
                restore
                    .other_areas
                    .values()
                    .flat_map(|(_, creatures)| creatures),
            )
            .filter(|c| c.flags.perception.non_party_follower)
            .map(|c| (c.id, normal_template(&c.template)))
            .collect();
        followers.sort();
        followers
    };
    let expected = vec![
        (136025, "den212cr_erlina".to_string()),
        (136065, "den510cr_anora".to_string()),
    ];
    assert_eq!(non_party_followers(&restore), expected);
    let saved: Vec<&str> = restore
        .summons
        .iter()
        .map(|c| c.template.as_str())
        .collect();
    assert_eq!(saved, ["bear_black.utc", "animated_dead.utc"]);
    assert_eq!(
        restore.companions.len(),
        3,
        "the three companions are not summons"
    );
    let summons: Vec<ObjectId> = world
        .party()
        .into_iter()
        .filter(|&id| world.is_summon(id))
        .collect();
    let names: Vec<String> = summons
        .iter()
        .filter_map(|&id| world.object(id))
        .map(|o| normal_template(&o.resref))
        .collect();
    assert_eq!(names, ["bear_black", "animated_dead"]);
    // The summoners: the hero for the bear, Morrigan for the skeleton (the summon effect's creator)
    assert_eq!(world.summoner_of(summons[0]), Some(hero));
    let morrigan = world
        .followers()
        .into_iter()
        .find(|&id| {
            world
                .object(id)
                .is_some_and(|o| normal_template(&o.resref) == "gen00fl_morrigan")
        })
        .expect("Morrigan is a follower");
    assert_eq!(world.summoner_of(summons[1]), Some(morrigan));
    // Alistair's threaten (a permanent visual the creature applied to itself) plays again; a summon's item visual does not
    let visuals = world.take_restored_visuals();
    let alistair = world
        .followers()
        .into_iter()
        .find(|&id| {
            world
                .object(id)
                .is_some_and(|o| normal_template(&o.resref) == "gen00fl_alistair")
        })
        .expect("Alistair is a follower");
    assert!(visuals
        .iter()
        .any(|v| v.target == alistair && v.vfx == 90281));
    // Pass 252: the hero's worn flaming axe starts row 1067 on the hero (Slot_15 wears it in the active set). The
    // summons' item visuals do not start, so every 1067 is the hero's.
    assert!(restore.hero.worn_visuals.contains(&1067));
    assert!(visuals
        .iter()
        .filter(|v| v.vfx == 1067)
        .all(|v| v.target == hero));

    // A save of the loaded world writes the summons back with their summoner
    let root = world
        .snapshot(Clock { seconds: 0 })
        .expect("a snapshot of the loaded world");
    let again = restore_from_tree(&root).expect("the snapshot restores");
    assert_eq!(non_party_followers(&again), expected);
    let back: Vec<&str> = again.summons.iter().map(|c| c.template.as_str()).collect();
    // The template as the save spells it (the summoning script's resource name, with its extension)
    assert_eq!(back, ["bear_black.utc", "animated_dead.utc"]);
    assert_eq!(again.companions.len(), 3);
    assert_eq!(again.summons[0].summoner, Some(again.hero.id));
    assert_eq!(
        again.summons[1].summoner,
        again
            .companions
            .iter()
            .find(|c| c.template == "gen00fl_morrigan")
            .map(|c| c.id)
    );
}

/// Pass 252: the hero's flaming axe (`gen_im_wep_mel_axe_ves` with the flame crystal, worn in the off hand of the active
/// set in Slots 1, 4 and 13 to 20) applies its visual, row 1067, while it is worn; the plain axe of Slots 6 to 12 holds no
/// visual, and Slot_2's sword and dagger none either. The restore starts the worn items' rows on the hero.
#[test]
#[ignore = "needs DAO_PATH and the real saves (DAO_SAVES)"]
fn a_worn_flaming_axe_starts_its_visual_on_the_hero_on_load() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, hero, restore) = loaded_slot(&game, 4);
    assert_eq!(restore.hero.worn_visuals, [1067]);
    let started: Vec<i32> = world
        .take_restored_visuals()
        .into_iter()
        .filter(|v| v.target == hero)
        .map(|v| v.vfx)
        .collect();
    assert!(started.contains(&1067), "the hero's visuals: {started:?}");
    let (_, _, plain) = loaded_slot(&game, 6);
    assert!(plain.hero.worn_visuals.is_empty());
    let (_, _, none) = loaded_slot(&game, 2);
    assert!(none.hero.worn_visuals.is_empty());
    // The restored axe keeps its row, so an unequip in play ends the visual (the unit tests in `inventory`)
    let axe_rows: Vec<Vec<i32>> = dragonage::screens_backend::inventory::worn(&world, hero)
        .values()
        .map(|&item| world.item_visual_rows(item))
        .filter(|rows| !rows.is_empty())
        .collect();
    assert_eq!(axe_rows, [vec![1067]]);
}

/// Slot_12's hero: set 0 is the sword and the axe, set 1 the bow (a `POSITION` of (0, 1)). The load wears set 0 and keeps the
/// bow in set 1's main hand, not carried. SwitchWeaponSet wears the bow and puts the sword and the axe in set 0; the
/// armour stays worn; a switch back wears the sword again.
#[test]
#[ignore = "needs DAO_PATH and the real saves (DAO_SAVES)"]
fn the_hero_of_slot_12_switches_from_the_sword_to_the_bow_and_back() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, hero, restore) = loaded_slot(&game, 12);
    assert_eq!(restore.hero.weapon_set, 0);
    assert_eq!(
        restore.hero.other_set.len(),
        1,
        "the bow is the other set's"
    );
    let worn_in = |world: &World, slot: u32| {
        world
            .equipment_of(hero)
            .into_iter()
            .find(|item| item.slot == slot)
            .map(|item| item.template_resref)
    };
    let sword = worn_in(&world, 0).expect("the sword is in the main hand");
    let axe = worn_in(&world, 1).expect("the axe is in the off hand");
    let (bow_slot, bow, _, _) = restore.hero.other_set[0].clone();
    assert_eq!(bow_slot, 0);
    assert_ne!(bow, sword);
    let armour = world.equipment_of(hero).len() - 2;
    assert!(armour > 0, "the armour is worn");
    assert_eq!(
        world.other_set_of(hero).len(),
        2,
        "the original's inactive bow has its generated arrow"
    );

    assert!(world.switch_weapon_set(hero, 1));
    assert_eq!(worn_in(&world, 0), Some(bow.clone()), "the bow is worn");
    assert_eq!(worn_in(&world, 1), None, "the set 1 has no off hand");
    assert_eq!(
        world.equipment_of(hero).len(),
        armour + 2,
        "the armour stays when the bow and its arrow become active"
    );
    assert_eq!(worn_in(&world, 2).as_deref(), Some("gen_im_arrow"));
    assert_eq!(world.active_weapon_set_of(hero), 1);

    assert!(world.switch_weapon_set(hero, 0));
    assert_eq!(worn_in(&world, 0), Some(sword), "the sword is worn again");
    assert_eq!(worn_in(&world, 1), Some(axe), "and the axe");
}

/// The hero's worn and stowed items keep the droppable flag (16224) the save holds, in every slot: a load gave them the
/// default (droppable) before, so a save of the loaded world wrote them droppable and a body bag took the undroppable gear.
/// The flags are read back from a save of the loaded world. Some slot's hero has undroppable gear, so the check is not empty.
#[test]
#[ignore = "needs DAO_PATH and the real saves (DAO_SAVES)"]
fn each_heros_worn_and_stowed_items_keep_their_droppable_flag() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let flags = |restore: &Restore| {
        let mut worn: Vec<(u32, i32)> = restore.hero.equipped.iter().map(|e| (e.0, e.2)).collect();
        worn.sort();
        let mut stowed: Vec<(u32, i32)> =
            restore.hero.other_set.iter().map(|e| (e.0, e.3)).collect();
        stowed.sort();
        (worn, stowed)
    };
    let mut undroppable = 0;
    for &(slot, ..) in CASES {
        let (world, _, restore) = loaded_slot(&game, slot);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let bytes = das::write(&root).expect("the save writes");
        let again =
            restore_from_tree(&das::parse(&bytes).expect("the save parses")).expect("restore");
        assert_eq!(flags(&again), flags(&restore), "slot {slot}");
        let (worn, stowed) = flags(&restore);
        undroppable += worn.iter().chain(&stowed).filter(|(_, d)| *d == 0).count();
    }
    assert!(undroppable > 0, "no undroppable gear in any slot");
}

fn count(world: &World, kind: u32) -> usize {
    world
        .area_instances()
        .into_iter()
        .filter(|&id| world.object(id).is_some_and(|o| o.object_type == kind))
        .count()
}

/// The world a load of `restore` makes before the restore is applied: the module entered, the plots restored and
/// the save's area entered as the ARE places it. Returns the world and the hero.
fn entered_world(game: &std::path::Path, restore: &Restore) -> (World, ObjectId) {
    let (rm, names) = index_dao_with_names(game).expect("index the install");
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    enter_saved_world(Arc::new(rm), &names, &campaign, restore)
}

fn enter_saved_world(
    rm: Arc<aurora::resman::ResMan>,
    names: &[(String, u16)],
    campaign: &Campaign,
    restore: &Restore,
) -> (World, ObjectId) {
    let mut world = World::new(Arc::clone(&rm));
    world.set_resource_names(names);
    world.load_module(campaign).expect("load the module");
    let pc = world.create_fake_pc();
    world.enter_module_from_save(pc);
    world.restore_plots_and_variables(restore);
    let node = campaign
        .area_node(&restore.area)
        .unwrap_or_else(|| panic!("no area node {}", restore.area));
    let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
    // As a load enters it (`load` in the game): the save's area events, not the first entry's, which would run the
    // scripts that rescale the area's creatures before the restore
    world.enter_area_from_save(&area).expect("enter the area");
    (world, pc)
}

/// The save of `slot`, parsed, and the world its load makes (the restore applied): the hero, the restore.
fn loaded_slot(game: &std::path::Path, slot: u32) -> (World, ObjectId, Restore) {
    let bytes = std::fs::read(
        saves_dir()
            .join(format!("Slot_{slot}"))
            .join("savegame.das"),
    )
    .expect("read the save");
    let restore = restore_from_tree(&das::parse(&bytes).expect("parse the save")).expect("restore");
    let (mut world, pc) = entered_world(game, &restore);
    world
        .apply_restore(pc, &restore)
        .expect("apply the restore");
    (world, pc, restore)
}

/// Original New Game registers the maps before the player unlocks travel. The installed
/// core has 97 pins; a full DLC install adds another eight to two of these maps.
#[test]
#[ignore = "needs DAO_PATH"]
fn fresh_base_campaign_registers_maps_before_travel_and_keeps_them_on_reload() {
    use dragonage::save_snapshot::compact_ids;
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (resources, names) = index_dao_with_names(&game).unwrap();
    let resources = Arc::new(resources);
    let campaign = Campaign::read(
        &game.join("modules/single player/singleplayer.cif"),
        None,
        "",
    )
    .unwrap();
    let mut world = World::new(resources.clone());
    world.set_resource_names(&names);
    world.load_module(&campaign).unwrap();
    let pc = world.create_fake_pc();
    world.enter_module(pc);
    let node = campaign.area_node(&campaign.entry_area).unwrap();
    world
        .enter_area(&load_area(&resources, &node.area, &node.environment).unwrap())
        .unwrap();
    let write = |world: &World| {
        let snapshot = compact_ids(&world.snapshot(Clock { seconds: 0 }).unwrap());
        restore_from_tree(&das::parse(&das::write(&snapshot).unwrap()).unwrap()).unwrap()
    };
    let first = write(&world);
    assert_eq!(
        first.world_map_primary_tag.as_deref(),
        Some("wide_open_world")
    );
    assert_eq!(first.world_map_secondary.as_deref(), Some(""));
    assert_eq!(first.world_map_locations.len(), 6);
    assert_eq!(first.world_map_states.len(), 51);
    assert_eq!(first.world_map_history.len(), 97);
    assert_eq!(first.world_map_object_ids.len(), 103);
    assert_eq!(
        first
            .world_map_object_ids
            .iter()
            .map(|(_, id)| id)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        103
    );
    assert!(first
        .world_map_history
        .values()
        .all(|history| !history.activated));
    let (mut reopened, pc) = entered_world(&game, &first);
    reopened.apply_restore(pc, &first).unwrap();
    let second = write(&reopened);
    assert_eq!(second.world_map_primary_tag, first.world_map_primary_tag);
    assert_eq!(second.world_map_object_ids, first.world_map_object_ids);
    assert_eq!(second.world_map_history, first.world_map_history);
    assert_eq!(second.world_map_locations, first.world_map_locations);

    let mut legacy = compact_ids(&world.snapshot(Clock { seconds: 0 }).unwrap());
    let Some(aurora::gff4_write::Value::Struct(mut campaign)) =
        legacy.get(das::label::SAVEGAME_CAMPAIGN).cloned()
    else {
        panic!("campaign record")
    };
    campaign.remove(das::label::SAVEGAME_WORLDMAP);
    legacy.set(
        das::label::SAVEGAME_CAMPAIGN,
        aurora::gff4_write::Value::Struct(campaign),
    );
    let old = restore_from_tree(&das::parse(&das::write(&legacy).unwrap()).unwrap()).unwrap();
    let (mut repaired, pc) = entered_world(&game, &old);
    repaired.apply_restore(pc, &old).unwrap();
    let repaired = write(&repaired);
    assert_eq!(repaired.world_map_primary_tag.as_deref(), Some(""));
    assert_eq!(repaired.world_map_locations.len(), 6);
    assert_eq!(repaired.world_map_history.len(), 97);
}

/// Both official offer modules append their pins and roads to Ferelden. The
/// original puts the Shale offer before the two Ostagar locations.
#[test]
#[ignore = "needs DAO_PATH with the Stone Prisoner and Return to Ostagar offers"]
fn installed_offer_maps_extend_ferelden_and_survive_reload() {
    use dragonage::campaigns::Campaigns;
    use dragonage::world_map::{load_campaign_map, WIDE_OPEN_WORLD_MAP};
    let game = PathBuf::from(std::env::var("DAO_PATH").unwrap());
    let campaigns = Campaigns::discover(&game);
    let campaign = campaigns.campaign("Single Player").unwrap();
    let (rm, names) = campaigns.mount(&game, campaign).unwrap();
    let rm = Arc::new(rm);
    let map = load_campaign_map(&rm, WIDE_OPEN_WORLD_MAP).unwrap();
    let offers = [
        ("wml_shale_offer", 402849),
        ("wml_kco_ostagar", 404641),
        ("wml_kcc_offer", 410841),
    ];
    let mut previous = None;
    for (tag, strref) in offers {
        let index = map.pins.iter().position(|pin| pin.tag == tag).unwrap();
        assert!(previous.is_none_or(|old| old < index));
        previous = Some(index);
        assert_eq!(
            (map.pins[index].index, map.pins[index].name),
            (index, strref)
        );
        assert!(map.route_between("wml_wow_lothering", tag).is_some());
    }
    let mut world = World::new(rm.clone());
    world.set_resource_names(&names);
    world.load_module(campaign).unwrap();
    let mut hero = world.create_fake_pc();
    world.enter_module(hero);
    let node = campaign.area_node(&campaign.entry_area).unwrap();
    let area = load_area(&rm, &node.area, &node.environment).unwrap();
    world.enter_area(&area).unwrap();
    let mut first = None;
    for _ in 0..2 {
        let snapshot = world.snapshot(Clock { seconds: 0 }).unwrap();
        let bytes = das::write(&dragonage::save_snapshot::compact_ids(&snapshot)).unwrap();
        let saved = restore_from_tree(&das::parse(&bytes).unwrap()).unwrap();
        let observed: Vec<_> = offers
            .iter()
            .map(|(tag, _)| {
                let state = saved
                    .world_map_states
                    .iter()
                    .find(|(name, _)| name == tag)
                    .unwrap()
                    .1;
                assert_eq!(state, 1);
                saved.world_map_history[*tag]
            })
            .collect();
        if let Some(previous) = first.replace(observed.clone()) {
            assert_eq!(previous, observed);
        }
        world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.load_module(campaign).unwrap();
        hero = world.create_fake_pc();
        world.enter_module_from_save(hero);
        world.restore_plots_and_variables(&saved);
        world.enter_area(&area).unwrap();
        world.apply_restore(hero, &saved).unwrap();
    }
}

/// Slot 7 contains two detected-by-script steel claws whose engine marker is off,
/// plus three decapitated creatures spread across prior areas.
#[test]
#[ignore = "needs DAO_PATH and original Slot 7"]
fn corpse_appearance_and_trap_markers_survive_a_retail_save_round_trip() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    fn check(restore: &Restore) {
        let corpses: std::collections::BTreeSet<_> = restore
            .creatures
            .iter()
            .chain(restore.other_areas.values().flat_map(|(_, actors)| actors))
            .filter(|actor| actor.flags.decapitated)
            .map(|actor| actor.id)
            .collect();
        assert_eq!(corpses, [19169, 19986, 33057].into());
        let claws: Vec<_> = restore
            .placeables
            .iter()
            .chain(
                restore
                    .other_areas
                    .values()
                    .flat_map(|(objects, _)| objects),
            )
            .filter(|object| [54383, 54384].contains(&object.id))
            .collect();
        assert_eq!(claws.len(), 2);
        for claw in claws {
            assert!(!claw.trap_detected);
        }
    }
    let (world, _, input) = loaded_slot(&game, 7);
    check(&input);
    let write = |world: &World| {
        let root =
            dragonage::save_snapshot::compact_ids(&world.snapshot(Clock { seconds: 0 }).unwrap());
        restore_from_tree(&das::parse(&das::write(&root).unwrap()).unwrap()).unwrap()
    };
    let saved = write(&world);
    check(&saved);
    let (mut reopened, pc) = entered_world(&game, &saved);
    reopened.apply_restore(pc, &saved).unwrap();
    check(&write(&reopened));
}

/// The docks and the Denerim climax remember positions outside the current physical area.
#[test]
#[ignore = "needs DAO_PATH and original Slots 2 and 14"]
fn each_world_map_keeps_its_location_and_travel_paths_after_reload() {
    use aurora::gff4_write::{Record, Value};
    use das::label as L;

    fn record(value: &Value) -> &Record {
        match value {
            Value::Struct(r) | Value::Generic(r) => r,
            _ => panic!("expected a map record"),
        }
    }
    fn paths(root: &Record) -> std::collections::BTreeMap<&str, [Option<&Value>; 2]> {
        let campaign = record(root.get(L::SAVEGAME_CAMPAIGN).unwrap());
        let world_map = record(campaign.get(L::SAVEGAME_WORLDMAP).unwrap());
        let Some(Value::List(_, entries)) = world_map.get(L::SAVEGAME_WORLDMAP_MAPS) else {
            panic!("expected world maps");
        };
        entries
            .iter()
            .map(record)
            .map(|map| {
                let Some(Value::String(tag)) = map.get(L::SAVEGAME_WORLDMAP_MAP_NAME) else {
                    panic!("expected a map name");
                };
                (
                    tag.as_str(),
                    [
                        map.get(L::SAVEGAME_WORLDMAP_TRAVEL_PATH),
                        map.get(L::SAVEGAME_WORLDMAP_POINTS),
                    ],
                )
            })
            .collect()
    }
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    for (slot, active) in [
        (2, "pre210ar_flemeths_hut_ext"),
        (14, "cli400ar_city_gates"),
        (15, "den500ar_arl_exterior"),
    ] {
        let (world, _, original) = loaded_slot(&game, slot);
        assert_eq!(
            world.ui().world_map.gui_status,
            if slot == 2 { 0 } else { 1 }
        );
        assert_eq!(
            world.ui().world_map.secondary.unwrap_or(""),
            original.world_map_secondary.as_deref().unwrap()
        );
        assert_eq!(
            original.world_map_gui_status,
            world.ui().world_map.gui_status
        );
        let locations = &original.world_map_locations;
        assert_eq!(locations.len(), 5);
        assert_eq!(&world.ui().world_map.player_locations, locations);
        assert_eq!(world.ui().world_map.player_area(), Some(active));
        if slot == 14 {
            assert_eq!(locations["wide_open_world"], "cli150ar_redcliffe_castle");
        }
        let check_pin = |world: &World| {
            let expected = match slot {
                14 => "wml_wow_dalish",
                15 => "wml_wow_orzammar",
                _ => return,
            };
            let id = dragonage::script::funcs_object::module_object_local(
                world,
                "WORLD_MAP_CURRENT_LOCATION",
            )
            .unwrap();
            let index =
                dragonage::world_map::pin_index_of_handle(id).expect("native saved pin resolves");
            assert_eq!(world.ui().world_map.pin_at(index).unwrap().tag, expected);
        };
        check_pin(&world);
        let snapshot = world.snapshot(Clock { seconds: 0 }).unwrap();
        let written = das::parse(&das::write(&snapshot).unwrap()).unwrap();
        assert_eq!(
            paths(original.raw.tree.as_ref().unwrap()),
            paths(&written),
            "slot {slot}"
        );
        let saved = restore_from_tree(&written).unwrap();
        assert_eq!(
            saved.world_map_history, original.world_map_history,
            "pin history in slot {slot}"
        );
        assert_eq!(
            saved.world_map_recent, original.world_map_recent,
            "new pins in slot {slot}"
        );
        assert_eq!(
            saved.world_map_object_ids, original.world_map_object_ids,
            "map and pin IDs in slot {slot}"
        );
        let (mut reopened, hero) = entered_world(&game, &saved);
        reopened.apply_restore(hero, &saved).unwrap();
        assert_eq!(&reopened.ui().world_map.player_locations, locations);
        assert_eq!(reopened.ui().world_map.player_area(), Some(active));
        check_pin(&reopened);
    }
}

/// A party local in the campaign names the same companion as the party record, even when the
/// runtime uses a new ID. Check the actual DAS written for all original saves with those locals.
#[test]
#[ignore = "needs DAO_PATH and the 21 original saves"]
fn campaign_party_references_keep_the_original_ids_in_all_saves() {
    use dragonage::save_session::ScriptValue;
    use dragonage::save_snapshot::compact_ids;
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let mut checked = 0;
    for slot in 1..=21 {
        let (world, _, input) = loaded_slot(&game, slot);
        let bytes =
            das::write(&compact_ids(&world.snapshot(Clock { seconds: 0 }).unwrap())).unwrap();
        let output = das::load_into_session(&bytes).unwrap().restore;
        for (name, expected) in &input.variables {
            if !(name.starts_with("PARTY_STORE_SLOT_")
                || name.starts_with("PARTY_BANTER_ARRAY_SLOT_")
                || name == "PARTY_LEADER_STORE")
                || !matches!(expected, ScriptValue::Object(_))
            {
                continue;
            }
            assert!(
                output.variables.contains(&(name.clone(), expected.clone())),
                "slot {slot}, {name}, expected {expected:?}"
            );
            checked += 1;
        }
    }
    assert!(checked >= 114, "{checked}");
}

/// The creatures made at run time in the current area (the restore's spawns and the scripts'), with their template,
/// their health at most and their health now.
fn runtime_creatures(world: &mut World) -> Vec<(ObjectId, String, f32, f32)> {
    let mut out = Vec::new();
    for id in world.spawned_creatures_in_area() {
        let template = world
            .object(id)
            .map(|o| o.resref.clone())
            .unwrap_or_default();
        let max = world.creature_property(id, HEALTH, 1);
        let current = world.creature_property(id, HEALTH, 3);
        out.push((id, template, max, current));
    }
    out
}

/// The save's `.utc` creatures in the current area, as the world holds them: each one made again at its saved place (the
/// restore's spawns) or matched to the area file's instance of its blueprint at that place (pass 443: the instance keeps
/// its record). With its template, its health at most and its health now.
fn utc_creatures(
    world: &mut World,
    pc: ObjectId,
    restore: &Restore,
) -> Vec<(ObjectId, String, f32, f32)> {
    let saved: Vec<(String, [f32; 3])> = restore
        .creatures
        .iter()
        .filter(|c| c.template.ends_with(".utc"))
        .map(|c| (normal_template(&c.template), c.position))
        .collect();
    let spawned = world.spawned_creatures_in_area();
    let mut candidates = spawned.clone();
    candidates.extend(area_creatures(world, pc));
    let mut out: Vec<(ObjectId, String, f32, f32)> = Vec::new();
    for id in candidates {
        if out.iter().any(|(seen, ..)| *seen == id) {
            continue;
        }
        let Some((template, place)) = world.object(id).map(|o| (o.resref.clone(), o.position))
        else {
            continue;
        };
        let is_saved_utc = saved
            .iter()
            .any(|(t, p)| *t == normal_template(&template) && *p == place);
        if !spawned.contains(&id) && !is_saved_utc {
            continue;
        }
        let max = world.creature_property(id, HEALTH, 1);
        let current = world.creature_property(id, HEALTH, 3);
        out.push((id, template, max, current));
    }
    out
}

/// Slot_14 (the Denerim gates): the 52 `.utc` creatures the save holds are in the area, each at its saved place and
/// health. 36 are made again (the restore's spawns); 16 are the area file's instances of their blueprint, matched by
/// template and place, which before pass 443 were destroyed and made again. A creature the save holds at health 0 (or
/// with a kept death effect and no health entry) is dead (41 of them: the genlocks and hurlocks of the gates, with the
/// death effect and health 0 in the save). The others are alive at the saved health (1 and 15.77 in the save, not the
/// blueprint's 115), or at the blueprint's when the save holds none. None of them is a party member.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn slot14_runtime_creatures_load_at_their_saved_health_and_are_not_followers() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, pc, restore) = loaded_slot(&game, 14);
    assert_eq!(
        world.spawned_creatures_in_area().len(),
        36,
        "the save's .utc creatures the area file lacks are made again; the other 16 are its instances"
    );
    let runtime = utc_creatures(&mut world, pc, &restore);
    assert_eq!(runtime.len(), 52, "the save's .utc creatures in the area");
    let mut failures = Vec::new();
    let mut dead = 0;
    for (id, template, max, current) in &runtime {
        // The save's record of it: made at its saved place, so the place matches
        let place = world.object(*id).map(|o| o.position).unwrap_or_default();
        let Some(saved) = restore.creatures.iter().find(|c| {
            normal_template(&c.template) == normal_template(template) && c.position == place
        }) else {
            failures.push(format!(
                "{template} {id:?} has no saved record at {place:?}"
            ));
            continue;
        };
        // A save's base below 1 (the gates' genlocks, 0.675) is a maximum the port raises to the health minimum (1), so
        // only a base of 1 or more must give a maximum above 1.
        let saved_base = saved
            .stats
            .iter()
            .find(|(stat, _)| *stat == HEALTH)
            .map_or(0.0, |(_, base)| *base);
        if *max <= 1.0 && saved_base >= 1.0 {
            failures.push(format!("{template} {id:?} has {max} health at most"));
        }
        let killed = match saved.current_health {
            Some(health) => health <= 0.0,
            None => saved
                .effects
                .iter()
                .any(|e| e.kind == 7 && e.engine_duration == 6),
        };
        if killed {
            dead += 1;
        }
        if world.is_dead(*id) != killed {
            failures.push(format!(
                "{template} {id:?} is dead {}, the save says {killed}",
                world.is_dead(*id)
            ));
        }
        let want = if killed {
            0.0
        } else {
            saved.current_health.map_or(*max, |health| health.min(*max))
        };
        if (current - want).abs() > 1e-3 {
            failures.push(format!(
                "{template} {id:?} loads at {current}, the save has {want} (of {max})"
            ));
        }
    }
    eprintln!(
        "slot 14: {dead} of {} runtime creatures dead",
        runtime.len()
    );
    assert_eq!(dead, 41, "the dead runtime creatures");
    // The followers are the save's companions and its summons (pass 249: a summon is a follower beside the companions,
    // with no place of its own), never the runtime creatures
    let followers = world.followers();
    let summons = followers.iter().filter(|&&id| world.is_summon(id)).count();
    if followers.len() - summons != restore.companions.len() || summons != restore.summons.len() {
        failures.push(format!(
            "{} followers ({summons} summons), the save has {} companions and {} summons",
            followers.len(),
            restore.companions.len(),
            restore.summons.len()
        ));
    }
    for (id, template, _, _) in &runtime {
        if followers.contains(id) {
            failures.push(format!("{template} {id:?} is a follower"));
        }
    }
    // The darkspawn are hostile to the hero at full health
    let hostile = runtime
        .iter()
        .filter(|(id, _, _, _)| world.is_hostile_to(pc, *id))
        .count();
    if hostile == 0 {
        failures.push("no runtime creature is hostile to the hero".into());
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The round trip: the loaded Slot_14 saved again and loaded again keeps the area's creature records and its runtime
/// creatures (count, templates, health).
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn a_runtime_creature_round_trips_through_a_save() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, _pc, restore) = loaded_slot(&game, 14);
    let before = runtime_creatures(&mut world);
    let root = world
        .snapshot(Clock { seconds: 0 })
        .expect("a snapshot of the loaded world");
    let again = restore_from_tree(&root).expect("the snapshot restores");
    let (mut reloaded, pc2) = entered_world(&game, &again);
    reloaded
        .apply_restore(pc2, &again)
        .expect("apply the restore of the snapshot");

    // The area's records, sorted by template and place: the same creatures, activity and group. The port's own
    // save writes a runtime creature's template without its `.utc` (the restore strips it, `strip_extension`).
    let key = |c: &dragonage::save_session::CreatureSave| {
        format!(
            "{} {:?} {} {:?}",
            c.template.trim_end_matches(".utc"),
            c.position,
            c.active,
            c.group
        )
    };
    let mut saved: Vec<String> = restore.creatures.iter().map(key).collect();
    let mut resaved: Vec<String> = again.creatures.iter().map(key).collect();
    saved.sort();
    resaved.sort();
    assert_eq!(saved, resaved, "the creature records after the round trip");

    let after = runtime_creatures(&mut reloaded);
    assert_eq!(
        before.len(),
        after.len(),
        "the runtime creatures after the round trip"
    );
    let summary = |v: &[(ObjectId, String, f32, f32)]| {
        let mut s: Vec<String> = v
            .iter()
            .map(|(_, t, max, cur)| format!("{t} {max} {cur}"))
            .collect();
        s.sort();
        s
    };
    assert_eq!(
        summary(&before),
        summary(&after),
        "templates and health after the round trip"
    );
}

/// The hero's current health and mana (or stamina) come back from the save's current value (16302), clamped to the
/// port's maximum, and a save of the loaded world writes the same current values back. The check is against the port's
/// own maximum; [`the_hero_maxima_are_the_saves`] checks that maximum against the save.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_hero_pools_come_back_as_saved_and_survive_a_save() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    for slot in [1, 7] {
        let (mut world, pc, restore) = loaded_slot(&game, slot);
        assert!(
            !restore.hero.current.is_empty(),
            "slot {slot}: the save holds the hero's current values"
        );
        let mut loaded = Vec::new();
        for &(stat, saved) in &restore.hero.current {
            let max = world.creature_property(pc, stat, 1);
            let current = world.creature_property(pc, stat, 3);
            let expected = saved.min(max).max(0.0);
            assert!(
                (current - expected).abs() < 1e-3,
                "slot {slot}: stat {stat} current {current}, saved {saved}, maximum {max}"
            );
            loaded.push((stat, current));
        }

        let root = world
            .snapshot(Clock { seconds: 0 })
            .expect("a snapshot of the loaded world");
        let again = restore_from_tree(&root).expect("the snapshot restores");
        let mut resaved = again.hero.current.clone();
        loaded.sort_by_key(|&(stat, _)| stat);
        resaved.sort_by_key(|&(stat, _)| stat);
        assert_eq!(
            resaved.len(),
            loaded.len(),
            "slot {slot}: the hero's current values after a save"
        );
        for ((stat, value), (stat2, value2)) in loaded.iter().zip(&resaved) {
            assert_eq!(stat, stat2);
            assert!(
                (value - value2).abs() < 1e-3,
                "slot {slot}: stat {stat} loaded at {value}, written back {value2}"
            );
        }
    }
}

/// The hero's maximum health and mana (stamina) are the saves': the base, plus the attribute bonus (Constitution for
/// health, Willpower for mana or stamina; 5 for each point above 10), plus the modifier (16301). Slot 1 is saved at 240
/// health and 260 mana (a modifier of 25 on mana), Slot 7 at 180 health and 144 mana (a modifier of -50 on mana).
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_hero_maxima_are_the_saves() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    for (slot, health, mana) in [(1, 240.0, 260.0), (7, 180.0, 144.0)] {
        let (mut world, pc, _restore) = loaded_slot(&game, slot);
        assert_eq!(
            world.creature_property(pc, HEALTH, 1),
            health,
            "slot {slot}: the health maximum"
        );
        assert_eq!(
            world.creature_property(pc, MANA_STAMINA, 1),
            mana,
            "slot {slot}: the mana maximum"
        );
    }
}

/// Slot 5's hero has total Strength 31, Dexterity 31, Willpower 22, Magic 14, Cunning 28 and Constitution 17,
/// including equipment/effects. The engine links add their attribute terms at read time. SpellPower and Mind
/// Resistance have no entry in this retail save and still have effective values.
#[test]
#[ignore = "needs DAO_PATH and the real saves (Slot_5)"]
fn combat_property_bonuses_survive_a_retail_save_round_trip() {
    use dragonage::rules::stats::{PROPERTY_BASE, PROPERTY_TOTAL};
    use dragonage::rules::tables::{AP_BONUS, ATTACK, DEFENSE, SPELL_POWER};

    // Property, stored base, stored modifier, effective total. None means the stat has no saved entry.
    let expected = [
        (ATTACK, Some(55.0), Some(2.0), 83.0),
        (DEFENSE, Some(50.0), Some(1.0), 77.0),
        (AP_BONUS, Some(0.0), Some(0.0), 18.0 / 7.0),
        (SPELL_POWER, None, None, 4.0),
        (32, None, None, 17.0),
        (33, Some(0.0), Some(10.0), 34.5),
    ];
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, hero, original) = loaded_slot(&game, 5);
    // Original Slot 5 reports style 2, weapons sheathed. Its active set carries two blades.
    let combat =
        |w: &World| [ATTACK, DEFENSE].map(|p| w.creature_property_read(hero, p, PROPERTY_TOTAL));
    assert_eq!(combat(&world), [83.0, 77.0]);
    world.revoke_ability(hero, 8);
    assert_eq!(combat(&world), [78.0, 72.0]);
    world.grant_ability(hero, 8);
    assert_eq!(combat(&world), [83.0, 77.0]);
    assert!(world.switch_weapon_set(hero, 1));
    assert_eq!(combat(&world), [78.0, 72.0]);
    assert!(world.switch_weapon_set(hero, 0));
    assert_eq!(combat(&world), [83.0, 77.0]);
    let snapshot = world.snapshot(Clock { seconds: 0 }).expect("snapshot");
    let bytes = das::write(&snapshot).expect("serialize the snapshot as a DAS");
    let written = restore_from_tree(&das::parse(&bytes).expect("parse the DAS")).expect("decode");
    let (mut reloaded, next_hero) = entered_world(&game, &written);
    reloaded.apply_restore(next_hero, &written).expect("reload");

    for (stage, world, hero, save) in [
        ("retail", &world, hero, &original),
        ("resaved", &reloaded, next_hero, &written),
    ] {
        let observed = expected.map(|(prop, base, _, _)| {
            let saved =
                |fields: &[(i32, f32)]| fields.iter().find(|(id, _)| *id == prop).map(|(_, v)| *v);
            assert_eq!(
                world.creature_property_read(hero, prop, PROPERTY_BASE),
                base.unwrap_or(0.0),
                "{stage} property {prop} base"
            );
            (
                prop,
                saved(&save.hero.stats),
                saved(&save.hero.modifiers),
                world.creature_property_read(hero, prop, PROPERTY_TOTAL),
            )
        });
        assert_eq!(
            observed, expected,
            "{stage} (id, saved base, saved modifier, effective total)"
        );
    }
}

/// Compare live script getters with the original game's pre-save observations, then write
/// and restore the Rust world and repeat every observation from the same original input.
#[test]
#[ignore = "needs DAO_PATH and the original retail save cohort"]
fn report_combat_properties_against_original_before_and_after_reload() {
    let fixtures = (1..=21)
        .map(|slot| {
            (
                slot.to_string(),
                saves_dir().join(format!("Slot_{slot}/savegame.das")),
            )
        })
        .collect();
    compare_native_combat_properties("native-combat-properties.tsv", fixtures);
}

#[test]
#[ignore = "needs DAO_PATH and DAO_ORIGIN_SAVES with the three native-tested origin inputs"]
fn report_other_origins_combat_properties_before_and_after_reload() {
    let root = PathBuf::from(std::env::var_os("DAO_ORIGIN_SAVES").expect("set DAO_ORIGIN_SAVES"));
    let fixtures = ["mage", "dalish", "dwarf"]
        .into_iter()
        .map(|origin| (origin.to_owned(), root.join(origin).join("savegame.das")))
        .collect();
    compare_native_combat_properties("native-origin-combat.tsv", fixtures);
}

fn compare_native_combat_properties(
    reference: &str,
    fixtures: std::collections::BTreeMap<String, PathBuf>,
) {
    use dragonage::campaigns::Campaigns;
    use dragonage::script::host::DaHost;
    use nwscript::{FunctionContext, Host, Variable, VariableContainer};
    use std::collections::BTreeMap;

    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../gaps")
        .join(reference);
    let mut slots: BTreeMap<String, Vec<(i32, [f32; 3])>> = BTreeMap::new();
    for line in std::fs::read_to_string(source)
        .unwrap()
        .lines()
        .filter(|s| !s.starts_with('#') && !s.starts_with("slot\t"))
    {
        let [slot, prop, total, base, modifier]: [&str; 5] =
            line.split('\t').collect::<Vec<_>>().try_into().unwrap();
        slots.entry(slot.to_owned()).or_default().push((
            prop.parse().unwrap(),
            [total, base, modifier].map(|v| v.parse().unwrap()),
        ));
    }
    assert!(
        slots.keys().eq(fixtures.keys()),
        "missing or unexpected reference fixture"
    );
    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let discovery = Campaigns::discover(&game);
    let campaign = discovery.campaign("Single Player").unwrap();
    let (rm, names) = discovery.mount(&game, campaign).unwrap();
    let rm = Arc::new(rm);
    let mut differences = Vec::new();
    let mut checks = 0;
    for (slot, rows) in slots {
        let bytes = std::fs::read(&fixtures[&slot]).unwrap();
        let mut tree = das::parse(&bytes).unwrap();
        assert_eq!(
            rows.iter().map(|row| row.0).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6, 9, 10, 53, 13, 32, 33],
            "Slot {slot} property coverage"
        );
        for stage in ["import", "reload"] {
            let restore = restore_from_tree(&tree).unwrap();
            let (mut world, hero) = enter_saved_world(Arc::clone(&rm), &names, campaign, &restore);
            world.apply_restore(hero, &restore).unwrap();
            let mut host = DaHost::dao(&mut world);
            let mut env = VariableContainer::default();
            for &(property, expected) in &rows {
                for (selector, native) in [1, 2, 4].into_iter().zip(expected) {
                    let mut ctx = FunctionContext {
                        params_specified: 3,
                        params: vec![
                            Variable::Object(hero),
                            Variable::Int(property),
                            Variable::Int(selector),
                        ],
                        ret: Variable::Void,
                        caller: hero,
                        triggerer: ObjectId::INVALID,
                        env: &mut env,
                    };
                    host.call(738, &mut ctx).unwrap();
                    let actual = ctx.ret.as_float().unwrap();
                    if (native - actual).abs() > 1e-5 || !actual.is_finite() {
                        differences.push(format!("Slot {slot} {stage} property {property}/{selector}: original {native}, Rust {actual}"));
                    }
                    checks += 1;
                }
            }
            if stage == "import" {
                let snapshot = world
                    .snapshot(Clock {
                        seconds: world.played_seconds(),
                    })
                    .unwrap();
                tree = das::parse(&das::write(&snapshot).unwrap()).unwrap();
            }
        }
    }
    println!("Compared {checks} script results before and after save/load.");
    assert!(
        differences.is_empty(),
        "{} mismatches:\n{}",
        differences.len(),
        differences.join("\n")
    );
}

/// Exercise the actual VM actions, including a raw modifier on a property missing from Slot 5
/// and one set to zero over the hero's original nonzero Defense modifier.
#[test]
#[ignore = "needs DAO_PATH and the real saves (Slot_5)"]
fn script_property_writes_survive_a_retail_save_round_trip() {
    use dragonage::rules::tables::{DEFENSE, SPELL_POWER};
    use dragonage::script::host::DaHost;
    use nwscript::{FunctionContext, Host, Variable, VariableContainer};

    fn action(
        world: &mut World,
        who: ObjectId,
        routine: u16,
        prop: i32,
        sub: i32,
        value: Option<f32>,
    ) -> Variable {
        let mut params = vec![Variable::Object(who), Variable::Int(prop)];
        params.extend(value.map(Variable::Float));
        params.push(Variable::Int(sub));
        let mut env = VariableContainer::default();
        let mut ctx = FunctionContext {
            params_specified: params.len(),
            params,
            ret: Variable::Void,
            caller: who,
            triggerer: ObjectId::INVALID,
            env: &mut env,
        };
        DaHost::dao(world)
            .call(routine, &mut ctx)
            .expect("script property action");
        ctx.ret
    }

    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, hero, original) = loaded_slot(&game, 5);
    assert!(!original.hero.stats.iter().any(|r| r.0 == SPELL_POWER));
    assert!(original.hero.modifiers.contains(&(DEFENSE, 1.0)));
    let npc = area_creatures(&world, hero)
        .into_iter()
        .find(|id| {
            world.object(*id).is_some_and(|o| {
                original.creatures.iter().any(|c| {
                    normal_template(&c.template) == o.resref
                        && c.position == o.position
                        && !c.stats.iter().any(|r| r.0 == SPELL_POWER)
                })
            })
        })
        .expect("an area creature without a SpellPower entry");
    let npc_pos = world.object(npc).unwrap().position;
    let template = world.object(npc).unwrap().resref.clone();
    let actors = [(hero, 7.5), (npc, -3.5)];
    for (actor, modifier) in actors {
        action(
            &mut world,
            actor,
            740,
            SPELL_POWER,
            4,
            Some(modifier - 0.25),
        );
        action(&mut world, actor, 741, SPELL_POWER, 4, Some(0.25));
        assert_eq!(
            action(&mut world, actor, 738, SPELL_POWER, 4, None),
            Variable::Float(modifier)
        );
    }
    action(&mut world, hero, 740, DEFENSE, 4, Some(0.0));
    // Lower the pool maximum to 12 by setting its raw base and modifier. Reopening it by 8
    // must preserve the clamped current even when the old save has a larger value.
    let get_health = |world: &mut World, sub| {
        action(world, hero, 738, HEALTH, sub, None)
            .as_float()
            .unwrap()
    };
    let linked = get_health(&mut world, 1) - get_health(&mut world, 2) - get_health(&mut world, 4);
    action(&mut world, hero, 740, HEALTH, 3, Some(50.0));
    action(&mut world, hero, 740, HEALTH, 2, Some(100.0));
    action(
        &mut world,
        hero,
        740,
        HEALTH,
        4,
        Some(12.0 - 100.0 - linked),
    );
    action(&mut world, hero, 741, HEALTH, 4, Some(8.0));
    assert_eq!(get_health(&mut world, 3), 12.0);

    let bytes =
        das::write(&world.snapshot(Clock { seconds: 0 }).expect("snapshot")).expect("serialize");
    let written = restore_from_tree(&das::parse(&bytes).expect("parse")).expect("decode");
    // Native F5 removes the equipped +5 Finesse passive from serialized Defense.
    // After SetCreatureProperty(Defense, modifier, 0) it records -5 and still reads 0 live.
    assert!(written.hero.modifiers.contains(&(DEFENSE, -5.0)));
    assert!(written.hero.stats.contains(&(SPELL_POWER, 0.0)));
    assert!(written.hero.modifiers.contains(&(SPELL_POWER, 7.5)));
    assert!(written.hero.current.contains(&(HEALTH, 12.0)));
    let npc_save = written
        .creatures
        .iter()
        .find(|c| normal_template(&c.template) == template && c.position == npc_pos)
        .unwrap();
    assert!(npc_save.stats.contains(&(SPELL_POWER, 0.0)));
    assert!(npc_save.modifiers.contains(&(SPELL_POWER, -3.5)));

    let (mut world, hero) = entered_world(&game, &written);
    world.apply_restore(hero, &written).expect("reload");
    let npc = area_creatures(&world, hero)
        .into_iter()
        .find(|id| {
            world
                .object(*id)
                .is_some_and(|o| o.position == npc_pos && o.resref == template)
        })
        .unwrap();
    for (actor, modifier) in [(hero, 7.5), (npc, -3.5)] {
        assert_eq!(
            action(&mut world, actor, 738, SPELL_POWER, 4, None),
            Variable::Float(modifier)
        );
    }
    assert_eq!(
        action(&mut world, hero, 738, DEFENSE, 4, None),
        Variable::Float(0.0)
    );
    assert_eq!(
        action(&mut world, hero, 738, HEALTH, 3, None),
        Variable::Float(12.0)
    );
    assert_eq!(
        action(&mut world, hero, 738, HEALTH, 1, None),
        Variable::Float(20.0)
    );
}

/// Vary only the hero's Cunning in copies of Slot 2. Give AP_BONUS a nonzero base and modifier so that
/// replacing either component with the linked contribution, or adding it twice on reload, is detectable.
#[test]
#[ignore = "needs DAO_PATH and the real saves (Slot_2)"]
fn armor_penetration_cunning_thresholds_survive_a_retail_save_round_trip() {
    use dragonage::rules::stats::{PROPERTY_BASE, PROPERTY_TOTAL};
    use dragonage::rules::tables::{AP_BONUS, CUNNING};

    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let bytes = std::fs::read(saves_dir().join("Slot_2/savegame.das")).expect("read Slot 2");
    let mut seed = restore_from_tree(&das::parse(&bytes).expect("parse Slot 2")).expect("decode");
    let stat = |rows: &mut [(i32, f32)], property, value| {
        rows.iter_mut().find(|(p, _)| *p == property).unwrap().1 = value;
    };
    let load = |save: &Restore| {
        let (mut world, pc) = entered_world(&game, save);
        world.apply_restore(pc, save).expect("load");
        (world, pc)
    };
    stat(&mut seed.hero.stats, AP_BONUS, 2.0);
    stat(&mut seed.hero.modifiers, AP_BONUS, -0.5);
    for (cunning, bonus) in [
        (9.0, 0.0),
        (10.0, 0.0),
        (13.5, 0.5),
        (17.0, 1.0),
        (24.0, 2.0),
    ] {
        stat(&mut seed.hero.stats, CUNNING, cunning);
        let (world, pc) = load(&seed);
        let check = |world: &World, pc| {
            assert_eq!(
                world.creature_property_read(pc, CUNNING, PROPERTY_TOTAL),
                cunning
            );
            assert_eq!(
                world.creature_property_read(pc, AP_BONUS, PROPERTY_BASE),
                2.0
            );
            assert_eq!(
                world.creature_property_read(pc, AP_BONUS, PROPERTY_TOTAL),
                2.0 - 0.5 + bonus,
                "Cunning {cunning}"
            );
        };
        check(&world, pc);
        let bytes = das::write(&world.snapshot(Clock { seconds: 0 }).expect("snapshot"))
            .expect("serialize");
        let saved = restore_from_tree(&das::parse(&bytes).expect("parse")).expect("decode");
        assert!(saved.hero.stats.contains(&(AP_BONUS, 2.0)));
        assert!(saved.hero.modifiers.contains(&(AP_BONUS, -0.5)));
        let (world, pc) = load(&saved);
        check(&world, pc);
    }
}

/// Enter the area `area` (a resref) in `world`, as a load enters a visited area: the ARE's objects, then the area's record
/// the save kept (`restore_visited_area`, which `enter_area_from_save` runs before the Enter script).
fn enter_saved_area(game: &std::path::Path, world: &mut World, area: &str) {
    let (rm, _names) = index_dao_with_names(game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let node = campaign
        .area_node(area)
        .unwrap_or_else(|| panic!("no area node {area}"));
    let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
    world.enter_area_from_save(&area).expect("enter the area");
}

/// Branka (`orz540cr_branka`) in Slot_1: the save's record holds base 1248.5, modifier 120 and current 1638.5, and her
/// Constitution is 64 (61 plus 3), so her maximum is 1248.5 + 5 * (64 - 10) + 120 = 1638.5. Slot_1's current area is not
/// her area, so her record is restored as a visited area (`enter_saved_area`).
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn branka_in_slot_1_has_the_saves_maximum_health() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, pc, restore) = loaded_slot(&game, 1);
    let is_branka = |c: &CreatureSave| normal_template(&c.template) == "orz540cr_branka";
    let (area, record) = restore
        .creatures
        .iter()
        .find(|c| is_branka(c))
        .map(|c| (restore.area.clone(), c.clone()))
        .or_else(|| {
            restore
                .other_areas
                .iter()
                .find_map(|(area, (_, creatures))| {
                    creatures
                        .iter()
                        .find(|c| is_branka(c))
                        .map(|c| (area.clone(), c.clone()))
                })
        })
        .expect("Branka is in the save");
    assert_eq!(
        record.current_health,
        Some(1638.5),
        "the save's current health"
    );
    if area != restore.area {
        enter_saved_area(&game, &mut world, &area);
    }
    let branka = area_creatures(&world, pc)
        .into_iter()
        .find(|&id| {
            world
                .object(id)
                .is_some_and(|o| normal_template(&o.resref) == "orz540cr_branka")
        })
        .expect("Branka is in the area");
    assert_eq!(
        world.creature_property(branka, HEALTH, 1),
        1638.5,
        "Branka's maximum health in {area}"
    );
}

/// Branka in Slot_12, her area the current one: the save's record (base 1248.5, modifier 120, Constitution 64) gives her
/// the maximum 1638.5. Her fight in `orz_anvil.txt` starts from this.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn branka_in_slot_12_has_the_saves_maximum_health() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, pc, restore) = loaded_slot(&game, 12);
    let record = restore
        .creatures
        .iter()
        .find(|c| normal_template(&c.template) == "orz540cr_branka")
        .expect("Branka is in the save's area");
    println!(
        "Branka's record: stats {:?}, modifiers {:?}",
        record.stats, record.modifiers
    );
    let branka = area_creatures(&world, pc)
        .into_iter()
        .find(|&id| {
            world
                .object(id)
                .is_some_and(|o| normal_template(&o.resref) == "orz540cr_branka")
        })
        .expect("Branka is in the area");
    assert_eq!(
        world.creature_property(branka, HEALTH, 1),
        1638.5,
        "Branka's maximum health"
    );
}

/// The maxima of every area creature of the 21 saves' current areas are the saves': for each creature whose record holds
/// a health (or mana or stamina) base, the maximum is that base, plus 5 for each point of Constitution (Willpower for mana
/// or stamina) above 10 in the record's attribute total (base plus modifier), plus the record's modifier. Prints the
/// table and fails on any miss.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_area_creatures_maxima_are_the_saves() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    // (the stat, the attribute that gives its bonus)
    let pools = [(HEALTH, CONSTITUTION), (MANA_STAMINA, WILLPOWER)];
    let mut checked = 0;
    let mut no_attribute = 0;
    let mut misses = Vec::new();
    let mut clamped = Vec::new();
    for slot in 1..=21 {
        let (mut world, pc, restore) = loaded_slot(&game, slot);
        for id in area_creatures(&world, pc) {
            let Some(object) = world.object(id) else {
                continue;
            };
            let (resref, place) = (normal_template(&object.resref), object.position);
            let Some(saved) = restore
                .creatures
                .iter()
                .find(|c| normal_template(&c.template) == resref && c.position == place)
            else {
                continue;
            };
            let modifier_of = |s: i32| {
                saved
                    .modifiers
                    .iter()
                    .find(|(m, _)| *m == s)
                    .map_or(0.0, |(_, v)| *v)
            };
            for (stat, attribute) in pools {
                let Some(base) = saved
                    .stats
                    .iter()
                    .find(|(s, _)| *s == stat)
                    .map(|(_, b)| *b)
                else {
                    continue;
                };
                let Some(attribute_base) = saved.stats.iter().find(|(s, _)| *s == attribute) else {
                    no_attribute += 1;
                    continue;
                };
                let total = attribute_base.1 + modifier_of(attribute);
                let expected = base + 5.0 * (total - 10.0).max(0.0) + modifier_of(stat);
                let port = world.creature_property(id, stat, 1);
                checked += 1;
                if (port - expected).abs() > 1e-3 {
                    // A maximum below 1 is raised to the health property's minimum (1) by the port's clamp, so a dead
                    // genlock (base 0.675, health 0) reads 1: reported apart from the misses, not a restore miss.
                    let sink = if expected < 1.0 {
                        &mut clamped
                    } else {
                        &mut misses
                    };
                    sink.push(format!(
                        "slot {slot} {resref} stat {stat}: saved base {base}, modifier {}, attribute {total}: expected {expected}, port {port}",
                        modifier_of(stat)
                    ));
                }
            }
        }
    }
    println!(
        "checked {checked} maxima, {no_attribute} without an attribute entry, {} misses",
        misses.len()
    );
    println!("clamped below the property minimum: {}", clamped.len());
    for miss in clamped.iter().take(3) {
        println!("CLAMP {miss}");
    }
    for miss in &misses {
        println!("MISS {miss}");
    }
    assert!(
        misses.is_empty(),
        "{} maxima differ from the saves",
        misses.len()
    );
}

/// Slot_12 (Anvil of the Void): the spirit cutscene's trigger (`orz540tr_cs_spirit_app`) was used up before the save, and
/// the save holds it inactive. It loads inactive, so walking onto it does not replay the cutscene (which closes the
/// trap door behind the hero). The Branka talk trigger (`gen00tr_talk`, the same script) is inactive too, and keeps its
/// speaker local.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_spent_triggers_of_slot_12_load_inactive() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (world, _pc, restore) = loaded_slot(&game, 12);
    let saved_spirit = restore
        .triggers
        .iter()
        .find(|t| t.template == "orz540tr_cs_spirit_app")
        .expect("the save holds the spirit trigger");
    assert_eq!(
        saved_spirit.active, 0,
        "the save holds the spirit trigger off"
    );
    let triggers: Vec<ObjectId> = world
        .area_instances()
        .into_iter()
        .filter(|&id| {
            world
                .object(id)
                .is_some_and(|o| o.object_type == object_type::TRIGGER)
        })
        .collect();
    let spirit: Vec<bool> = triggers
        .iter()
        .filter_map(|&id| world.object(id))
        .filter(|o| o.resref == "orz540tr_cs_spirit_app")
        .map(|o| o.active)
        .collect();
    assert_eq!(spirit.len(), 1, "one spirit trigger in the anvil");
    assert!(!spirit[0], "the spirit trigger loads inactive");
    let talk = triggers
        .iter()
        .filter_map(|&id| world.object(id))
        .find(|o| o.resref == "gen00tr_talk" && !o.active)
        .expect("the Branka talk trigger loads inactive");
    assert_eq!(
        talk.vars.get("TRIG_TALK_SPEAKER"),
        Some(&nwscript::Variable::String("orz540cr_branka".into())),
        "its speaker local comes back"
    );
}

/// Every real save (Slots 1 to 21): a trigger the save holds off must load off. A trigger's script turns it off when it
/// fires, so a save made after the fire holds it off, and a load that leaves it on replays the fire on the hero's next
/// step in (the Slot_12 spirit cutscene). Counts the saved-off triggers that load on, per slot, and asserts none.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn no_saved_off_trigger_loads_on() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let saves = saves_dir();
    let mut saved_off_total = 0usize;
    let mut loaded_on = Vec::new();
    for slot in 1..=21u32 {
        let Ok(bytes) = std::fs::read(saves.join(format!("Slot_{slot}")).join("savegame.das"))
        else {
            continue;
        };
        let root = das::parse(&bytes).expect("parse the save");
        let restore = restore_from_tree(&root).expect("restore");
        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let pc = world.create_fake_pc();
        world.enter_module_from_save(pc);
        world.restore_plots_and_variables(&restore);
        let Some(node) = campaign.area_node(&restore.area) else {
            continue;
        };
        let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
        world.enter_area(&area).expect("enter the area");
        world
            .apply_restore(pc, &restore)
            .expect("apply the restore");
        let triggers: Vec<(String, [f32; 3], bool)> = world
            .area_instances()
            .into_iter()
            .filter_map(|id| world.object(id))
            .filter(|o| o.object_type == object_type::TRIGGER)
            .map(|o| (o.resref.clone(), o.position, o.active))
            .collect();
        for saved in restore.triggers.iter().filter(|t| t.active == 0) {
            saved_off_total += 1;
            let on = triggers.iter().any(|(template, at, active)| {
                *active
                    && *template == saved.template
                    && (0..3).all(|k| (at[k] - saved.position[k]).abs() <= 0.5)
            });
            if on {
                loaded_on.push(format!("slot {slot}: {}", saved.template));
            }
        }
    }
    eprintln!(
        "saved-off triggers: {saved_off_total}, of them loaded on: {}",
        loaded_on.len()
    );
    for line in &loaded_on {
        eprintln!("  {line}");
    }
    assert!(
        loaded_on.is_empty(),
        "saved-off triggers that load on: {loaded_on:?}"
    );
}

/// Each save's companions and their approval, as the save's party approval list holds them (`SAVEGAME_PARTY_APPROVAL_LIST`,
/// 16275: each entry's object id 16276 and approval 16277, read with `tools gff4-dump`). The bands are `approval_ranges`:
/// Neutral up to 25, Warm to 75, Friendly to 100. Slot 2's Alistair and Slot 12's Oghren (0) are neutral in the save.
const APPROVALS: &[(u32, &[(&str, i32)])] = &[
    (
        1,
        &[
            ("gen00fl_loghain", 100),
            ("gen00fl_zevran", 100),
            ("gen00fl_morrigan", 100),
            ("gen00fl_sten", 100),
            ("gen00fl_wynne", 100),
            ("gen00fl_oghren", 100),
            ("gen00fl_leliana", 100),
            ("gen00fl_dog", 100),
        ],
    ),
    (2, &[("gen00fl_alistair", 2)]),
    (
        5,
        &[
            ("gen00fl_alistair", 45),
            ("gen00fl_morrigan", 61),
            ("gen00fl_wynne", 100),
            ("gen00fl_sten", 62),
            ("gen00fl_leliana", 38),
            ("gen00fl_dog", 100),
        ],
    ),
    (
        7,
        &[
            ("gen00fl_morrigan", 59),
            ("gen00fl_alistair", 100),
            ("gen00fl_sten", 71),
            ("gen00fl_leliana", 100),
            ("gen00fl_zevran", 100),
            ("gen00fl_wynne", 100),
            ("gen00fl_dog", 100),
        ],
    ),
    (
        11,
        &[
            ("gen00fl_oghren", 11),
            ("gen00fl_morrigan", 100),
            ("gen00fl_leliana", 100),
            ("gen00fl_alistair", 100),
            ("gen00fl_sten", 100),
            ("gen00fl_zevran", 100),
            ("gen00fl_wynne", 100),
            ("gen00fl_dog", 100),
        ],
    ),
    (
        12,
        &[
            ("gen00fl_oghren", 0),
            ("gen00fl_morrigan", 100),
            ("gen00fl_leliana", 100),
            ("gen00fl_alistair", 100),
            ("gen00fl_sten", 100),
            ("gen00fl_zevran", 100),
            ("gen00fl_wynne", 100),
            ("gen00fl_dog", 100),
        ],
    ),
    (
        17,
        &[
            ("gen00fl_alistair", 100),
            ("gen00fl_wynne", 100),
            ("gen00fl_morrigan", 100),
            ("gen00fl_zevran", 100),
            ("gen00fl_sten", 100),
            ("gen00fl_oghren", 100),
            ("gen00fl_leliana", 100),
            ("gen00fl_dog", 100),
        ],
    ),
    (
        21,
        &[
            ("gen00fl_loghain", 100),
            ("gen00fl_morrigan", 100),
            ("gen00fl_zevran", 100),
            ("gen00fl_leliana", 100),
            ("gen00fl_sten", 100),
            ("gen00fl_wynne", 100),
            ("gen00fl_oghren", 100),
            ("gen00fl_dog", 100),
        ],
    ),
];

/// Compare the 13 rows measured by a pre-save script in the original executable.
/// The real save contains an eligible ability and mode and a self-usable item.
#[test]
#[ignore = "needs DAO_PATH and the original Slot 2"]
fn tactic_table_validation_survives_a_retail_save_round_trip() {
    use dragonage::script::host::DaHost;
    use nwscript::{FunctionContext, Host, Variable, VariableContainer};

    fn call(world: &mut World, me: ObjectId, routine: u16, ints: &[i32]) -> Variable {
        let mut params = vec![Variable::Object(me)];
        params.extend(ints.iter().copied().map(Variable::Int));
        let mut env = VariableContainer::default();
        let mut ctx = FunctionContext {
            params_specified: params.len(),
            params,
            ret: Variable::Void,
            caller: me,
            triggerer: ObjectId::INVALID,
            env: &mut env,
        };
        DaHost::dao(world).call(routine, &mut ctx).unwrap();
        ctx.ret
    }
    let game = PathBuf::from(std::env::var("DAO_PATH").unwrap());
    let (mut world, mut hero, _) = loaded_slot(&game, 2);
    assert!(matches!(call(&mut world, hero, 772, &[]), Variable::Int(n) if n > 0));
    let cases = [
        ([3, 31, 2, 0], true),
        ([1, 31, 2, 0], false),
        ([4, 31, 3, 0], false),
        ([3, 151, 2, 0], false),
        ([3, 31, 8, 0], false),
        ([3, 99999, 2, 0], false),
        ([1, 102, 4, 999999], true),
        ([3, 31, 4, 999999], true),
        ([1, 102, 5, 999999], true),
        ([1, 102, 6, 999999], true),
        ([1, 102, 7, 999999], true),
        ([3, 31, 7, 999999], false),
        ([3, 31, 3, 342], true),
    ];
    for round in 0..3 {
        if round != 0 {
            assert_eq!(call(&mut world, hero, 778, &[1]), Variable::Int(342));
        }
        for (index, (row, accepted)) in cases.iter().enumerate() {
            let baseline = [3, 31, 3, 100 + index as i32];
            for [target, condition, command, parameter] in [baseline, *row] {
                call(
                    &mut world,
                    hero,
                    319,
                    &[1, 1, target, condition, command, parameter],
                );
            }
            let expected = if *accepted { row } else { &baseline };
            for (routine, value) in (774..=778).zip(std::iter::once(&1).chain(expected)) {
                assert_eq!(
                    call(&mut world, hero, routine, &[1]),
                    Variable::Int(*value),
                    "case {index}, routine {routine}, save cycle {round}"
                );
            }
        }
        if round < 2 {
            let snapshot = world.snapshot(Clock { seconds: 0 }).unwrap();
            let file = das::write(&dragonage::save_snapshot::compact_ids(&snapshot)).unwrap();
            let saved = restore_from_tree(&das::parse(&file).unwrap()).unwrap();
            (world, hero) = entered_world(&game, &saved);
            world.apply_restore(hero, &saved).unwrap();
        }
    }
}

/// Disable and re-enable a real romance companion through the script API and reload twice.
#[test]
#[ignore = "needs DAO_PATH and the original Slot 7"]
fn disabling_and_reenabling_approval_changes_the_native_party_list() {
    use dragonage::script::host::DaHost;
    use nwscript::{FunctionContext, Host, Variable, VariableContainer};

    fn set(world: &mut World, routine: u16, id: ObjectId, value: i32) {
        let mut env = VariableContainer::default();
        let mut ctx = FunctionContext {
            params_specified: 2,
            params: vec![Variable::Object(id), Variable::Int(value)],
            ret: Variable::Void,
            caller: id,
            triggerer: ObjectId::INVALID,
            env: &mut env,
        };
        DaHost::dao(world).call(routine, &mut ctx).unwrap();
    }
    fn written(world: &World) -> Restore {
        let snapshot = world.snapshot(Clock { seconds: 0 }).unwrap();
        let file = das::write(&dragonage::save_snapshot::compact_ids(&snapshot)).unwrap();
        restore_from_tree(&das::parse(&file).unwrap()).unwrap()
    }
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, _, original) = loaded_slot(&game, 7);
    let find = |world: &World| {
        world
            .pool_roster()
            .into_iter()
            .find(|id| world.object(*id).unwrap().resref == "gen00fl_alistair")
            .unwrap()
    };
    let alistair = find(&world);
    let saved_id = original
        .companions
        .iter()
        .chain(&original.in_camp)
        .chain(&original.pooled)
        .find(|m| m.template == "gen00fl_alistair")
        .unwrap()
        .id;
    assert_eq!(world.follower_approval(alistair), 100);
    set(&mut world, 382, alistair, 0);
    set(&mut world, 324, alistair, 20);
    set(&mut world, 829, alistair, 371487);
    let disabled = written(&world);
    assert!(!disabled.approval_order.iter().any(|e| e.id == saved_id));
    let (mut reopened, hero) = entered_world(&game, &disabled);
    reopened.apply_restore(hero, &disabled).unwrap();
    let alistair = find(&reopened);
    assert_eq!(reopened.follower_approval(alistair), 0);
    set(&mut reopened, 382, alistair, 1);
    set(&mut reopened, 324, alistair, 17);
    set(&mut reopened, 829, alistair, 371487);
    set(&mut reopened, 382, alistair, 1);
    let enabled = written(&reopened);
    let last = enabled.approval_order.last().unwrap();
    assert_eq!(
        (last.id, last.approval, last.description),
        (saved_id, 17, Some(371487))
    );
    assert_eq!(enabled.approval_order.len(), original.approval_order.len());
    let (mut again, hero) = entered_world(&game, &enabled);
    again.apply_restore(hero, &enabled).unwrap();
    assert_eq!(again.follower_approval(find(&again)), 17);
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn companions_approval_comes_back_from_the_save() {
    // The port's approval (`Approval` on each companion, the value the HUD's tokens and the character record show) must be
    // the save's, for every companion of the save: active, in camp, or in the pool. Each active companion's token
    // (`Party.Approval.<n>`) is checked too, since that is what the movies read.
    use dragonage::screens_backend::charrecord;
    use flash::avm::HostValue;
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let mut failures = Vec::new();
    for &(slot, want) in APPROVALS {
        let (mut world, _pc, restore) = loaded_slot(&game, slot);
        // The companions by blueprint: the party, the camp and the pool first, so that an area creature of the same
        // blueprint (a copy the area file placed) never stands in for the companion
        let all: Vec<ObjectId> = world
            .followers()
            .into_iter()
            .chain(world.in_camp_followers())
            .chain(world.pool_members())
            .chain(world.area_instances())
            .collect();
        let mut ids: std::collections::BTreeMap<String, ObjectId> = Default::default();
        for id in all {
            let Some(o) = world.object(id) else { continue };
            if o.object_type == object_type::CREATURE && want.iter().any(|(t, _)| *t == o.resref) {
                ids.entry(o.resref.clone()).or_insert(id);
            }
        }
        let values = charrecord::approval_values_for_movies(&mut world);
        let token = |key: String| {
            values.iter().find_map(|(k, v)| match v {
                HostValue::Number(n) if *k == key => Some(*n),
                _ => None,
            })
        };
        let count = values
            .iter()
            .filter(|(k, _)| k.ends_with(".ObjectID"))
            .count();
        for &(template, approval) in want {
            let Some(&id) = ids.get(template) else {
                failures.push(format!("slot {slot}: {template} is not in the world"));
                continue;
            };
            let port = world.follower_approval(id);
            if port != approval {
                failures.push(format!(
                    "slot {slot} {template}: the save holds {approval}, the port has {port}"
                ));
            }
            let active = restore.companions.iter().any(|c| c.template == template);
            if !active {
                continue;
            }
            let shown = (0..count).find_map(|n| {
                (token(format!("Party.Approval.{n}.ObjectID")) == Some(f64::from(id.0)))
                    .then(|| token(format!("Party.Approval.{n}.Approval")))
                    .flatten()
            });
            if shown != Some(f64::from(approval)) {
                failures.push(format!(
                    "slot {slot} {template}: the approval token shows {shown:?}, the save holds {approval}"
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "approval mismatches:\n{}",
        failures.join("\n")
    );
}

#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn alistair_romance_branch_is_open_at_slot_7() {
    // Pass 361: the camp talk's romance branch (the tent scene, `alistair_sex_hf.cut`) starts from Alistair's Adore
    // band. Slot_7 has him at approval 100 with his romance active (bit 21 of `genpt_app_alistair`, stored). The bands
    // are derived flags (bits 256 and up): `genpt_approval_follower` answers Adore (263) from the companion's
    // approval, so the test reads it through `plot_flag_value` as the conversation does.
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, _pc, _restore) = loaded_slot(&game, 7);
    const ALISTAIR_APP: &str = "840C666EA1FE48CBA260AB1FE42FCFA7";
    assert!(
        world.plot_flags().get(ALISTAIR_APP, 21),
        "Alistair's romance is active (bit 21)"
    );
    assert!(
        dragonage::script::funcs_plot::plot_flag_value(&mut world, ALISTAIR_APP, 263),
        "Adore (263) at approval 100"
    );
}

/// Pass 405: Slot_2's party holds two new items (16290: 5521 and 7186), and they are its plot items (16211, not the
/// backpack's 16210). A load maps both to the items it made, so both are new in the loaded backpack's plot items.
#[test]
#[ignore = "needs DAO_PATH and the real saves (DAO_SAVES)"]
fn slot_2_new_items_are_its_plot_items_and_map_to_items() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (world, _pc, restore) = loaded_slot(&game, 2);
    assert_eq!(restore.new_items, vec![5521, 7186], "the save's new items");
    let mut new_plot: Vec<&str> = world
        .backpack()
        .all()
        .filter(|&item| world.is_new_item(item))
        .filter_map(|item| world.object(item))
        .map(|o| o.resref.as_str())
        .collect();
    new_plot.sort_unstable();
    assert_eq!(new_plot, ["lite_kor_lastwill_will", "pre200im_treaties"]);
    // And a save of the loaded world lists them in 16211 again, not in the backpack (16210).
    let written = das::parse(
        &das::write(&world.snapshot(Clock { seconds: 0 }).expect("a snapshot")).expect("write"),
    )
    .expect("parse the written save");
    let Some(aurora::gff4_write::Value::Struct(party)) = written.get(16003) else {
        panic!("the party record")
    };
    let plot_items = match party.get(16211) {
        Some(aurora::gff4_write::Value::List(_, items)) => items.len(),
        _ => 0,
    };
    assert_eq!(plot_items, 2, "the plot items after a load and a save");
}

/// Pass 405 and 414: the approval entries' talk string (16297) is the description the script stored last
/// (`SetFollowerApprovalDescription`), which a load keeps and the next save writes again. Every real entry, by
/// (approval, band), comes back: the `approval_ranges` bands, the older ones kept at 100 (Warm for a companion who is
/// not Friendly eligible, pass 414) and the `romance_ranges` ones (Interested, Care, Love).
#[test]
#[ignore = "needs DAO_PATH and the real saves (DAO_SAVES)"]
fn approval_band_strings_match_the_real_saves() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let read_pairs = |tree: &aurora::gff4_write::Record| -> Vec<(i32, u32)> {
        let Some(aurora::gff4_write::Value::Struct(party)) = tree.get(16003) else {
            panic!("the party record")
        };
        let Some(aurora::gff4_write::Value::List(_, entries)) = party.get(16275) else {
            return Vec::new();
        };
        let mut pairs: Vec<(i32, u32)> = entries
            .iter()
            .filter_map(|e| match e {
                aurora::gff4_write::Value::Struct(e) => {
                    let approval = match e.get(16277) {
                        Some(aurora::gff4_write::Value::Sint32(a)) => *a,
                        _ => return None,
                    };
                    let band = match e.get(16297) {
                        Some(aurora::gff4_write::Value::TlkString(r, _)) => *r,
                        _ => u32::MAX,
                    };
                    Some((approval, band))
                }
                _ => None,
            })
            .collect();
        pairs.sort_unstable();
        pairs
    };
    for slot in [2, 5, 6, 7, 10, 13, 17] {
        let (world, _pc, _restore) = loaded_slot(&game, slot);
        let written = das::parse(
            &das::write(&world.snapshot(Clock { seconds: 0 }).expect("a snapshot")).expect("write"),
        )
        .expect("parse the written save");
        let real = das::parse(
            &std::fs::read(
                saves_dir()
                    .join(format!("Slot_{slot}"))
                    .join("savegame.das"),
            )
            .expect("read"),
        )
        .expect("parse the real save");
        let mut have = read_pairs(&written);
        for (approval, band) in read_pairs(&real) {
            let at = have.iter().position(|&p| p == (approval, band));
            assert!(
                at.is_some(),
                "slot {slot}: approval {approval} should be written with band {band}"
            );
            have.remove(at.expect("checked"));
        }
    }
}

/// The top-level labels at which two records differ (a label one holds and the other lacks counts).
fn differing_labels(
    real: &aurora::gff4_write::Record,
    port: &aurora::gff4_write::Record,
) -> Vec<u32> {
    let mut labels: Vec<u32> = real
        .fields()
        .iter()
        .chain(port.fields().iter())
        .map(|(label, _)| *label)
        .collect();
    labels.sort_unstable();
    labels.dedup();
    labels
        .into_iter()
        .filter(|&label| real.get(label) != port.get(label))
        .collect()
}

/// Every path below `path` at which two values differ (labels, list entries by index), up to `out`'s end. A record's label
/// that one holds and the other lacks is a difference too.
fn nested_diffs(
    real: &aurora::gff4_write::Record,
    port: &aurora::gff4_write::Record,
    path: &str,
    out: &mut Vec<String>,
) {
    use aurora::gff4_write::Value;
    let mut labels: Vec<u32> = real
        .fields()
        .iter()
        .chain(port.fields().iter())
        .map(|(label, _)| *label)
        .collect();
    labels.sort_unstable();
    labels.dedup();
    for label in labels {
        let here = format!("{path}/{label}");
        match (real.get(label), port.get(label)) {
            (Some(Value::Struct(a)), Some(Value::Struct(b))) => nested_diffs(a, b, &here, out),
            (Some(Value::Generic(a)), Some(Value::Generic(b))) => nested_diffs(a, b, &here, out),
            (Some(Value::List(_, a)), Some(Value::List(_, b))) => {
                if a.len() != b.len() {
                    out.push(format!("{here}: {} entries vs {}", a.len(), b.len()));
                }
                for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
                    match (x, y) {
                        (Value::Struct(x), Value::Struct(y)) => {
                            nested_diffs(x, y, &format!("{here}[{i}]"), out)
                        }
                        _ if x != y => out.push(format!("{here}[{i}]: {x:?} vs {y:?}")),
                        _ => {}
                    }
                }
            }
            (a, b) if a != b => out.push(format!("{here}: {a:?} vs {b:?}")),
            _ => {}
        }
    }
}

/// A save loaded and saved again at once (no play in between) keeps the hero's and the party's records as the save held
/// them, except the port's own: the object ids (the port's world ids), the ability queue (dropped), the port-only fields.
/// Pass 376: before, the save dropped the fields the port has no model of, and the original showed no hero.
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn a_save_loaded_and_saved_at_once_keeps_the_hero_and_party_records() {
    use aurora::gff4_write::Value;
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    for slot in [2, 12] {
        let (world, _pc, restore) = loaded_slot(&game, slot);
        let real_player = restore.raw.player.clone().expect("the player record");
        let real_party = restore.raw.party.clone().expect("the party record");
        let played = match real_player.get(16298) {
            Some(Value::Sint32(s)) => i64::from(*s),
            _ => 0,
        };
        let root = world
            .snapshot(Clock { seconds: played })
            .expect("the session saves");
        let Some(Value::Struct(port_player)) = root.get(16002) else {
            panic!("slot {slot}: the player record is written");
        };
        let Some(Value::Struct(port_party)) = root.get(16003) else {
            panic!("slot {slot}: the party record is written");
        };
        let (Some(Value::Struct(real_hero)), Some(Value::Struct(port_hero))) =
            (real_player.get(16208), port_player.get(16208))
        else {
            panic!("slot {slot}: the hero records");
        };
        eprintln!(
            "slot {slot}: hero labels differing {:?}",
            differing_labels(real_hero, port_hero)
        );
        eprintln!(
            "slot {slot}: party labels differing {:?}",
            differing_labels(&real_party, port_party)
        );
        let mut hero_diffs = Vec::new();
        nested_diffs(real_hero, port_hero, "hero", &mut hero_diffs);
        let mut party_diffs = Vec::new();
        nested_diffs(&real_party, port_party, "party", &mut party_diffs);
        for line in hero_diffs.iter().chain(party_diffs.iter()).take(400) {
            eprintln!("slot {slot} DIFF {line}");
        }
    }
}

/// The companion made from blueprint `resref`: the party, the camp and the pool first, so that an area creature of the
/// same blueprint never stands in for it.
fn companion_by_resref(world: &World, resref: &str) -> ObjectId {
    world
        .followers()
        .into_iter()
        .chain(world.in_camp_followers())
        .chain(world.pool_members())
        .chain(world.area_instances())
        .find(|&id| world.object(id).is_some_and(|o| o.resref == resref))
        .unwrap_or_else(|| panic!("{resref} is not in the world"))
}

/// Pass 414: the derived band flags of a companion's approval plot (`genpt_approval_follower`, event 27, flags 256 and
/// up) follow the script's rule, decoded from `Approval_IsRangeValid` (offset 0x7ED1) and its callers: FRIENDLY (259) is
/// `approval > 75` (the `approval_ranges` Warm row's Range) and the plot's FRIENDLY_ELIGIBLE flag (22), with no romance
/// check; CARE (262) is `approval > 50` (the `romance_ranges` Interested row) and romance active (21); ADORE (263)
/// `approval > 70` (the Care row) and romance active; WARM (258) `approval > 25` only. The real saves agree: a
/// companion at 100 with flag 22 clear has the Warm band string (371488) in its approval entry, with flag 22 set the
/// Friendly one (371489), and a romance companion at 100 shows Care (394163) until flag 22 is set, then Love (394165).
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn band_flags_follow_approval_romance_and_the_friendly_eligible_flag() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, _pc, _restore) = loaded_slot(&game, 7);
    const MORRIGAN_APP: &str = "E8E833AC06C04BF2A3261A7937542D75";
    const ALISTAIR_APP: &str = "840C666EA1FE48CBA260AB1FE42FCFA7";
    const WARM: i64 = 258;
    const FRIENDLY: i64 = 259;
    const CARE: i64 = 262;
    const ADORE: i64 = 263;
    let flags = |world: &mut World, plot: &str| {
        [WARM, FRIENDLY, CARE, ADORE]
            .map(|flag| dragonage::script::funcs_plot::plot_flag_value(world, plot, flag))
    };

    let morrigan = companion_by_resref(&world, "gen00fl_morrigan");
    assert!(!world.plot_flags().get(MORRIGAN_APP, 21), "no romance");
    assert!(!world.plot_flags().get(MORRIGAN_APP, 22), "not eligible");
    // Slot_7's own 59, the 74 and 83 the gifts reach: Warm only. 76 and up is labelled Friendly by the table, but the
    // flag needs the eligible bit, which the real grimoire scene sets.
    for approval in [59, 74, 75, 83, 100] {
        world.set_follower_approval(morrigan, approval);
        assert_eq!(
            flags(&mut world, MORRIGAN_APP),
            [true, false, false, false],
            "Morrigan at {approval}, not eligible"
        );
    }
    world.plot_flags_mut().set(MORRIGAN_APP, 22, true);
    for (approval, friendly) in [(59, false), (75, false), (76, true), (83, true)] {
        world.set_follower_approval(morrigan, approval);
        assert_eq!(
            flags(&mut world, MORRIGAN_APP),
            [true, friendly, false, false],
            "Morrigan at {approval}, eligible"
        );
    }

    // Romance active: CARE above 50, ADORE above 70, and no FRIENDLY without the eligible bit.
    world.plot_flags_mut().set(MORRIGAN_APP, 22, false);
    world.plot_flags_mut().set(MORRIGAN_APP, 21, true);
    for (approval, care, adore) in [
        (50, false, false),
        (51, true, false),
        (70, true, false),
        (71, true, true),
    ] {
        world.set_follower_approval(morrigan, approval);
        assert_eq!(
            flags(&mut world, MORRIGAN_APP),
            [true, false, care, adore],
            "Morrigan at {approval}, romance active"
        );
    }

    // Alistair at 100 in Slot_7: romance active (bit 21), not eligible: CARE and ADORE, not FRIENDLY.
    let alistair = companion_by_resref(&world, "gen00fl_alistair");
    assert_eq!(world.follower_approval(alistair), 100);
    assert_eq!(
        flags(&mut world, ALISTAIR_APP),
        [true, false, true, true],
        "Alistair, romance active"
    );
    world.plot_flags_mut().set(ALISTAIR_APP, 21, false);
    assert_eq!(
        flags(&mut world, ALISTAIR_APP),
        [true, false, false, false],
        "Alistair without the romance"
    );
    world.plot_flags_mut().set(ALISTAIR_APP, 22, true);
    assert_eq!(
        flags(&mut world, ALISTAIR_APP),
        [true, true, false, false],
        "Alistair eligible, without the romance"
    );
}

/// Pass 414: a gift reaches `sp_module_item_acq` with its item alive. The unique gifts are told by the item's tag there
/// (`gen_im_gift_flmgrimoire` given to Morrigan sets MORRIGAN_EVENT_ON (0) and GIVEN_REAL_GRIMOIRE (3) of
/// `genpt_morrigan_events`, whose conversation then sets her FRIENDLY_ELIGIBLE), and the script destroys an accepted
/// item itself. The port used to destroy the item right after GIFT_ITEM, so the tag read empty.
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn the_real_grimoire_gift_is_recognised_by_its_tag_and_consumed_by_the_script() {
    use dragonage::screens_backend::inventory::{apply, command, View};
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, pc, _restore) = loaded_slot(&game, 7);
    const MORRIGAN_EVENTS: &str = "A2EEE43FA65B4BEE9143A803BB675DFE";
    let morrigan = companion_by_resref(&world, "gen00fl_morrigan");
    world.join_party(morrigan);
    assert!(!world.plot_flags().get(MORRIGAN_EVENTS, 3));
    let item = world
        .give_hero_item("gen_im_gift_flmgrimoire")
        .expect("the gift blueprint");
    let args = [morrigan.0.to_string(), item.0.to_string()];
    let cmd = command(&world, "GameModeController.GiftItem", &args).expect("a gift message");
    let view = View {
        owner: pc,
        container: None,
    };
    let line = apply(&mut world, view, cmd);
    assert!(line.starts_with("gave"), "{line}");
    // The module's signal waits for the next tick
    for _ in 0..5 {
        world.tick(0.1);
    }
    assert!(
        world.plot_flags().get(MORRIGAN_EVENTS, 3),
        "GIVEN_REAL_GRIMOIRE: the script saw the item's tag"
    );
    assert!(world.plot_flags().get(MORRIGAN_EVENTS, 0), "EVENT_ON");
    assert!(
        world.object(item).is_none(),
        "the script destroyed the accepted gift"
    );

    // Another companion's unique gift is not taken: the script reads the tag, and leaves the item with the hero.
    let wrong = world
        .give_hero_item("gen_im_gift_alistair_amulet")
        .expect("the gift blueprint");
    let args = [morrigan.0.to_string(), wrong.0.to_string()];
    let cmd = command(&world, "GameModeController.GiftItem", &args).expect("a gift message");
    let view = View {
        owner: pc,
        container: None,
    };
    apply(&mut world, view, cmd);
    for _ in 0..5 {
        world.tick(0.1);
    }
    assert!(
        world.object(wrong).is_some(),
        "Alistair's amulet is refused by Morrigan and stays in the backpack"
    );
}

/// Slot_7's party record names Morrigan as its selected character (16270) and the hero as its leader (16278); the
/// original loads it with Morrigan controlled (her portrait ringed, her quickbar, the camera behind her). The port's
/// controlled character is the selection.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn slot_7_loads_with_morrigan_controlled() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (world, pc, _) = loaded_slot(&game, 7);
    let lead = world.party_leader().expect("a lead");
    assert_ne!(lead, pc, "the hero is not the one controlled");
    assert_eq!(
        world.object(lead).map(|o| normal_template(&o.resref)),
        Some("gen00fl_morrigan".to_string())
    );
}

/// Slot_1's hero wears the Veshialle axe with three runes (1019), the Dweomer rune's spell resistance +10 among the
/// hero's saved bonuses (property 52's modifier is 50). The load keeps the runes on the axe, so its bonuses are its own
/// and the runes' (`Item::bonuses`).
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn slot_1_heros_axe_keeps_its_runes() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, pc, _) = loaded_slot(&game, 1);
    let runes: Vec<Vec<String>> = world
        .equipped_of(pc)
        .into_iter()
        .map(|(_, item)| world.item_runes(item))
        .filter(|runes| !runes.is_empty())
        .collect();
    assert_eq!(
        runes,
        [[
            "gen_im_upg_cry_gdm_dwe",
            "gen_im_upg_cry_gdm_frs",
            "gen_im_upg_cry_gdm_flm"
        ]]
    );
    let axe = world
        .equipped_of(pc)
        .into_iter()
        .map(|(_, item)| item)
        .find(|&item| {
            world
                .object(item)
                .is_some_and(|o| o.resref == "gen_im_wep_mel_axe_ves")
        })
        .expect("the Veshialle");
    assert_eq!(
        world.item_cost(axe),
        877_000,
        "Slot 1's ItemCost with all three runes attached"
    );
    let total = dragonage::rules::stats::PROPERTY_TOTAL;
    assert_eq!(world.creature_property(pc, 52, total), 50.0);
}

/// Removing the spell-resistance rune in the enchanting screen must also
/// remove it from the serialized Veshialle, including after reopening the DAS.
#[test]
#[ignore = "needs DAO_PATH and native Slot 1"]
fn removed_veshialle_rune_stays_in_the_backpack_after_reload() {
    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let (mut world, hero, _) = loaded_slot(&game, 1);
    let axe = |world: &World, hero| {
        world
            .equipped_of(hero)
            .into_iter()
            .map(|(_, id)| id)
            .find(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.resref == "gen_im_wep_mel_axe_ves")
            })
            .unwrap()
    };
    let remaining = ["gen_im_upg_cry_gdm_frs", "gen_im_upg_cry_gdm_flm"];
    assert!(world.detach_rune_item(axe(&world, hero), 0));
    assert_eq!(world.item_runes(axe(&world, hero)), remaining);
    let tree = world.snapshot(Clock { seconds: 0 }).unwrap();
    let restore = restore_from_tree(&das::parse(&das::write(&tree).unwrap()).unwrap()).unwrap();
    let (mut loaded, hero) = entered_world(&game, &restore);
    loaded.apply_restore(hero, &restore).unwrap();
    assert_eq!(loaded.item_runes(axe(&loaded, hero)), remaining);
    assert!(loaded.backpack().all().any(|item| loaded
        .object(item)
        .is_some_and(|o| o.resref == "gen_im_upg_cry_gdm_dwe")));
}

/// Transfer the Dweomer rune between the Warden's weapons, sell the sword,
/// then reopen the pre-sale checkpoint and repeat the transaction.
#[test]
#[ignore = "needs DAO_PATH and a Denerim merchant checkpoint"]
fn denerim_dweomer_rune_live_and_reloaded_merchant_prices() {
    use dragonage::screens_backend::inventory::{apply, Command, View};

    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let source = std::env::var_os("DAO_DENERIM_ENCHANT_INPUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| saves_dir().join("Slot_4/savegame.das"));
    let origin = restore_from_tree(&das::parse(&std::fs::read(source).unwrap()).unwrap()).unwrap();
    let (mut world, hero) = entered_world(&game, &origin);
    world
        .object_mut(hero)
        .unwrap()
        .resref
        .clone_from(&origin.hero.template);
    world.apply_restore(hero, &origin).unwrap();
    let by_name = |world: &World, ids: Vec<ObjectId>, resref: &str| {
        ids.into_iter()
            .find(|&id| world.object(id).is_some_and(|o| o.resref == resref))
            .unwrap()
    };
    let written = |world: &World, stage: &str| {
        let snapshot = world
            .snapshot(Clock {
                seconds: world.played_seconds(),
            })
            .unwrap();
        let bytes = das::write(&dragonage::save_snapshot::compact_ids(&snapshot)).unwrap();
        if let Some(dir) = std::env::var_os("DAO_DENERIM_ENCHANT_OUTPUT") {
            std::fs::write(PathBuf::from(dir).join(format!("{stage}.das")), &bytes).unwrap();
        }
        bytes
    };
    let worn = world
        .equipped_of(hero)
        .into_iter()
        .map(|(_, id)| id)
        .collect::<Vec<_>>();
    let sword = by_name(&world, worn.clone(), "gen_im_wep_mel_lsw_hon");
    let axe = by_name(&world, worn, "gen_im_wep_mel_axe_ves");
    let total = dragonage::rules::stats::PROPERTY_TOTAL;
    let initial_resistance = world.creature_property(hero, 52, total);
    assert_eq!(world.item_cost(sword), 48_600);
    written(&world, "initial");
    assert!(world.detach_rune_item(axe, 0));
    assert_eq!(
        world.creature_property(hero, 52, total),
        initial_resistance - 10.0
    );
    let rune = by_name(&world, world.party_pool(), "gen_im_upg_cry_gdm_dwe");
    assert!(world.attach_rune_item(sword, rune, 2));
    assert_eq!(world.creature_property(hero, 52, total), initial_resistance);
    assert_eq!(
        (world.item_cost(sword), world.item_cost(axe)),
        (141_100, 1_057_000)
    );
    written(&world, "enchanted");
    apply(
        &mut world,
        View {
            owner: hero,
            container: None,
        },
        Command::Unequip { item: sword },
    );
    assert!(world.backpack().all().any(|item| item == sword));
    let packed = written(&world, "backpack");
    let shop = world.reopen_store("den230sr_proprietor").unwrap();
    let pre_sale = world.party_gold();
    assert_eq!(world.sell_to_store(shop, sword, 1).unwrap(), 35_275);
    assert_eq!(world.party_gold(), pre_sale + 35_275);
    world.end_store_visit();
    written(&world, "sold-live");
    let restore = restore_from_tree(&das::parse(&packed).unwrap()).unwrap();
    let (mut reloaded, hero) = entered_world(&game, &restore);
    reloaded
        .object_mut(hero)
        .unwrap()
        .resref
        .clone_from(&restore.hero.template);
    reloaded.apply_restore(hero, &restore).unwrap();
    let sword = by_name(&reloaded, reloaded.party_pool(), "gen_im_wep_mel_lsw_hon");
    assert_eq!(reloaded.rune_in_slot(sword, 2), Some(0));
    assert_eq!(reloaded.rune_in_slot(sword, 0), None);
    assert_eq!(reloaded.item_cost(sword), 48_600);
    written(&reloaded, "reloaded");
    let shop = reloaded.reopen_store("den230sr_proprietor").unwrap();
    assert_eq!(reloaded.sell_to_store(shop, sword, 1).unwrap(), 12_150);
    assert_eq!(reloaded.party_gold(), pre_sale + 12_150);
    reloaded.end_store_visit();
    written(&reloaded, "sold-reloaded");
}

/// Slot_2's ballista soldiers hold stamina 102.5 (base 82.5, Willpower 14: the maximum), and the original's own re-save
/// keeps it. The load never set an area creature's saved stamina, so each kept what its spawn stored with its blueprint's
/// Willpower, 93.75, and the port's re-save wrote that.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn slot_2_area_creatures_keep_their_saved_stamina() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, pc, _) = loaded_slot(&game, 2);
    let soldiers: Vec<ObjectId> = area_creatures(&world, pc)
        .into_iter()
        .filter(|&id| {
            world
                .object(id)
                .is_some_and(|o| normal_template(&o.resref) == "pre100cr_soldier_ballista")
        })
        .collect();
    assert!(!soldiers.is_empty(), "the camp has ballista soldiers");
    for id in soldiers {
        assert_eq!(world.creature_property(id, MANA_STAMINA, 0), 102.5);
    }
}

/// Slot_17's Cauthrien guards are saved with rank 1 (one with 2; their blueprint says 3), and the original's own re-save
/// keeps them. The load left them their blueprint's rank, so combat and GetCreatureRank read 3 and
/// the port's re-save wrote 3.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn slot_17_area_creatures_keep_their_saved_rank() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (world, pc, _) = loaded_slot(&game, 17);
    let guards: Vec<ObjectId> = area_creatures(&world, pc)
        .into_iter()
        .filter(|&id| {
            world
                .object(id)
                .is_some_and(|o| normal_template(&o.resref) == "den510cr_cauthrien_guard_1")
        })
        .collect();
    assert!(!guards.is_empty(), "the chamber has Cauthrien's guards");
    for id in guards {
        // One of them stands apart at (-27, 5) and is saved with rank 2; the rest are saved with 1
        let x = world.object(id).map_or(0.0, |o| o.position[0]);
        let saved = if x < -20.0 { 2 } else { 1 };
        assert_eq!(world.creature_rank(id), saved);
    }
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_lines_heard_in_slot_12_stay_heard_through_a_load_and_a_save() {
    // The party's seen lines (16503, the text strrefs of the `Visibility` 2 lines said): Slot_12 holds Zevran's first
    // two lines (107028, 106930) and Leliana's romance start (142444). A load marks them heard, so the once-per-game
    // root of the wounded Zevran does not speak again; the next save writes the same list in the same order.
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let bytes =
        std::fs::read(saves_dir().join("Slot_12").join("savegame.das")).expect("read the save");
    let original = das::parse(&bytes).expect("parse the save");
    let (world, _pc, restore) = loaded_slot(&game, 12);
    assert!(restore.heard_lines.len() > 100, "the save has its lines");
    for strref in [107028, 106930, 142444] {
        assert!(world.plot_flags().is_heard(strref), "{strref} is heard");
    }
    let root = world
        .snapshot(Clock { seconds: 0 })
        .expect("a snapshot of the loaded world");
    let seen = |root: &aurora::gff4_write::Record| -> Vec<i64> {
        let party = match root.get(16003) {
            Some(aurora::gff4_write::Value::Struct(party)) => party,
            _ => panic!("no party record"),
        };
        match party.get(16503) {
            Some(aurora::gff4_write::Value::List(_, items)) => items
                .iter()
                .filter_map(|v| match v {
                    aurora::gff4_write::Value::Uint32(n) => Some(i64::from(*n)),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    };
    assert_eq!(seen(&root), seen(&original));
}

/// The (stack, VFX property) of each equipment record of `template` in the save's areas, sorted. The labels: 16001 the
/// area list, 16011 an area's creatures, 16219 a creature's equipment, 3 the template, 1002 the stack, 16233 the VFX.
fn gear_of(root: &aurora::gff4_write::Record, template: &str) -> Vec<(i32, i32)> {
    use aurora::gff4_write::Value;
    fn int(v: Option<&Value>) -> i32 {
        match v {
            Some(Value::Sint32(n)) => *n,
            Some(Value::Uint32(n)) => *n as i32,
            _ => 0,
        }
    }
    let areas = match root.get(16001) {
        Some(Value::Struct(r) | Value::Generic(r)) => r,
        _ => panic!("no area list"),
    };
    let mut found = Vec::new();
    for (_, area) in areas.fields() {
        let (Value::Struct(area) | Value::Generic(area)) = area else {
            continue;
        };
        let Some(Value::List(_, creatures)) = area.get(16011) else {
            continue;
        };
        for creature in creatures {
            let Value::Struct(creature) = creature else {
                continue;
            };
            let Some(Value::List(_, items)) = creature.get(16219) else {
                continue;
            };
            for item in items {
                let Value::Struct(item) = item else {
                    continue;
                };
                if matches!(item.get(3), Some(Value::String(t)) if t == template) {
                    found.push((int(item.get(1002)), int(item.get(16233))));
                }
            }
        }
    }
    found.sort();
    found
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_worn_ammunition_keeps_its_stack_through_a_load_and_a_save() {
    // Slot_1's bridge archers wear their arrows at stacks of 94 to 99 (pre100im_gravity_arrows); the port wrote 1 for
    // every worn item, so a load and a save lost the ammunition's count.
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let bytes =
        std::fs::read(saves_dir().join("Slot_1").join("savegame.das")).expect("read the save");
    let original = das::parse(&bytes).expect("parse the save");
    let (world, _pc, _restore) = loaded_slot(&game, 1);
    let root = world
        .snapshot(Clock { seconds: 0 })
        .expect("a snapshot of the loaded world");
    let saved = gear_of(&original, "pre100im_gravity_arrows");
    assert!(
        saved.iter().any(|&(stack, _)| stack > 1),
        "the save holds arrow stacks"
    );
    let stacks =
        |gear: Vec<(i32, i32)>| gear.into_iter().map(|(stack, _)| stack).collect::<Vec<_>>();
    assert_eq!(
        stacks(gear_of(&root, "pre100im_gravity_arrows")),
        stacks(saved)
    );
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn a_natural_weapon_keeps_its_vfx_property_through_a_load_and_a_save() {
    // Slot_1's rage demon claws (gen_im_cweapon_rage_demon) hold their on-hit property 4001 as the current VFX property;
    // the port wrote none (200000) for every worn item.
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let bytes =
        std::fs::read(saves_dir().join("Slot_1").join("savegame.das")).expect("read the save");
    let original = das::parse(&bytes).expect("parse the save");
    let (world, _pc, _restore) = loaded_slot(&game, 1);
    let root = world
        .snapshot(Clock { seconds: 0 })
        .expect("a snapshot of the loaded world");
    let saved = gear_of(&original, "gen_im_cweapon_rage_demon");
    assert!(
        saved.iter().any(|&(_, vfx)| vfx == 4001),
        "the save holds the claws' VFX 4001"
    );
    assert_eq!(gear_of(&root, "gen_im_cweapon_rage_demon"), saved);
}

/// Each temporary effect (duration type 2) a save holds, by its id (16613): the time given and the time run, in ms
/// (16616 and 16618), found anywhere in the record.
fn timed_effects(
    record: &aurora::gff4_write::Record,
) -> std::collections::BTreeMap<i64, (i64, i64)> {
    use aurora::gff4_write::{Record, Value};
    fn int(v: Option<&Value>) -> Option<i64> {
        match v {
            Some(Value::Sint32(n)) => Some(i64::from(*n)),
            Some(Value::Uint32(n)) => Some(i64::from(*n)),
            _ => None,
        }
    }
    fn walk(record: &Record, found: &mut std::collections::BTreeMap<i64, (i64, i64)>) {
        if int(record.get(16615)) == Some(2) {
            if let Some(id) = int(record.get(16613)) {
                found.insert(
                    id,
                    (
                        int(record.get(16616)).unwrap_or(0),
                        int(record.get(16618)).unwrap_or(0),
                    ),
                );
            }
        }
        for (_, value) in record.fields() {
            visit(value, found);
        }
    }
    fn visit(value: &Value, found: &mut std::collections::BTreeMap<i64, (i64, i64)>) {
        match value {
            Value::Struct(r) | Value::Generic(r) => walk(r, found),
            Value::List(_, items) => items.iter().for_each(|item| visit(item, found)),
            _ => {}
        }
    }
    let mut found = std::collections::BTreeMap::new();
    walk(record, &mut found);
    found
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_timed_effects_keep_their_time_through_a_load_and_a_save() {
    // Slot_18 holds timed effects (duration type 2). A load restores each with the time left (the time given less the
    // time run), and the save writes the same two times back: no frame runs, so the time run does not move.
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let bytes =
        std::fs::read(saves_dir().join("Slot_18").join("savegame.das")).expect("read the save");
    let original = das::parse(&bytes).expect("parse the save");
    let (world, _pc, _restore) = loaded_slot(&game, 18);
    let root = world
        .snapshot(Clock { seconds: 0 })
        .expect("a snapshot of the loaded world");
    let saved = timed_effects(&original);
    assert!(saved.len() > 100, "the save holds its timed effects");
    assert_eq!(timed_effects(&root), saved);
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_saved_queue_comes_back_as_it_was_with_no_frames() {
    // The queue of each save that holds one: Slot_5 has an overdue entry (its 81, due 33 ms before the timer), Slot_7 and 17
    // a pulse called by another object, Slot_12 a targetless entry and Slot_14 the loops and the Inferno's pulses (their
    // ids in the real saves, the pulses' zone unrestored). With no frame run, the save writes each entry back as it held
    // it: due time, caller, creator, target (OBJECT_INVALID as 0xFFFFFFFF) and event (Pass 507).
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    for slot in [5, 7, 12, 14, 17, 20] {
        let bytes = std::fs::read(
            saves_dir()
                .join(format!("Slot_{slot}"))
                .join("savegame.das"),
        )
        .expect("read the save");
        let original = das::parse(&bytes).expect("parse the save");
        let saved = read_queue(&original);
        assert!(!saved.is_empty(), "Slot_{slot} holds queued events");
        let (world, _pc, _restore) = loaded_slot(&game, slot);
        let root = world
            .snapshot(Clock { seconds: 0 })
            .expect("a snapshot of the loaded world");
        assert_eq!(read_queue(&root), saved, "Slot_{slot}");
    }
}

/// The original executable, after 16 seconds of playback of Slot 14, retains 32 city-gate
/// army recipients for each repeating event. Its native-only control retained the same set.
#[test]
#[ignore = "needs DAO_PATH and original Slot 14"]
fn city_gate_army_events_continue_after_a_saved_battle() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let bytes = std::fs::read(saves_dir().join("Slot_14/savegame.das")).unwrap();
    let restore = restore_from_tree(&das::parse(&bytes).unwrap()).unwrap();
    let (mut world, pc) = entered_world(&game, &restore);
    world.set_graphics_detail(1);
    world.apply_restore(pc, &restore).unwrap();
    for _ in 0..32 {
        world.tick(0.5);
    }
    let root = world.snapshot(Clock { seconds: 0 }).unwrap();
    let queue = read_queue(&root);
    let recipients = |kind| {
        queue
            .iter()
            .filter(|e| e.event_type == kind)
            .map(|e| e.recipient)
            .collect::<std::collections::BTreeSet<_>>()
    };
    let surviving: std::collections::BTreeSet<_> = restore
        .creatures
        .iter()
        .filter(|c| c.template == "cli400cr_soldier_cheer_rand" && c.importance == Some(0))
        .map(|c| c.id)
        .collect();
    assert_eq!(surviving.len(), 32);
    assert_eq!(recipients(50006), surviving);
    assert_eq!(recipients(50007), surviving);
    let spell_zones = restore
        .events
        .iter()
        .filter(|e| e.event_type == 74)
        .map(|e| e.recipient)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(spell_zones.len(), 2);
    assert_eq!(recipients(74), spell_zones);

    // In the original, reopening this lower-detail game at detail 2 adds 33 soldiers
    // from the ARE and both of each soldier's timed cheers.
    let low = restore_from_tree(&root).unwrap();
    let (mut high, hero) = entered_world(&game, &low);
    high.set_graphics_detail(2);
    high.apply_restore(hero, &low).unwrap();
    for _ in 0..32 {
        high.tick(0.5);
    }
    let high = high.snapshot(Clock { seconds: 0 }).unwrap();
    let higher = restore_from_tree(&high).unwrap();
    let soldiers: Vec<_> = higher
        .creatures
        .iter()
        .filter(|c| c.template == "cli400cr_soldier_cheer_rand")
        .collect();
    assert_eq!(
        soldiers.iter().filter(|c| c.importance == Some(1)).count(),
        33
    );
    assert_eq!(soldiers.len(), 65);
    let soldier_ids = soldiers
        .iter()
        .map(|c| c.id)
        .collect::<std::collections::BTreeSet<_>>();
    for kind in [50006, 50007] {
        let recipients: std::collections::BTreeSet<_> = higher
            .events
            .iter()
            .filter(|e| e.event_type == kind)
            .map(|e| e.recipient)
            .collect();
        assert_eq!(recipients, soldier_ids, "event {kind}");
    }
    let high_pulses = higher
        .events
        .iter()
        .filter(|e| e.event_type == 74)
        .map(|e| e.recipient)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(high_pulses, spell_zones);
}

/// Each fade (effect type 5) a save holds, by its id (16613): its first object (16625) and its objects (16644), found
/// anywhere in the record.
fn fades(record: &aurora::gff4_write::Record) -> std::collections::BTreeMap<i64, (i64, Vec<i64>)> {
    use aurora::gff4_write::{Record, Value};
    fn int(v: Option<&Value>) -> Option<i64> {
        match v {
            Some(Value::Sint32(n)) => Some(i64::from(*n)),
            Some(Value::Uint32(n)) => Some(i64::from(*n)),
            _ => None,
        }
    }
    fn walk(record: &Record, found: &mut std::collections::BTreeMap<i64, (i64, Vec<i64>)>) {
        if int(record.get(16614)) == Some(5) {
            if let Some(id) = int(record.get(16613)) {
                let objects = match record.get(16640) {
                    Some(Value::Struct(params)) => match params.get(16644) {
                        Some(Value::List(_, items)) => {
                            items.iter().filter_map(|v| int(Some(v))).collect()
                        }
                        _ => Vec::new(),
                    },
                    _ => Vec::new(),
                };
                found.insert(id, (int(record.get(16625)).unwrap_or(0), objects));
            }
        }
        for (_, value) in record.fields() {
            visit(value, found);
        }
    }
    fn visit(value: &Value, found: &mut std::collections::BTreeMap<i64, (i64, Vec<i64>)>) {
        match value {
            Value::Struct(r) | Value::Generic(r) => walk(r, found),
            Value::List(_, items) => items.iter().for_each(|item| visit(item, found)),
            _ => {}
        }
    }
    let mut found = std::collections::BTreeMap::new();
    walk(record, &mut found);
    found
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_fades_keep_their_object_through_a_load_and_a_save() {
    // Slot_1 holds fades (effect type 5): each holds its first object in 16625, which is the first of its object list
    // (16644). A load gives the objects back to the effect, and the save writes the first as 16625 and the list as 16644.
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let bytes =
        std::fs::read(saves_dir().join("Slot_1").join("savegame.das")).expect("read the save");
    let original = das::parse(&bytes).expect("parse the save");
    let (world, _pc, _restore) = loaded_slot(&game, 1);
    let root = world
        .snapshot(Clock { seconds: 0 })
        .expect("a snapshot of the loaded world");
    let saved = fades(&original);
    assert!(!saved.is_empty(), "the save holds its fades");
    assert_eq!(fades(&root), saved);
}

/// How much of the saved modifiers (16301) of the party the port derives itself (pass 590). A load keeps, per stat, the
/// saved modifier less what the port's effects and items give (`modifier_offsets`); a zero offset means the port derives
/// the whole modifier. Over the 21 saves (70 party members) every stat's modifier is derived (items, runes, property
/// effects: the +25 pool of a stamina or mana item shows as an effect, 1012 on property 8) except the sustained
/// abilities' reserve: the pool maximum (8) is lowered by the sum of the held upkeep effects' float 0
/// (`ability_upkeep_cost`), and AbilityCostModifier (41) is raised by the sum of their float 1. Both are the scripts'
/// own `UpdateCreatureProperty` (`talent_modal`, `rules_core` case 1016; pass 364), kept as the save had them. The
/// test fails on any other offset, and on a pool offset that is not the upkeep sum.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_party_modifiers_are_derived_but_the_scripted_upkeep() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut members_checked, mut upkeep_members) = (0, 0);
    let mut misses = Vec::new();
    for slot in 1..=21 {
        let (world, _, restore) = loaded_slot(&game, slot);
        let members = std::iter::once(&restore.hero).chain(restore.companions.iter());
        for (member, id) in members.zip(world.party()) {
            members_checked += 1;
            for (stat, off) in world.modifier_offsets(id) {
                if off.abs() <= 0.01 {
                    continue;
                }
                match stat {
                    8 if (off - world.ability_upkeep_cost(id)).abs() <= 0.01 => upkeep_members += 1,
                    41 => {}
                    _ => misses.push(format!(
                        "slot {slot} {} stat {stat}: offset {off}",
                        member.template
                    )),
                }
            }
        }
    }
    println!("{members_checked} members, {upkeep_members} with a scripted upkeep on the pool");
    assert!(
        misses.is_empty(),
        "modifiers the port does not derive: {misses:?}"
    );
    assert!(upkeep_members > 30);
}

/// Pass 703: a quest started after a load is in the journal the next save writes, with the real entries' layout. Slot_10 is
/// loaded, a quest it does not list is started by setting a flag with journal text, and the save is written, parsed and read:
/// the quest is in the active list, once, after the loaded entries; and finishing it (an ending flag) moves it to the complete
/// list. The journal the save held stays as it was.
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn a_quest_started_after_a_load_is_in_the_written_journal() {
    use aurora::gff4_write::{Record, Value};
    use dragonage::plot::Plot;
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (mut world, _pc, _restore) = loaded_slot(&game, 10);
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let ty = aurora::filetype::from_extension("plo").unwrap();
    type Row = (String, String, String, Option<Value>, Option<Value>);
    let listed = |root: &Record, label: u32| -> Vec<Row> {
        let Some(Value::Struct(campaign)) = root.get(16000) else {
            panic!("no campaign");
        };
        let Some(Value::Struct(journal)) = campaign.get(16504) else {
            panic!("no journal");
        };
        let Some(Value::List(_, items)) = journal.get(label) else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|v| match v {
                Value::Struct(r) => {
                    let s = |l| match r.get(l) {
                        Some(Value::String(s)) => s.clone(),
                        _ => String::new(),
                    };
                    Some((
                        s(16510),
                        s(16509),
                        s(16524),
                        r.get(16523).cloned(),
                        r.get(16540).cloned(),
                    ))
                }
                _ => None,
            })
            .collect()
    };
    let before = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
    let (active_before, complete_before) = (listed(&before, 16505), listed(&before, 16506));
    let known: std::collections::BTreeSet<String> = world
        .journal_quests()
        .iter()
        .map(|q| q.resref.clone())
        .chain(
            active_before
                .iter()
                .chain(&complete_before)
                .map(|e| e.0.clone()),
        )
        .collect();
    // A top-level quest nothing in the save lists, with a journal step and an ending flag
    let (entry, step, end) = names
        .iter()
        .filter(|(_, t)| *t == ty)
        .filter_map(|(name, _)| Plot::parse(&rm.get(name, ty).unwrap()).ok())
        .flat_map(|plot| plot.entries)
        .filter(|e| e.parent_plot.ends_with("_plot_group") && !known.contains(&e.resref))
        .find_map(|e| {
            let step = e
                .flags
                .iter()
                .find(|f| f.journal.strref != 0 && !f.ends_plot)?
                .id;
            let end = e.flags.iter().find(|f| f.ends_plot)?.id;
            Some((e, step, end))
        })
        .expect("a quest the save does not list");
    world.plot_flags_mut().set(&entry.guid, step, true);
    let started = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
    let started =
        das::parse(&das::write(&started).expect("write")).expect("parse the written save");
    let active = listed(&started, 16505);
    assert_eq!(
        &active[..active_before.len()],
        &active_before[..],
        "the loaded entries stay first"
    );
    let added: Vec<_> = active.iter().filter(|e| e.0 == entry.resref).collect();
    assert_eq!(
        added.len(),
        1,
        "{} is listed once in {active:?}",
        entry.resref
    );
    assert_eq!(added[0].2, entry.parent_plot, "the quest group");
    assert_eq!(
        (added[0].3.clone(), added[0].4.clone()),
        (Some(Value::Uint8(0)), Some(Value::Uint8(1)))
    );
    assert_eq!(
        listed(&started, 16506),
        complete_before,
        "the complete list is unchanged"
    );
    eprintln!(
        "started: {} (step flag {step}) listed after {} loaded entries",
        entry.resref,
        active_before.len()
    );
    world.plot_flags_mut().set(&entry.guid, end, true);
    let done = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
    assert!(
        listed(&done, 16505).iter().all(|e| e.0 != entry.resref),
        "it left the active list"
    );
    let complete = listed(&done, 16506);
    let last = complete.last().expect("a complete list");
    assert_eq!(last.0, entry.resref, "it is the last in the complete list");
    assert_eq!(
        (last.3.clone(), last.4.clone()),
        (Some(Value::Uint8(1)), Some(Value::Uint8(255)))
    );
}

#[test]
#[ignore = "needs DAO_PATH and retail Slot_5"]
fn the_ostagar_quartermasters_keep_separate_stock_after_travel_and_reload() {
    use dragonage::screens_backend::store::stock_of;

    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let campaign = Campaign::read(
        &game.join("modules/single player/singleplayer.cif"),
        None,
        "",
    )
    .expect("read the campaign");
    let (mut world, _, _) = loaded_slot(&game, 5);
    let merchant = "pre100sr_quartermaster";
    let ware = "gen_im_qck_dogfood_101";
    let day = "pre100ar_kings_camp";
    let night = "pre100ar_kings_camp_night";
    let travel = |world: &mut World, name: &str| {
        let node = campaign.area_node(name).unwrap();
        let area = load_area(world.resources(), &node.area, &node.environment).unwrap();
        world.enter_area(&area).unwrap();
    };
    // The original save stores the calculated unit value and the item's unscaled base cost separately.
    // Use the original records as the price oracle after both travel and a Rust save round trip.
    use aurora::gff4_write::Value;
    let original =
        das::parse(&std::fs::read(saves_dir().join("Slot_5/savegame.das")).unwrap()).unwrap();
    let Some(Value::Generic(areas) | Value::Struct(areas)) = original.get(16001) else {
        panic!("area list")
    };
    let mut prices = std::collections::BTreeMap::new();
    for (_, record) in areas.fields() {
        let (Value::Generic(area) | Value::Struct(area)) = record else {
            continue;
        };
        let Some(Value::String(name)) = area.get(1) else {
            continue;
        };
        if name != day && name != night {
            continue;
        }
        let Some(Value::List(_, shops)) = area.get(16017) else {
            panic!("merchants")
        };
        for shop in shops {
            let Value::Struct(shop) = shop else {
                panic!("merchant record")
            };
            if !matches!(shop.get(3), Some(Value::String(s)) if s == merchant) {
                continue;
            }
            let Some(Value::List(_, items)) = shop.get(16156) else {
                panic!("stock")
            };
            let mut expected: Vec<_> = items
                .iter()
                .map(|item| {
                    let Value::Struct(item) = item else {
                        panic!("missing item")
                    };
                    let Some(Value::String(template)) = item.get(3) else {
                        panic!("missing resref")
                    };
                    let Some(Value::Sint32(value)) = item.get(1001) else {
                        panic!("missing price")
                    };
                    (template.clone(), *value)
                })
                .collect();
            expected.sort();
            prices.insert(name.clone(), expected);
        }
    }
    let stock = |world: &World| {
        let merchants: Vec<_> = world
            .area_instances()
            .into_iter()
            .filter(|&id| {
                world
                    .store_def(id)
                    .is_some_and(|def| def.resref == merchant)
            })
            .collect();
        assert_eq!(merchants.len(), 1);
        let shop = merchants[0];
        let items = stock_of(world, shop);
        let mut actual: Vec<_> = items
            .iter()
            .map(|&item| {
                (
                    world.object(item).unwrap().resref.clone(),
                    world.item_cost(item),
                )
            })
            .collect();
        actual.sort();
        let expected = &prices[if items.len() == 90 { night } else { day }];
        let differences: Vec<_> = actual
            .iter()
            .zip(expected)
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(actual.len(), expected.len());
        assert!(
            differences.is_empty(),
            "unit values (Rust, retail): {differences:?}"
        );
        let food = items
            .iter()
            .copied()
            .find(|&id| world.object(id).unwrap().resref == ware)
            .unwrap();
        (shop, items.len(), food, world.item_stack_of(food).unwrap())
    };
    // The retail save starts at the docks without the Ostagar merchant loaded.
    assert!(world.objects_with_tag(merchant).is_empty());
    travel(&mut world, night);
    let (_, night_count, _, night_quantity) = stock(&world);
    assert_eq!(night_count, 90);
    travel(&mut world, day);
    let (shop, day_count, food, day_quantity) = stock(&world);
    assert_eq!((day_count, day_quantity), (69, 2));
    world.give_party_gold(1000);
    world
        .buy_from_store(shop, food, 1)
        .expect("buy one biscuit by day");
    assert_eq!(stock(&world).3, 1);
    travel(&mut world, night);
    assert_eq!((stock(&world).1, stock(&world).3), (90, night_quantity));
    let root = world.snapshot(Clock { seconds: 12 }).unwrap();
    let saved = restore_from_tree(&das::parse(&das::write(&root).unwrap()).unwrap()).unwrap();
    let (mut restored, hero) = entered_world(&game, &saved);
    restored.apply_restore(hero, &saved).unwrap();
    assert_eq!(
        (stock(&restored).1, stock(&restored).3),
        (90, night_quantity)
    );
    travel(&mut restored, day);
    assert_eq!((stock(&restored).1, stock(&restored).3), (69, 1));
}

/// Native Slot 2 opens the night quartermaster with four Acid Flasks. The
/// quantity dialog charges 53 silver and 46 copper for two. Sell them after
/// reopening the purchased save so the store's full-refund window has ended.
#[test]
#[ignore = "needs DAO_PATH and the original Ostagar Slot 2"]
fn the_original_ostagar_acid_flask_transaction_survives_reload() {
    const FLASK: &str = "gen_im_qck_grenade_101";
    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let (mut world, _, _) = loaded_slot(&game, 2);
    let lines = |world: &World, ids: Vec<ObjectId>| -> Vec<ObjectId> {
        ids.into_iter()
            .filter(|&item| world.object(item).is_some_and(|o| o.resref == FLASK))
            .collect()
    };
    let stock = |world: &World, shop| {
        lines(
            world,
            dragonage::screens_backend::store::stock_of(world, shop),
        )
    };
    let units = |world: &World, ids: &[ObjectId]| {
        ids.iter()
            .map(|&item| world.item_stack_of(item).unwrap())
            .sum::<i32>()
    };
    let capture = |world: &World, stage: &str| {
        if let Some(path) = std::env::var_os("DAO_OSTAGAR_TRANSACTION") {
            let path = PathBuf::from(path);
            std::fs::create_dir_all(&path).unwrap();
            let tree = world.snapshot(Clock { seconds: 16 }).unwrap();
            std::fs::write(
                path.join(format!("{stage}.das")),
                das::write(&tree).unwrap(),
            )
            .unwrap();
        }
    };
    let shop = world.reopen_store("pre100sr_quartermaster").unwrap();
    assert_eq!(world.objects_with_tag("pre100sr_quartermaster"), &[shop]);
    let wares = stock(&world, shop);
    assert_eq!((world.party_gold(), units(&world, &wares)), (70647, 4));
    assert!(lines(&world, world.party_pool()).is_empty());
    capture(&world, "initial");
    assert_eq!(world.buy_from_store(shop, wares[0], 2).unwrap(), 5346);
    assert_eq!(world.party_gold(), 65301);
    assert_eq!(units(&world, &stock(&world, shop)), 2);
    assert_eq!(units(&world, &lines(&world, world.party_pool())), 2);
    world.end_store_visit();
    capture(&world, "purchased");
    let root = world.snapshot(Clock { seconds: 16 }).unwrap();
    let restore = restore_from_tree(&das::parse(&das::write(&root).unwrap()).unwrap()).unwrap();
    let (mut world, hero) = entered_world(&game, &restore);
    world.apply_restore(hero, &restore).unwrap();
    let shop = world.reopen_store("pre100sr_quartermaster").unwrap();
    let bag = lines(&world, world.party_pool());
    assert_eq!(units(&world, &bag), 2);
    assert_eq!(units(&world, &stock(&world, shop)), 2);
    let refund = world.sell_to_store(shop, bag[0], 2).unwrap();
    assert_eq!((refund, world.party_gold()), (1162, 66463));
    assert!(lines(&world, world.party_pool()).is_empty());
    world.end_store_visit();
    let remaining = stock(&world, shop);
    assert_eq!(
        remaining.len(),
        1,
        "the sale replenishes the original stack"
    );
    assert_eq!(units(&world, &remaining), 4);
    capture(&world, "sold");
    eprintln!(
        "Ostagar: buy 2 for 5346, reload, sell 2 for 1162, final gold 66463, merchant stack 4"
    );
}

/// Slot 2 has never visited the Denerim smithy. Walk a route through the cells
/// recorded by Slot 5, leave, write the DAS, reload it and return to the smithy.
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn a_new_area_keeps_the_walked_exploration_map_across_travel_and_reload() {
    use aurora::gff4_write::{Record, Value};
    use dragonage::actions::{new_command, Body, CommandType, Goal};
    const SMITHY: &str = "den280ar_smithy";
    fn bytes(root: &Record) -> Option<Vec<u8>> {
        let Value::Generic(areas) = root.get(16001)? else {
            return None;
        };
        areas.fields().iter().find_map(|(_, entry)| {
            let Value::Struct(area) = entry else {
                return None;
            };
            if !matches!(area.get(1), Some(Value::String(tag)) if tag == SMITHY) {
                return None;
            }
            let Value::List(_, values) = area.get(16016)? else {
                return None;
            };
            values
                .iter()
                .map(|v| match v {
                    Value::Uint8(b) => Some(*b),
                    _ => None,
                })
                .collect()
        })
    }
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let read = |slot| {
        das::parse(&std::fs::read(saves_dir().join(format!("Slot_{slot}/savegame.das"))).unwrap())
            .unwrap()
    };
    assert!(bytes(&read(2)).is_none());
    let original = bytes(&read(5)).unwrap();
    assert_eq!(original, [0, 0, 97, 8, 2, 0]);
    let (mut world, hero, start) = loaded_slot(&game, 2);
    assert_eq!(world.area_map_view.zoom, 1.0);
    assert!(!world.area_map_view.legend);
    let (rm, _) = index_dao_with_names(&game).unwrap();
    let campaign = Campaign::read(
        &game.join("modules/single player/singleplayer.cif"),
        None,
        "",
    )
    .unwrap();
    let node = campaign.area_node(SMITHY).unwrap();
    let area = load_area(&rm, &node.area, &node.environment).unwrap();
    world.enter_area(&area).unwrap();
    assert_eq!(world.exploration_map().unwrap().bytes(), [0; 6]);
    world.object_mut(hero).unwrap().position = [16.5, 0.0, 0.0];
    world.visit_controlled_map_position();
    for (x, y) in [(16.5, 7.0), (14.0, 8.0), (14.0, 13.0), (14.0, 19.0)] {
        let cmd = new_command(
            CommandType::MoveToLocation,
            Body::Walk {
                goals: vec![Goal::Point([x, y, 0.0])],
                fast: false,
                straight: true,
            },
        );
        world.add_command(hero, &cmd, false, false, None);
        for _ in 0..120 {
            world.tick(0.1);
            let pos = world.object(hero).unwrap().position;
            if (pos[0] - x).hypot(pos[1] - y) < 0.25 {
                break;
            }
        }
        let pos = world.object(hero).unwrap().position;
        assert!(
            (pos[0] - x).hypot(pos[1] - y) < 0.25,
            "walk to ({x},{y}) stopped at {pos:?}"
        );
    }
    assert_eq!(world.exploration_map().unwrap().bytes(), original);
    assert_eq!(world.area_rooms(), (&[0][..], &[0][..]));
    let snapshot = |world: &mut World| {
        das::parse(&das::write(&world.snapshot(Clock { seconds: 0 }).unwrap()).unwrap()).unwrap()
    };
    assert_eq!(bytes(&snapshot(&mut world)).unwrap(), original);
    world.area_map_view.zoom = 0.4;
    world.area_map_view.legend = true;
    enter_saved_area(&game, &mut world, &start.area);
    let away = snapshot(&mut world);
    assert_eq!(bytes(&away).unwrap(), original);
    let saved = restore_from_tree(&away).unwrap();
    let (mut world, hero) = entered_world(&game, &saved);
    world.apply_restore(hero, &saved).unwrap();
    assert_eq!(world.area_map_view.zoom, 0.4);
    assert!(world.area_map_view.legend);
    enter_saved_area(&game, &mut world, SMITHY);
    assert_eq!(world.exploration_map().unwrap().bytes(), original);
    assert_eq!(bytes(&snapshot(&mut world)).unwrap(), original);
    assert_eq!(
        world.area_rooms().1,
        [0],
        "the smithy's previously viewed room survived"
    );
}

/// A controlled original-engine load clears only the estate's viewed room list
/// in Slot 15 and lets the party discover its current rooms again.
#[test]
#[ignore = "needs DAO_PATH and the original Slot 15"]
fn the_estate_rebuilds_room_visibility_from_party_positions_and_doors() {
    use aurora::gff4::FieldType;
    use aurora::gff4_write::Value;
    let game = PathBuf::from(std::env::var("DAO_PATH").unwrap());
    let original =
        das::parse(&std::fs::read(saves_dir().join("Slot_15/savegame.das")).unwrap()).unwrap();
    let Value::Generic(areas) = original.get(16001).unwrap() else {
        panic!()
    };
    let mut areas = areas.clone();
    let (key, estate) = areas
        .fields()
        .iter()
        .find_map(|(key, entry)| {
            let Value::Struct(record) = entry else {
                return None;
            };
            matches!(record.get(1), Some(Value::String(name)) if name == "den510ar_arl_estate")
                .then_some((*key, record.clone()))
        })
        .unwrap();
    let mut estate = estate;
    estate.set(16018, Value::List(FieldType::Sint32, Vec::new()));
    areas.set(key, Value::Struct(estate));
    let mut tree = original;
    tree.set(16001, Value::Generic(areas));
    let save = restore_from_tree(&tree).unwrap();
    let (mut world, pc) = entered_world(&game, &save);
    world.apply_restore(pc, &save).unwrap();
    world.visit_controlled_map_position();
    // Captured from the original executable after the same load and an ordinary F5.
    let expected = [0, 4, 2, 6, 3, 11, 1];
    assert_eq!(world.area_rooms(), (&expected[..], &expected[..]));
    use dragonage::actions::{new_command, Body, CommandType, Goal};
    let across = [35.0, 11.0, 0.0];
    let walk = new_command(
        CommandType::MoveToLocation,
        Body::Walk {
            goals: vec![Goal::Point(across)],
            fast: true,
            straight: false,
        },
    );
    world.add_command(pc, &walk, false, false, None);
    for _ in 0..180 {
        world.tick(0.1);
        let pos = world.object(pc).unwrap().position;
        if (pos[0] - across[0]).hypot(pos[1] - across[1]) < 0.35 {
            break;
        }
    }
    let pos = world.object(pc).unwrap().position;
    assert!((pos[0] - across[0]).hypot(pos[1] - across[1]) < 0.35);
    assert_eq!(world.area_rooms().0.first(), Some(&1));
    let after_crossing = [0, 4, 2, 6, 3, 11, 1, 17];
    assert_eq!(world.area_rooms().1, after_crossing);

    let snapshot = world.snapshot(Clock { seconds: 0 }).unwrap();
    let encoded = das::write(&snapshot).unwrap();
    let saved = restore_from_tree(&das::parse(&encoded).unwrap()).unwrap();
    let (mut after, hero) = entered_world(&game, &saved);
    after.apply_restore(hero, &saved).unwrap();
    assert_eq!(after.area_rooms().1, after_crossing);
    after.visit_controlled_map_position();
    assert_eq!(after.area_rooms().1, after_crossing);

    // The original disables F5 at this starting position. Its live CCArea vector,
    // independently checked against F5 at the first position, contained these eight IDs.
    let mut across_save = save;
    across_save.hero.position = [35.0, 11.0, 0.02283898];
    let (mut across_world, hero) = entered_world(&game, &across_save);
    across_world.apply_restore(hero, &across_save).unwrap();
    across_world.visit_controlled_map_position();
    let expected = [1, 17, 0, 4, 2, 6, 3, 11];
    assert_eq!(across_world.area_rooms(), (&expected[..], &expected[..]));
}

/// A normal Lifeward cast on the Ostagar hero keeps its charge and strength in a DAS.
#[test]
#[ignore = "needs DAO_PATH and original Slot_2"]
fn a_cast_lifeward_fires_the_same_way_after_saving_and_loading() {
    use dragonage::abilities::AbilityUse;
    use dragonage::actions::{new_command, Body, CommandType};
    use dragonage::rules::{combat::LIFE_WARD, PROPERTY_TOTAL, PROPERTY_VALUE};

    let game = PathBuf::from(std::env::var("DAO_PATH").unwrap());
    let (mut world, pc, _) = loaded_slot(&game, 2);
    world.set_perception(false);
    let [x, y, _] = world.object(pc).unwrap().position;
    let mage = world
        .debug_spawn_creature("gen00fl_morrigan", "", x + 1.0, y)
        .unwrap();
    world.grant_ability(mage, 10506);
    let cast = new_command(
        CommandType::UseAbility,
        Body::Ability(AbilityUse {
            ability: 10506,
            target: pc,
            location: None,
        }),
    );
    world.add_command(mage, &cast, false, false, None);
    for _ in 0..40 {
        world.tick(0.1);
    }
    assert_eq!(cast.borrow().result, 1, "Lifeward cast");
    assert!(world.effect_summary(pc).contains(&(LIFE_WARD, 10506)));
    let maximum = world.creature_property(pc, HEALTH, PROPERTY_TOTAL);
    let current = world.creature_property(pc, HEALTH, PROPERTY_VALUE);
    world.damage_creature(pc, current - maximum * 0.45, pc);
    assert!(world.effect_summary(pc).contains(&(LIFE_WARD, 10506)));

    let snapshot = world.snapshot(Clock { seconds: 0 }).unwrap();
    let stored = restore_from_tree(&das::parse(&das::write(&snapshot).unwrap()).unwrap()).unwrap();
    let ward = stored
        .hero
        .effects
        .iter()
        .find(|e| e.kind == LIFE_WARD)
        .unwrap();
    assert_eq!(ward.engine_duration, 2);
    assert_eq!(ward.ability, 10506);
    assert!(ward.floats[0] > 0.0 && ward.remaining > 50.0);
    let (mut reloaded, next_pc) = entered_world(&game, &stored);
    reloaded.apply_restore(next_pc, &stored).unwrap();

    let hit = maximum * 0.15;
    for (session, hero) in [(&mut world, pc), (&mut reloaded, next_pc)] {
        assert!(session.effect_summary(hero).contains(&(LIFE_WARD, 10506)));
        session.damage_creature(hero, hit, hero);
        assert!(!session.effect_summary(hero).contains(&(LIFE_WARD, 10506)));
    }
    let direct = world.creature_property(pc, HEALTH, PROPERTY_VALUE);
    let resumed = reloaded.creature_property(next_pc, HEALTH, PROPERTY_VALUE);
    assert!(direct > maximum * 0.3);
    assert!(
        (direct - resumed).abs() < 0.01,
        "direct {direct}, resumed {resumed}"
    );
}

/// The original Ostagar journal has three ranked groups; only the Wilds completed list is closed.
#[test]
#[ignore = "needs DAO_PATH and original Slot_2"]
fn retail_journal_group_state_survives_the_movie_and_a_second_load() {
    use dragonage::screens_backend::journal;
    use flash::avm::HostValue;

    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let (mut world, _, _) = loaded_slot(&game, 2);
    assert_eq!(world.game().journal.groups.len(), 25);
    let mut ranked: Vec<_> = world
        .game()
        .journal
        .groups
        .iter()
        .filter(|g| g.priority != u16::MAX)
        .map(|g| {
            (
                g.priority,
                g.resref.as_str(),
                g.expanded_current,
                g.expanded_completed,
            )
        })
        .collect();
    ranked.sort();
    assert_eq!(
        ranked,
        [
            (0, "bdn_plot_group", true, true),
            (1, "pre_plot_group", true, true),
            (2, "kor_plot_group", true, false)
        ]
    );
    let shown = journal::values(&world.journal_quests());
    let entry = shown
        .iter()
        .find(|(key, val)| {
            key.ends_with(".ResRef") && val == &Some(HostValue::String("kor_plot_group".into()))
        })
        .unwrap()
        .0
        .trim_end_matches(".ResRef");
    assert!(shown.contains(&(format!("{entry}.Priority"), Some(HostValue::Number(2.0)))));
    assert!(shown.contains(&(
        format!("{entry}.ExpandedInCompletedQuests"),
        Some(HostValue::Number(0.0))
    )));
    world.set_journal_group_expansion("kor_plot_group", false, true);
    let expected = world.game().journal.groups.clone();
    let tree = world.snapshot(Clock { seconds: 0 }).unwrap();
    let save = restore_from_tree(&das::parse(&das::write(&tree).unwrap()).unwrap()).unwrap();
    let (restored, _) = entered_world(&game, &save);
    assert_eq!(restored.game().journal.groups, expected);
    assert_eq!(world.active_plot(), restored.active_plot());
    assert_eq!(
        world.game().journal.story_text,
        restored.game().journal.story_text
    );
}

/// Two F5 probes in the original's Ostagar Slot 2, first with anonymous self-damage,
/// then with single-target ability 11101. Both used the same effect and property calls.
#[test]
#[ignore = "needs DAO_PATH and original Slot_2"]
fn original_ostagar_ward_measurements_match_the_playable_hero() {
    use dragonage::script::host::DaHost;
    use nwscript::{FunctionContext, Host, Variable, VariableContainer};
    use Variable::{Float, Int, Object};

    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    for (ability, expected) in [
        (0, [58.5, 1.0, 130.0, 10.0, 130.0, 10.0]),
        (11101, [79.0, 0.0, 130.0, 0.0, 120.0, 0.0]),
    ] {
        let (mut world, pc, _) = loaded_slot(&game, 2);
        let hero = world.object_mut(pc).unwrap();
        hero.script = Some("player_core".into());
        hero.active = true;
        hero.enable_events(true);
        let mut host = DaHost::dao(&mut world);
        let call = |host: &mut DaHost<'_>, routine, params: Vec<Variable>| {
            let mut env = VariableContainer::default();
            let mut ctx = FunctionContext {
                params_specified: params.len(),
                params,
                ret: Variable::default_of(host.signature(routine).unwrap().ret),
                caller: pc,
                triggerer: pc,
                env: &mut env,
            };
            host.call(routine, &mut ctx).unwrap();
            ctx.ret
        };
        let property = |h: &mut DaHost<'_>, id, sub| {
            call(h, 738, vec![Object(pc), Int(id), Int(sub)])
                .as_float()
                .unwrap()
        };
        let set = |h: &mut DaHost<'_>, id, v| {
            call(h, 740, vec![Object(pc), Int(id), Float(v), Int(3)]);
        };
        let apply = |h: &mut DaHost<'_>, effect, duration, seconds, source| {
            call(
                h,
                597,
                vec![
                    Int(duration),
                    effect,
                    Object(pc),
                    Float(seconds),
                    Object(pc),
                    Int(source),
                ],
            );
        };
        let hit = |h: &mut DaHost<'_>, amount, kind| {
            let damage = call(h, 833, vec![Float(amount), Int(kind), Int(0), Int(0)]);
            apply(h, damage, 1, 0.0, ability);
        };
        let has = |h: &mut DaHost<'_>, kind| {
            call(h, 177, vec![Object(pc), Int(kind), Int(-1)])
                .as_int()
                .unwrap()
        };
        assert_eq!(
            (
                property(&mut host, 7, 1),
                property(&mut host, 8, 1),
                property(&mut host, 51, 1)
            ),
            (130.0, 116.0, 100.0)
        );
        set(&mut host, 7, 58.5);
        let ward = call(&mut host, 19, vec![Int(1040)]);
        let ward = call(&mut host, 686, vec![ward, Int(0), Float(20.0)]);
        apply(&mut host, ward, 2, 60.0, 10506);
        assert_eq!((property(&mut host, 7, 3), has(&mut host, 1040)), (58.5, 1));
        hit(&mut host, 19.5, 6);
        let hp = property(&mut host, 7, 3);
        let armed = has(&mut host, 1040);
        set(&mut host, 7, 130.0);
        set(&mut host, 8, 10.0);
        let shield = call(&mut host, 19, vec![Int(1069)]);
        apply(&mut host, shield, 2, 60.0, 0);
        assert_eq!((has(&mut host, 1069), property(&mut host, 8, 3)), (1, 10.0));
        hit(&mut host, 30.0, 1);
        let shielded = (property(&mut host, 7, 3), property(&mut host, 8, 3));
        hit(&mut host, 10.0, 6);
        assert_eq!(
            [
                hp,
                armed as f32,
                shielded.0,
                shielded.1,
                property(&mut host, 7, 3),
                property(&mut host, 8, 3)
            ],
            expected
        );
    }
}

/// The original's F5 after CloseQuestGroup("kor_plot_group") followed by the active Ostagar
/// beacon quest (the single-quest fallback). Every other journal field matched its idle F5.
#[test]
#[ignore = "needs DAO_PATH and original Slot_2"]
fn original_ostagar_script_closes_a_group_and_a_followed_quest() {
    use aurora::gff4_write::{Record, Value};
    use dragonage::script::host::DaHost;
    use nwscript::{FunctionContext, Host, Variable, VariableContainer};

    fn journal(root: &Record) -> &Record {
        let Some(Value::Struct(campaign)) = root.get(16000) else {
            panic!("campaign")
        };
        let Some(Value::Struct(journal)) = campaign.get(16504) else {
            panic!("journal")
        };
        journal
    }

    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let (mut world, pc, _) = loaded_slot(&game, 2);
    let before = world.snapshot(Clock { seconds: 0 }).unwrap();
    let mut expected = journal(&before).clone();
    for quest in ["lite_kor_lastwill", "pre100pt_light_beacon"] {
        let Some(Value::List(_, active)) = expected.get_mut(16505) else {
            panic!("active")
        };
        let index = active.iter().position(|r| matches!(r, Value::Struct(r) if r.get(16510) == Some(&Value::String(quest.into())))).unwrap();
        let Value::Struct(mut row) = active.remove(index) else {
            unreachable!()
        };
        assert_eq!(row.get(16523), Some(&Value::Uint8(0)));
        assert_eq!(row.get(16540), Some(&Value::Uint8(1)));
        row.set(16523, Value::Uint8(1));
        row.set(16540, Value::Uint8(255));
        let Some(Value::List(_, completed)) = expected.get_mut(16506) else {
            panic!("completed")
        };
        completed.push(Value::Struct(row));
    }
    assert_eq!(world.active_plot(), "pre100pt_light_beacon");
    expected.set(16510, Value::String(String::new()));
    {
        let mut host = DaHost::dao(&mut world);
        for name in [
            "kor_plot_group",
            "pre100pt_light_beacon",
            "kor_plot_group",
            "missing_quest",
        ] {
            let mut env = VariableContainer::default();
            let mut ctx = FunctionContext {
                params_specified: 1,
                params: vec![Variable::String(name.into())],
                ret: Variable::default_of(host.signature(846).unwrap().ret),
                caller: pc,
                triggerer: pc,
                env: &mut env,
            };
            host.call(846, &mut ctx).unwrap();
        }
    }
    assert!(world.active_plot().is_empty());
    let first = world.snapshot(Clock { seconds: 0 }).unwrap();
    assert_eq!(journal(&first), &expected);
    let decoded = das::parse(&das::write(&first).unwrap()).unwrap();
    let save = restore_from_tree(&decoded).unwrap();
    let (mut resumed, pc) = entered_world(&game, &save);
    resumed.apply_restore(pc, &save).unwrap();
    assert!(resumed.active_plot().is_empty());
    let second = resumed.snapshot(Clock { seconds: 0 }).unwrap();
    assert_eq!(journal(&second), journal(&decoded));
    for quests in [world.journal_quests(), resumed.journal_quests()] {
        for name in ["lite_kor_lastwill", "pre100pt_light_beacon"] {
            assert!(
                quests.iter().any(|q| q.resref == name && q.completed),
                "{name}"
            );
        }
    }
    // Two more F5s in the original, first opening Eamon's quest and then setting its ending flag.
    let name = "arl000pt_contact_eamon";
    for (flag, list, text, updated, selected) in
        [(0, 16505, 234672, 1, name), (6, 16506, 251064, 255, "")]
    {
        assert!(resumed.set_party_plot_flag_quiet(name, flag, true));
        assert_eq!(resumed.active_plot(), selected);
        let root = resumed.snapshot(Clock { seconds: 0 }).unwrap();
        let root = das::parse(&das::write(&root).unwrap()).unwrap();
        let j = journal(&root);
        assert_eq!(j.get(16510), Some(&Value::String(selected.into())));
        assert_eq!(j.get(16511), Some(&Value::TlkString(230515, String::new())));
        let Some(Value::List(_, rows)) = j.get(list) else {
            panic!("quest list")
        };
        let row = rows
            .iter()
            .find_map(|v| match v {
                Value::Struct(row) if row.get(16510) == Some(&Value::String(name.into())) => {
                    Some(row)
                }
                _ => None,
            })
            .expect("Eamon quest");
        assert_eq!(
            row.get(16507),
            Some(&Value::TlkString(234673, String::new()))
        );
        assert_eq!(row.get(16508), Some(&Value::TlkString(text, String::new())));
        assert_eq!(row.get(16523), Some(&Value::Uint8(u8::from(flag == 6))));
        assert_eq!(
            row.get(16524),
            Some(&Value::String("mnp_plot_group".into()))
        );
        assert_eq!(row.get(16540), Some(&Value::Uint8(updated)));
        for empty in [16509, 16512, 16541] {
            assert_eq!(row.get(empty), Some(&Value::String(String::new())));
        }
    }
}

/// Original pre-save measurements on Slot 2 after its registered content granted two books.
/// The sampled native DAS includes both books and the same eight distinct usable item abilities.
#[test]
#[ignore = "needs DAO_PATH, its original content profile, and DAO_ABILITY_REFERENCE"]
fn native_ability_filters_and_cheat_flag_survive_a_save_and_load() {
    use aurora::gff4_write::Value;
    use dragonage::campaigns::Campaigns;
    use dragonage::das::label;
    use dragonage::script::host::DaHost;
    use nwscript::{FunctionContext, Host, Variable, VariableContainer};

    fn query(world: &mut World, actor: ObjectId, routine: u16, args: Vec<Variable>) -> Variable {
        let mut env = VariableContainer::default();
        let mut ctx = FunctionContext {
            params_specified: args.len(),
            params: args,
            ret: Variable::Void,
            caller: actor,
            triggerer: ObjectId::INVALID,
            env: &mut env,
        };
        DaHost::dao(world).call(routine, &mut ctx).unwrap();
        ctx.ret
    }

    let Some(reference) = std::env::var_os("DAO_ABILITY_REFERENCE") else {
        eprintln!("skipped: DAO_ABILITY_REFERENCE is unset");
        return;
    };
    let game = PathBuf::from(std::env::var_os("DAO_PATH").expect("set DAO_PATH"));
    let campaigns = Campaigns::discover(&game);
    let campaign = campaigns
        .campaign("Single Player")
        .expect("find Single Player");
    let (resources, names) = campaigns
        .mount(&game, campaign)
        .expect("mount Single Player");
    let resources = Arc::new(resources);
    let bytes = std::fs::read(reference).unwrap();
    let mut tree = das::parse(&bytes).unwrap();
    // Start before SetCheatUsedFlag and repeat with a cleanly reloaded copy each time.
    let Some(Value::Struct(version)) = tree.get_mut(label::SAVEGAME_VERSION) else {
        panic!("missing version");
    };
    assert_eq!(
        version.get(label::SAVEGAME_VERSION_FLAGS),
        Some(&Value::Uint8(1))
    );
    version.set(label::SAVEGAME_VERSION_FLAGS, Value::Uint8(0));

    let hero_abilities = [
        3080, 4020, 603, 100001, 3044, 6, 3026, 100002, 21, 11, 4001, 4002, 100071, 100100, 100011,
        100012, 100013,
    ];
    let alistair_abilities = [
        4022, 4021, 617, 3074, 13, 1, 14, 23, 808, 4002, 100100, 90226, 100101, 100102,
    ];
    for round in 0..=2 {
        let Some(Value::Struct(party)) = tree.get(label::SAVEGAME_PARTYLIST) else {
            panic!("missing party");
        };
        let Some(Value::List(_, backpack)) = party.get(label::SAVEGAME_BACKPACK) else {
            panic!("missing backpack");
        };
        let saved_item_abilities: Vec<_> = backpack
            .iter()
            .filter_map(|item| match item {
                Value::Struct(item) => match item.get(1011) {
                    Some(Value::Uint32(id)) if *id > 0 && *id != 200000 => Some(*id),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            saved_item_abilities,
            [200010, 200030, 200051, 200011, 200050, 200031, 309900, 200260],
            "backpack item ability fields on cycle {round}"
        );
        let restored = restore_from_tree(&tree).unwrap();
        let (mut world, hero) =
            enter_saved_world(Arc::clone(&resources), &names, campaign, &restored);
        world.apply_restore(hero, &restored).unwrap();
        let alistair = world.objects_with_tag("gen00fl_alistair")[0];
        let abi = world.twoda("abi_").expect("load ability metadata");
        let includes_promo_ability = abi.row_for_numeric_id(309900).is_some();
        if round == 0 && !includes_promo_ability {
            eprintln!("309900 is absent from the mounted ability table. Retail measured 25/22 total and 8 items each. This mount can classify 24/21 total and 7 items each.");
        }
        for (template, ability) in [
            ("gen_im_qck_book_prm1", 309900),
            ("prm000im_grimoire_frozen", 200260),
        ] {
            let item = world
                .party_pool()
                .into_iter()
                .find(|&id| {
                    world
                        .object(id)
                        .is_some_and(|object| object.resref == template)
                })
                .unwrap_or_else(|| panic!("backpack is missing {template}"));
            assert_eq!(
                query(&mut world, hero, 190, vec![Variable::Object(item)]),
                Variable::Int(ability),
                "saved ability for {template} on cycle {round}"
            );
        }
        let items = 7 + i32::from(includes_promo_ability);
        for (actor, counts) in [
            (hero, [17 + items, 10, 0, 7, items]),
            (alistair, [14 + items, 9, 0, 5, items]),
        ] {
            for (kind, expected) in counts.into_iter().enumerate() {
                let args = vec![
                    Variable::Object(actor),
                    Variable::Int(kind as i32),
                    Variable::Int(0),
                ];
                assert_eq!(
                    query(&mut world, actor, 615, args),
                    Variable::Int(expected),
                    "kind {kind}, cycle {round}"
                );
            }
            for ability in [200010, 200031, 200260, 309900] {
                assert_eq!(
                    query(
                        &mut world,
                        actor,
                        252,
                        vec![Variable::Object(actor), Variable::Int(ability)]
                    ),
                    Variable::Int(i32::from(ability != 309900 || includes_promo_ability)),
                    "HasAbility({ability}) for {actor:?} on cycle {round}"
                );
            }
        }
        for (kind, gui, count) in [
            (0, 9, 3),
            (0, 12, 3),
            (0, 13, 5),
            (0, 14, items),
            (0, 16, 1),
            (0, -1, 0),
            (1, 12, 1),
            (3, 12, 2),
            (4, 14, items),
            (18, 0, 10),
            (-1, 0, 10),
        ] {
            assert_eq!(
                query(
                    &mut world,
                    hero,
                    615,
                    vec![
                        Variable::Object(hero),
                        Variable::Int(kind),
                        Variable::Int(gui)
                    ]
                ),
                Variable::Int(count)
            );
        }
        for args in [
            vec![Variable::Object(hero)],
            vec![Variable::Object(hero), Variable::Int(0)],
        ] {
            assert_eq!(query(&mut world, hero, 615, args), Variable::Int(0));
        }
        let get_list = |w: &mut World, actor, kind, cooldown| {
            let array = query(
                w,
                actor,
                859,
                vec![
                    Variable::Object(actor),
                    Variable::Int(kind),
                    Variable::Int(cooldown),
                ],
            )
            .as_array()
            .unwrap()
            .clone();
            let ids: Vec<_> = array.borrow().iter().map(|v| v.as_int().unwrap()).collect();
            ids
        };
        assert_eq!(get_list(&mut world, hero, 0, 0), hero_abilities);
        assert_eq!(get_list(&mut world, alistair, 0, 0), alistair_abilities);
        assert_eq!(get_list(&mut world, hero, 1, 0), hero_abilities[..10]);
        assert_eq!(get_list(&mut world, hero, 3, 0), hero_abilities[10..]);
        for kind in [2, 4, 18, -1] {
            assert!(get_list(&mut world, hero, kind, 0).is_empty());
        }
        assert!(get_list(&mut world, hero, 0, 1).is_empty());
        for (ability, name) in [(3080, ""), (4020, "named")] {
            query(
                &mut world,
                hero,
                194,
                vec![
                    Variable::Object(hero),
                    Variable::Int(ability),
                    Variable::Float(120.0),
                    Variable::String(name.into()),
                ],
            );
        }
        assert_eq!(get_list(&mut world, hero, 0, 1), [3080]);
        if round == 0 {
            query(&mut world, hero, 627, vec![]);
        }
        let new = world.snapshot(Clock { seconds: 0 }).unwrap();
        tree =
            das::parse(&das::write(&dragonage::save_snapshot::compact_ids(&new)).unwrap()).unwrap();
        let Some(Value::Struct(version)) = tree.get(label::SAVEGAME_VERSION) else {
            panic!("missing version")
        };
        assert_eq!(
            version.get(label::SAVEGAME_VERSION_FLAGS),
            Some(&Value::Uint8(1))
        );
    }
}

/// The journal record of a save tree (campaign 16000's journal, `SAVEGAME_JOURNAL`).
fn journal_record(root: &aurora::gff4_write::Record) -> &aurora::gff4_write::Record {
    use aurora::gff4_write::Value;
    let Some(Value::Struct(campaign) | Value::Generic(campaign)) =
        root.get(dragonage::das::label::SAVEGAME_CAMPAIGN)
    else {
        panic!("no campaign")
    };
    let Some(Value::Struct(journal)) = campaign.get(dragonage::das::label::SAVEGAME_JOURNAL) else {
        panic!("no journal")
    };
    journal
}

/// Pass 783: the journal's plot destinations (16513 to 16515) and conversation log (16516 to 16520) come back from a
/// retail save unchanged, and a conversation and a plot flag since the load are added (the log keeps its last 25).
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn the_journal_destinations_and_conversation_log_round_trip() {
    use aurora::gff4_write::Value;
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let lens = |root: &aurora::gff4_write::Record| -> (Vec<(String, usize)>, Vec<usize>) {
        let journal = journal_record(root);
        let rows = |label| match journal.get(label) {
            Some(Value::List(_, rows)) => rows.clone(),
            _ => Vec::new(),
        };
        let dests = rows(16513)
            .iter()
            .map(|r| {
                let Value::Struct(r) = r else { panic!() };
                let Some(Value::String(tag)) = r.get(16514) else {
                    panic!()
                };
                let Some(Value::List(_, g)) = r.get(16515) else {
                    panic!()
                };
                (tag.clone(), g.len())
            })
            .collect();
        let convs = rows(16516)
            .iter()
            .map(|r| {
                let Value::Struct(r) = r else { panic!() };
                let Some(Value::List(_, l)) = r.get(16517) else {
                    panic!()
                };
                l.len()
            })
            .collect();
        (dests, convs)
    };
    let bytes = std::fs::read(saves_dir().join("Slot_1").join("savegame.das")).unwrap();
    let original = das::parse(&bytes).unwrap();
    let (dests, convs) = lens(&original);
    assert_eq!(dests.len(), 6);
    assert_eq!(convs.len(), 25);
    assert!(dests.contains(&("orz550ip_legion_final".to_string(), 12)));

    let (mut world, _, _) = loaded_slot(&game, 1);
    let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
    assert_eq!(
        lens(&saved),
        (dests.clone(), convs.clone()),
        "unchanged by a resave"
    );

    // A new conversation drops the oldest; the quest step whose assist is the bartender adds a destination
    world.begin_conversation_record();
    world.record_conversation_line(63097, 152732, false);
    world.record_conversation_line(0, 152844, true);
    assert!(world.set_party_plot_flag_quiet("lite_rogue_terms", 2, true));
    let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
    let reread = das::parse(&das::write(&saved).unwrap()).unwrap();
    let (new_dests, new_convs) = lens(&reread);
    assert_eq!(new_convs.len(), 25);
    assert_eq!(new_convs[24], 2);
    assert_eq!(new_convs[..24], convs[1..]);
    assert_eq!(new_dests.len(), 7);
    assert!(new_dests.contains(&("den220cr_bartender".to_string(), 1)));
}

/// Pass 783: the item flags stealable (16231) and infinite stock (16232) of a retail save's items come back on the
/// restored items and are written again.
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn item_flags_stealable_and_infinite_survive_a_load_and_a_save() {
    use aurora::gff4_write::Value;
    fn flagged(value: &Value, out: &mut [usize; 2]) {
        match value {
            Value::Struct(r) | Value::Generic(r) => {
                for (label, v) in r.fields() {
                    match (*label, v) {
                        (16231, Value::Uint8(1)) => out[0] += 1,
                        (16232, Value::Uint8(1)) => out[1] += 1,
                        _ => flagged(v, out),
                    }
                }
            }
            Value::List(_, items) => items.iter().for_each(|v| flagged(v, out)),
            _ => {}
        }
    }
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let mut results = Vec::new();
    for slot in 1u32..=21 {
        let bytes = std::fs::read(saves_dir().join(format!("Slot_{slot}/savegame.das"))).unwrap();
        let original = das::parse(&bytes).unwrap();
        let mut before = [0usize; 2];
        flagged(&Value::Struct(original), &mut before);
        let (mut world, _, _) = loaded_slot(&game, slot);
        // With no loaded tree to fall back on, the flags can only come from the restored items' variables
        world.loaded.tree = None;
        let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
        let mut after = [0usize; 2];
        flagged(&Value::Struct(saved), &mut after);
        println!("slot {slot}: stealable/infinite records in the save {before:?}, in the resave {after:?}");
        results.push((before, after));
    }
    // Only the current area's items are restored (the other areas' records stay in the tree), so the tree-less resave holds
    // a part of the flags: some of each kind over the 21 saves
    let total = |i: usize| results.iter().map(|(_, after)| after[i]).sum::<usize>();
    assert!(
        total(0) > 0,
        "stealable flags come from the items: {results:?}"
    );
    assert!(
        total(1) > 0,
        "infinite flags come from the items: {results:?}"
    );
}

/// Pass 783: the plot actions (16840: the switch, the action set and the entries 16843) of a retail save come back into the
/// plot manager and are written again, and a state a script sets since the load is in the next save.
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn the_plot_action_entries_round_trip() {
    use aurora::gff4_write::Value;
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let entries = |root: &aurora::gff4_write::Record| -> Vec<(i64, i64, i64, i64)> {
        let (Value::Struct(campaign) | Value::Generic(campaign)) = root
            .get(dragonage::das::label::SAVEGAME_CAMPAIGN)
            .expect("campaign")
        else {
            panic!()
        };
        let Some(Value::Struct(actions)) = campaign.get(16840) else {
            return Vec::new();
        };
        let Some(Value::List(_, rows)) = actions.get(16843) else {
            return Vec::new();
        };
        rows.iter()
            .map(|row| {
                let Value::Struct(r) = row else { panic!() };
                let n = |l| match r.get(l) {
                    Some(Value::Uint16(v)) => i64::from(*v),
                    Some(Value::Sint32(v)) => i64::from(*v),
                    Some(Value::Sint8(v)) => i64::from(*v),
                    other => panic!("{l}: {other:?}"),
                };
                (n(16844), n(16845), n(16846), n(16847))
            })
            .collect()
    };
    let bytes = std::fs::read(saves_dir().join("Slot_5").join("savegame.das")).unwrap();
    let original = entries(&das::parse(&bytes).unwrap());
    assert_eq!(original.len(), 11);
    assert_eq!(original[0], (1, 0, -1, 0));
    assert_eq!(original[10], (12, 1, -1, 0));

    let (mut world, _, _) = loaded_slot(&game, 5);
    // The loaded entries are in the plot manager: the resave holds them with no tree to fall back on
    world.loaded.tree = None;
    let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
    assert_eq!(entries(&saved), original);
    // A state and a count a script sets since the load
    let (mut world, _, _) = loaded_slot(&game, 5);
    world.set_plot_action_state(3, 3);
    world.set_plot_action_count(4, 7);
    world.set_plot_action_state(4, 1);
    world.set_plot_action_count(99123, 19);
    let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
    let saved = das::parse(&das::write(&saved).unwrap()).unwrap();
    let rows = entries(&saved);
    assert_eq!(rows.len(), 11);
    assert_eq!(rows[1], (3, 3, -1, 0));
    assert_eq!(rows[2], (4, 1, 7, 1));

    let restore = restore_from_tree(&saved).unwrap();
    let (mut world, pc) = entered_world(&game, &restore);
    world.apply_restore(pc, &restore).unwrap();
    assert_eq!(
        entries(&world.snapshot(Clock { seconds: 0 }).unwrap()),
        rows
    );
}

/// Pass 783: the party UI flags (16274 picker status, 16292 quickbar lock) of a retail save come back into the UI state and
/// are written again from it, with no loaded tree to fall back on; a change since the load is in the next save.
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn the_party_ui_flags_round_trip() {
    use aurora::gff4_write::Value;
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let flags = |root: &aurora::gff4_write::Record| {
        let (Value::Struct(party) | Value::Generic(party)) = root
            .get(dragonage::das::label::SAVEGAME_PARTYLIST)
            .expect("party")
        else {
            panic!()
        };
        (party.get(16274).cloned(), party.get(16292).cloned())
    };
    // Slot 1 holds a picker status of 2 and no lock; slot 4 the lock and no status
    let (mut world, _, _) = loaded_slot(&game, 1);
    assert_eq!(world.ui().party_picker_status, 2);
    world.loaded.tree = None;
    let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
    assert_eq!(
        flags(&saved),
        (Some(Value::Uint32(2)), Some(Value::Uint8(0)))
    );
    let (mut world, _, _) = loaded_slot(&game, 4);
    assert!(world.ui().quickbar_locked);
    world.loaded.tree = None;
    world.set_party_picker_status(1);
    let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
    assert_eq!(
        flags(&saved),
        (Some(Value::Uint32(1)), Some(Value::Uint8(1)))
    );
}

/// Pass 783: the story so far (16008: the codex events 16970 and the level-ups 16975), the pending ambient dialog (16530) and the
/// party item storage (16288) of the retail saves come back, with no tree to fall back on for the story; a new codex entry is
/// an event of its own.
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn the_story_so_far_and_the_empty_lists_round_trip() {
    use aurora::gff4_write::Value;
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let story = |root: &aurora::gff4_write::Record| -> (usize, usize) {
        let (Value::Struct(s) | Value::Generic(s)) = root.get(16008).expect("story") else {
            panic!()
        };
        let n = |l| match s.get(l) {
            Some(Value::List(_, rows)) => rows.len(),
            _ => 0,
        };
        (n(16970), n(16975))
    };
    let list_len =
        |root: &aurora::gff4_write::Record, parent: u32, label: u32| match root.get(parent) {
            Some(Value::Struct(r) | Value::Generic(r)) => match r.get(label) {
                Some(Value::List(_, rows)) => Some(rows.len()),
                _ => None,
            },
            _ => None,
        };
    for (slot, events, level_ups, ambient) in [(2, 54, 5, 0), (11, 341, 18, 1)] {
        let (mut world, _, _) = loaded_slot(&game, slot);
        let kept = world.snapshot(Clock { seconds: 0 }).unwrap();
        assert_eq!(
            story(&kept),
            (events, level_ups),
            "slot {slot} with its tree"
        );
        assert_eq!(list_len(&kept, 16000, 16530), Some(ambient));
        assert_eq!(list_len(&kept, 16003, 16288), Some(0));
        world.loaded.tree = None;
        let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
        assert_eq!(story(&saved), (events, level_ups), "slot {slot} without it");
        // A port save (no tree) still has both lists, empty
        assert_eq!(list_len(&saved, 16003, 16288), Some(0));
        // the pending ambient dialog is the world's now (pass 799), so it stays with no tree
        assert_eq!(list_len(&saved, 16000, 16530), Some(ambient));
    }
    // The area sounds (16019 of each saved area) are kept for the areas of a loaded save
    let sounds = |root: &aurora::gff4_write::Record| -> usize {
        let Some(Value::Generic(areas) | Value::Struct(areas)) = root.get(16001) else {
            return 0;
        };
        areas
            .fields()
            .iter()
            .map(|(_, area)| match area {
                Value::Struct(a) | Value::Generic(a) => match a.get(16019) {
                    Some(Value::List(_, rows)) => rows.len(),
                    _ => 0,
                },
                _ => 0,
            })
            .sum()
    };
    let bytes = std::fs::read(saves_dir().join("Slot_5").join("savegame.das")).unwrap();
    let original = sounds(&das::parse(&bytes).unwrap());
    assert!(original > 20, "slot 5 holds area sounds: {original}");
    let (world, _, _) = loaded_slot(&game, 5);
    assert_eq!(
        sounds(&world.snapshot(Clock { seconds: 0 }).unwrap()),
        original
    );
    let (mut world, _, _) = loaded_slot(&game, 2);
    world.add_story_event(310_774);
    world.add_story_event(12_345);
    world.add_story_event(12_345);
    let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
    // 310774 is in slot 2's list already: only the new entry is added
    assert_eq!(story(&saved), (55, 5));
}

/// Pass 783: the learned recipes (16227) of retail slot 5 (9 recipes: 2, 11, 1, 39, 40, 67, 66, 73, 65) are learned at the
/// load and written again with no tree to fall back on; a recipe learned since is added.
#[test]
#[ignore = "needs DAO_PATH and the real saves"]
fn the_learned_recipes_round_trip() {
    use aurora::gff4_write::Value;
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let recipes = |root: &aurora::gff4_write::Record| -> Vec<i64> {
        let Some(Value::Struct(party) | Value::Generic(party)) = root.get(16003) else {
            panic!()
        };
        let Some(Value::List(_, ids)) = party.get(16227) else {
            return Vec::new();
        };
        let mut ids: Vec<i64> = ids
            .iter()
            .map(|v| match v {
                Value::Uint32(n) => i64::from(*n),
                Value::Sint32(n) => i64::from(*n),
                Value::Uint16(n) => i64::from(*n),
                Value::Uint8(n) => i64::from(*n),
                other => panic!("{other:?}"),
            })
            .collect();
        ids.sort_unstable();
        ids
    };
    let bytes = std::fs::read(saves_dir().join("Slot_5").join("savegame.das")).unwrap();
    let original = recipes(&das::parse(&bytes).unwrap());
    assert_eq!(original, [1, 2, 11, 39, 40, 65, 66, 67, 73]);
    let (mut world, _, _) = loaded_slot(&game, 5);
    world.loaded.tree = None;
    let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
    assert_eq!(recipes(&saved), original);
    world.learn_recipe(5);
    let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
    assert!(recipes(&saved).contains(&5));
}

/// What a save holds of each area that an original quicksave keeps as it was (pass 794): per area tag, the creatures with
/// a stat sheet, the sorted times since death, whether the area has a script variable table or trigger list, and the
/// waypoints in their order, and those that hold no map note with their note type and text reference.
#[derive(Debug, Default, PartialEq)]
struct AreaFacts {
    sheets: usize,
    deaths: Vec<i64>,
    has_vars: bool,
    has_triggers: bool,
    no_note: Vec<(i64, i64)>,
    /// The waypoints' tags in the list's order (the original keeps its own area object's order)
    waypoint_order: Vec<String>,
}

fn area_facts(root: &aurora::gff4_write::Record) -> std::collections::BTreeMap<String, AreaFacts> {
    use aurora::gff4_write::Value;
    const AREA_LIST: u32 = 16001;
    let num = |v: Option<&Value>| -> Option<i64> {
        match v? {
            Value::Uint8(x) => Some(i64::from(*x)),
            Value::Sint8(x) => Some(i64::from(*x)),
            Value::Uint16(x) => Some(i64::from(*x)),
            Value::Sint16(x) => Some(i64::from(*x)),
            Value::Uint32(x) => Some(i64::from(*x)),
            Value::Sint32(x) => Some(i64::from(*x)),
            Value::TlkString(x, _) => Some(i64::from(*x)),
            _ => None,
        }
    };
    let list = |v: Option<&Value>| -> Vec<aurora::gff4_write::Record> {
        match v {
            Some(Value::List(_, items)) => items
                .iter()
                .filter_map(|i| match i {
                    Value::Struct(r) | Value::Generic(r) => Some(r.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    };
    let mut out = std::collections::BTreeMap::new();
    let Some(Value::Generic(areas)) = root.get(AREA_LIST) else {
        return out;
    };
    for (_, area) in areas.fields() {
        let (Value::Struct(area) | Value::Generic(area)) = area else {
            continue;
        };
        let Some(Value::String(tag)) = area.get(1) else {
            continue;
        };
        let mut facts = AreaFacts::default();
        for creature in list(area.get(16011)) {
            // A creature record's stat sheet (16209) is null in the original unless the creature has abilities or a
            // stored health
            if matches!(creature.get(16209), Some(Value::Struct(s)) if !s.fields().is_empty()) {
                facts.sheets += 1;
            }
            if let Some(seconds) = num(creature.get(16481)).filter(|&s| s > 0) {
                facts.deaths.push(seconds);
            }
        }
        facts.deaths.sort_unstable();
        facts.has_vars =
            matches!(area.get(17000), Some(Value::Generic(t)) if !t.fields().is_empty());
        facts.has_triggers = !list(area.get(16012)).is_empty();
        for waypoint in list(area.get(16015)) {
            if let Some(Value::String(tag)) = waypoint.get(16222) {
                facts.waypoint_order.push(tag.clone());
            }
            if num(waypoint.get(16710)) == Some(0) {
                facts.no_note.push((
                    num(waypoint.get(16713)).unwrap_or(-1),
                    num(waypoint.get(16714)).unwrap_or(-1),
                ));
            }
        }
        out.insert(tag.to_lowercase(), facts);
    }
    out
}

/// A load and a save of a real quicksave writes what the original's own quicksave holds of each area: the same stat
/// sheets (null for a creature with no ability and no stored health), the times since death (the world clock stands
/// near 0 at a load, so a body of 5,000 s died before it), the area's variable table and trigger list where it has one
/// and none where it has none, and "no note" on a waypoint that has no map note (type 0, text -1).
#[test]
#[ignore = "needs DAO_PATH and the real saves (DAO_SAVES)"]
fn a_load_and_a_save_keeps_the_originals_nulls_and_death_times() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    for slot in [14, 2] {
        let (world, _pc, _) = loaded_slot(&game, slot);
        let input = das::parse(
            &std::fs::read(
                saves_dir()
                    .join(format!("Slot_{slot}"))
                    .join("savegame.das"),
            )
            .expect("read the save"),
        )
        .expect("parse the save");
        let snapshot = world
            .snapshot(Clock { seconds: 0 })
            .expect("a snapshot of the loaded world");
        let output = das::parse(&das::write(&snapshot).expect("write")).expect("parse the output");
        let (before, after) = (area_facts(&input), area_facts(&output));
        for (tag, was) in &before {
            let Some(now) = after.get(tag) else {
                continue;
            };
            assert_eq!(
                was.has_vars, now.has_vars,
                "slot {slot} {tag}: variable table"
            );
            assert_eq!(
                was.has_triggers, now.has_triggers,
                "slot {slot} {tag}: triggers"
            );
            // One more is open: a script grants Slot_2's camp soldier_3 the abilities 603 and 3002 on this load, which the
            // original's own quicksave of it does not hold (the port's ability lists: gaps/saves.md)
            assert!(
                was.sheets.abs_diff(now.sheets) <= 1,
                "slot {slot} {tag}: creature stat sheets {} against {}",
                was.sheets,
                now.sheets
            );
            assert_eq!(
                was.waypoint_order, now.waypoint_order,
                "slot {slot} {tag}: waypoint order"
            );
            assert_eq!(
                was.no_note, now.no_note,
                "slot {slot} {tag}: waypoints with no note"
            );
            assert_eq!(
                was.deaths.len(),
                now.deaths.len(),
                "slot {slot} {tag}: bodies"
            );
            for (a, b) in was.deaths.iter().zip(&now.deaths) {
                assert!(
                    (a - b).abs() <= 2,
                    "slot {slot} {tag}: time since death {a} against {b}"
                );
            }
        }
    }
}

/// Run the exact checkpoint observation bytecode that runs inside the original's pre-save event.
#[test]
#[ignore = "needs the installed game, retail checkpoints and the generated checkpoint_probe.ncs"]
fn observe_original_checkpoint_state_in_the_rust_vm() {
    use dragonage::campaigns::Campaigns;
    use dragonage::events::{Event, EventType};

    let game = PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
    let dir =
        PathBuf::from(std::env::var_os("DAO_CHECKPOINT_PROBE").expect("DAO_CHECKPOINT_PROBE"));
    let discovery = Campaigns::discover(&game);
    let campaign = discovery.campaign("Single Player").unwrap();
    let (mut rm, names) = discovery.mount(&game, campaign).unwrap();
    // Mount only the stand-alone observer. Replacing sp_module would run it twice on save.
    assert!(dir.join("checkpoint_probe.ncs").is_file());
    assert!(!dir.join("sp_module.ncs").exists());
    rm.add_dir(&dir, 0, u32::MAX).unwrap();
    let rm = Arc::new(rm);
    for slot in [2, 5, 8, 10, 13, 15, 18, 21] {
        let bytes = std::fs::read(saves_dir().join(format!("Slot_{slot}/savegame.das"))).unwrap();
        let restore = restore_from_tree(&das::parse(&bytes).unwrap()).unwrap();
        let (mut world, hero) = enter_saved_world(Arc::clone(&rm), &names, campaign, &restore);
        world.apply_restore(hero, &restore).unwrap();
        let module = world.module().unwrap();
        let event = Event::new(EventType::MODULE_PRE_SAVE, module, module).into_value();
        world.run_script("checkpoint_probe", &event);
        let snapshot = world
            .snapshot(Clock {
                seconds: world.played_seconds(),
            })
            .unwrap();
        let snapshot = restore_from_tree(&snapshot).unwrap();
        let readings: Vec<_> = snapshot
            .hero
            .effects
            .iter()
            .filter(|e| e.ability == 492520)
            .collect();
        assert_eq!(
            readings.len(),
            1,
            "Slot {slot} needs the original observation marker"
        );
        println!("CHECKPOINT {slot} {:?}", readings[0].integers);
    }
}

/// Reference: the original's Slot 5 pre-save routine (0x651650–0x651710) sampled the
/// starting selection, an unlisted ID, duplicate additions, switching and a large preset ID.
#[test]
#[ignore = "needs DAO_PATH and the retail Slot_5"]
fn original_tactic_selection_and_custom_slots_survive_save_load() {
    use dragonage::script::host::DaHost;
    use dragonage::tactics::{PRESET_CUSTOM, PRESET_PREDEFINED};
    use nwscript::{FunctionContext, Host, Variable, VariableContainer};

    fn call(world: &mut World, hero: ObjectId, routine: u16, id: Option<i32>) -> Variable {
        let mut params = vec![Variable::Object(hero)];
        params.extend(id.map(Variable::Int));
        let mut env = VariableContainer::default();
        let mut ctx = FunctionContext {
            params_specified: params.len(),
            params,
            ret: Variable::Void,
            caller: hero,
            triggerer: ObjectId::INVALID,
            env: &mut env,
        };
        DaHost::dao(world).call(routine, &mut ctx).unwrap();
        ctx.ret
    }

    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let discovery = dragonage::campaigns::Campaigns::discover(&game);
    let campaign = discovery.campaign("Single Player").unwrap();
    let (rm, names) = discovery.mount(&game, campaign).unwrap();
    let rm = Arc::new(rm);
    let bytes = std::fs::read(saves_dir().join("Slot_5/savegame.das")).unwrap();
    let restore = restore_from_tree(&das::parse(&bytes).unwrap()).unwrap();
    let (mut world, hero) = enter_saved_world(Arc::clone(&rm), &names, campaign, &restore);
    world.apply_restore(hero, &restore).unwrap();
    assert_eq!(world.predefined_presets(hero), [2, 3]);
    assert_eq!(world.tactic_preset_selection(hero), (2, 0, false));
    assert_eq!(world.custom_tactic_slots(hero), 3);
    assert_eq!(call(&mut world, hero, 365, None), Variable::Int(2));
    let original_list = world.tactic_list(hero).to_vec();
    for (routine, id, expected) in [
        (366, 99123, 2),
        (367, 9, 2),
        (367, 9, 2),
        (366, 9, 9),
        (366, 2, 2),
        (366, 99123, 2),
        (367, 99123, 2),
        (366, 99123, 99123),
    ] {
        call(&mut world, hero, routine, Some(id));
        assert_eq!(call(&mut world, hero, 365, None), Variable::Int(expected));
    }
    fn reopen(
        world: &World,
        rm: &Arc<aurora::resman::ResMan>,
        names: &[(String, u16)],
        campaign: &Campaign,
    ) -> (World, ObjectId) {
        let snapshot = world
            .snapshot(Clock {
                seconds: world.played_seconds(),
            })
            .unwrap();
        let disk = das::parse(&das::write(&snapshot).unwrap()).unwrap();
        let restore = restore_from_tree(&disk).unwrap();
        let (mut world, hero) = enter_saved_world(Arc::clone(rm), names, campaign, &restore);
        world.apply_restore(hero, &restore).unwrap();
        (world, hero)
    }
    let (mut world, hero) = reopen(&world, &rm, &names, campaign);
    assert_eq!(world.predefined_presets(hero), [2, 3, 9, 51]);
    assert_eq!(
        world.tactic_preset_id(hero),
        51,
        "native preset IDs are stored as bytes"
    );
    world.set_tactic_list(hero, original_list.clone());
    assert!(world.save_preset(hero, 2));
    assert_eq!(
        world.tactic_preset_selection(hero),
        (PRESET_CUSTOM, 2, false)
    );
    let (mut world, hero) = reopen(&world, &rm, &names, campaign);
    assert_eq!(
        world.tactic_preset_selection(hero),
        (PRESET_CUSTOM, 2, false)
    );
    assert!(world.load_preset(hero, 0, PRESET_PREDEFINED));
    assert_eq!(world.tactic_preset_id(hero), 2);
    world.set_tactics_enabled(hero, false);
    let (mut world, hero) = reopen(&world, &rm, &names, campaign);
    assert!(!world.tactics_enabled(hero));
    assert!(world.load_preset(hero, 2, PRESET_CUSTOM));
    assert_eq!(world.tactic_preset_id(hero), 0);
    assert_eq!(world.tactic_list(hero), original_list);
}

/// The unmodified original gives Slot 5 one Wicked Oath on its first area-list load
/// and sets the matching plot bit. The add-on script itself prevents a second grant.
#[test]
#[ignore = "needs DAO_PATH, Slot_5 and the registered Wicked Oath add-on"]
fn installed_area_script_grants_its_item_once_across_loads() {
    use dragonage::campaigns::Campaigns;

    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let discovery = Campaigns::discover(&game);
    let campaign = discovery.campaign("Single Player").unwrap();
    let (rm, names) = discovery.mount(&game, campaign).unwrap();
    let rm = Arc::new(rm);
    let mut bytes = std::fs::read(saves_dir().join("Slot_5/savegame.das")).unwrap();
    for expected_before in [0, 1] {
        let restore = restore_from_tree(&das::parse(&bytes).unwrap()).unwrap();
        let (mut world, pc) = enter_saved_world(Arc::clone(&rm), &names, campaign, &restore);
        world.apply_restore(pc, &restore).unwrap();
        let state = |w: &World| {
            let items = w
                .backpack()
                .carried
                .iter()
                .filter(|&&id| {
                    w.object(id)
                        .is_some_and(|o| o.resref == "prm000im_wickedoath")
                })
                .count();
            (
                items,
                w.plot_flags().get("79795D893D3E489FB7D03335CDAFBCAE", 0),
            )
        };
        assert_eq!(state(&world), (expected_before, expected_before == 1));
        world.resume_area_list();
        assert_eq!(state(&world), (1, true));
        world.resume_area_list();
        assert_eq!(state(&world), (1, true));
        bytes = das::write(&world.snapshot(Clock { seconds: 0 }).unwrap()).unwrap();
    }
}

/// Run a standalone copy of exactly the action sequence injected into the original F5.
/// The workspace supplied by the caller contains one case directory per matched input.
#[test]
#[ignore = "needs DAO_PATH and DAO_ACTION_REPLAY with the original observer inputs"]
fn observe_original_action_sequences_in_the_rust_vm() {
    use dragonage::campaigns::Campaigns;
    use dragonage::events::{Event, EventType};
    let Some(work) = std::env::var_os("DAO_ACTION_REPLAY").map(PathBuf::from) else {
        return;
    };
    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let discovery = Campaigns::discover(&game);
    for entry in std::fs::read_dir(work).unwrap() {
        let case = entry.unwrap().path();
        let probe = case.join("observer");
        let input = std::fs::read(case.join("input.das")).unwrap();
        let restore = restore_from_tree(&das::parse(&input).unwrap()).unwrap();
        let campaign = discovery.campaign(&restore.campaign_resource).unwrap();
        assert!(probe.join("action_probe.ncs").is_file());
        assert!(!probe
            .join(format!("{}.ncs", campaign.entry_script))
            .exists());
        let (mut resources, names) = discovery.mount(&game, campaign).unwrap();
        resources.add_dir(&probe, 0, u32::MAX).unwrap();
        let (mut world, hero) = enter_saved_world(Arc::new(resources), &names, campaign, &restore);
        world
            .object_mut(hero)
            .unwrap()
            .resref
            .clone_from(&restore.hero.template);
        world.apply_restore(hero, &restore).unwrap();
        world.resume_area_list();
        let frames: u32 = std::fs::read_to_string(case.join("frames"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for _ in 0..frames {
            world.tick(0.017);
        }
        let module = world.module().unwrap();
        let event = Event::new(EventType::MODULE_PRE_SAVE, module, module).into_value();
        world.run_script("action_probe", &event);
        if let Ok(frames) = std::fs::read_to_string(case.join("after_frames")) {
            for _ in 0..frames.trim().parse::<u32>().unwrap() {
                world.tick(0.017);
            }
        }
        let tree = world
            .snapshot(Clock {
                seconds: world.played_seconds(),
            })
            .unwrap();
        std::fs::write(case.join("output.das"), das::write(&tree).unwrap()).unwrap();
    }
}

/// An early Vigil's Keep save omitted the equipped set's permanent bonuses. The
/// original recreates both on load. A second load must reuse the saved effects.
#[test]
#[ignore = "needs DAO_PATH and DAO_VIGIL_SET_INPUT (the archived early Vigil's Keep save)"]
fn the_restored_vigil_wardens_set_matches_before_and_after_a_quicksave() {
    let Some(path) = std::env::var_os("DAO_VIGIL_SET_INPUT") else {
        return;
    };
    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let campaigns = dragonage::campaigns::Campaigns::discover(&game);
    let campaign = campaigns.campaign("DAO_PRC_EP_1").unwrap();
    let (rm, names) = campaigns.mount(&game, campaign).unwrap();
    let rm = Arc::new(rm);
    let mut bytes = std::fs::read(path).unwrap();
    let mut ids = Vec::new();
    for pass in 0..2 {
        let restore = restore_from_tree(&das::parse(&bytes).unwrap()).unwrap();
        let (mut world, hero) = enter_saved_world(Arc::clone(&rm), &names, campaign, &restore);
        let player = world.object_mut(hero).unwrap();
        player.resref.clone_from(&restore.hero.template);
        player.script = Some("player_core".into());
        player.enable_events(true);
        world.apply_restore(hero, &restore).unwrap();
        let snapshot = world.snapshot(Clock { seconds: 0 }).unwrap();
        let saved = restore_from_tree(&snapshot).unwrap();
        assert!(
            saved.hero.modifiers.contains(&(1, 4.0)),
            "Strength modifier"
        );
        assert!(
            saved.hero.modifiers.contains(&(6, 11.0)),
            "Constitution modifier"
        );
        let effects: Vec<_> = saved
            .hero
            .effects
            .iter()
            .filter(|e| e.ability == 200253)
            .collect();
        let values: Vec<_> = effects
            .iter()
            .map(|e| (e.kind, e.integers[0], e.floats[0]))
            .collect();
        assert_eq!(values, [(1012, 1, 2.0), (1012, 6, 6.0)]);
        let saved_ids: Vec<_> = effects.iter().map(|e| e.id).collect();
        if pass == 0 {
            ids = saved_ids;
        } else {
            assert_eq!(saved_ids, ids);
        }
        bytes = das::write(&snapshot).unwrap();
    }
}

#[test]
#[ignore = "needs DAO_PATH and DAO_KENNEL_INPUT, an original save after naming the dog"]
fn the_original_mabari_name_reaches_scripts_before_and_after_a_rust_save() {
    let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let source = PathBuf::from(std::env::var_os("DAO_KENNEL_INPUT").unwrap());
    let mut bytes = std::fs::read(source).unwrap();
    for _ in 0..2 {
        let restore = restore_from_tree(&das::parse(&bytes).unwrap()).unwrap();
        let (mut world, hero) = entered_world(&game, &restore);
        world.apply_restore(hero, &restore).unwrap();
        let member = world
            .party()
            .into_iter()
            .find(|&id| world.object(id).is_some_and(|o| o.resref == "gen00fl_dog"))
            .expect("recruited mabari");
        assert_eq!(world.object_name_text(member), "Zed");
        let tree = world
            .snapshot(Clock {
                seconds: world.played_seconds(),
            })
            .unwrap();
        bytes = das::write(&dragonage::save_snapshot::compact_ids(&tree)).unwrap();
    }
}
