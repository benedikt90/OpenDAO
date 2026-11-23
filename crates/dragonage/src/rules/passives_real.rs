//! Real data: the passive pairs of the held abilities against the modifiers the real saves hold (pass 381).
//!
//! A save stores each stat's modifier (label 16301), and the exe's modifier includes the passive pairs of every held
//! ability (`0x71ba40` -> `0x71b600`). `Rules::restore_modifier` keeps the difference between the saved modifier and
//! the one the port derives, as an offset, so a creature's offsets are the port's error on its stats: zero when the
//! derivation is the save's. This loads every real slot twice, with the passive tables and without them (the port
//! before pass 381), and counts the offsets.
//!
//! Ignored: needs `DAO_PATH` (the install) and the real saves (`DAO_SAVES`, default the sample folder in the cache).
//! Run: `DAO_PATH=... cargo test -p dragonage --release passives_real -- --ignored --nocapture`.

use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use nwscript::ObjectId;

use crate::area::load_area;
use crate::campaign::Campaign;
use crate::das;
use crate::save_session::{restore_from_tree, Member};
use crate::world::World;

use super::tables::{ARMOR, ATTACK, DEFENSE};

fn saves_dir() -> PathBuf {
    std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").expect("HOME");
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        })
}

/// One creature of a slot: its template, the passive abilities it holds, and for each saved stat the saved modifier
/// and the offset the port needed to reach it (saved less derived).
struct Row {
    slot: u32,
    template: String,
    mode: u32,
    passives: Vec<i32>,
    stats: Vec<(i32, f32, f32)>,
    /// The saved modifier less the port's whole derivation, the effect list included (the offset a load would set).
    full: Vec<f32>,
}

fn load(slot: u32, with_passives: bool, drawn: bool) -> Vec<Row> {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let bytes = std::fs::read(
        saves_dir()
            .join(format!("Slot_{slot}"))
            .join("savegame.das"),
    )
    .expect("read the save");
    let restore = restore_from_tree(&das::parse(&bytes).expect("parse")).expect("restore");
    let mut world = World::new(Arc::clone(&rm));
    world.set_resource_names(&names);
    world.set_perception(false);
    if !with_passives {
        world.rules.tables.ability_passives.clear();
    }
    let pc = world.create_fake_pc();
    world.enter_module_from_save(pc);
    world.restore_plots_and_variables(&restore);
    let node = campaign.area_node(&restore.area).expect("the area node");
    let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
    world.enter_area(&area).expect("enter the area");
    world.apply_restore(pc, &restore).expect("apply");
    if drawn {
        // The weapons drawn, as in combat: the conditional rows count.
        for creature in world.rules.creatures.values_mut() {
            creature.combat_state = 1;
        }
    }
    assert!(
        !with_passives || !world.rules.tables.ability_passives.is_empty(),
        "abi_base has no Passive_ID"
    );
    let mut rows = Vec::new();
    let members: Vec<&Member> = std::iter::once(&restore.hero)
        .chain(restore.companions.iter())
        .collect();
    for member in members {
        let id = if member.id == restore.hero.id {
            pc
        } else {
            match world.saved_ids.get(&member.id) {
                Some(&id) => id,
                None => continue,
            }
        };
        let Some(held) = world.rules.creatures.get(&id).map(|c| c.abilities.clone()) else {
            continue;
        };
        let passives: Vec<i32> = held
            .into_iter()
            .filter(|a| world.rules.tables.ability_passives.contains_key(a))
            .collect();
        // The modifier the port derives from the worn gear and the abilities alone: the effect list and the load's offset
        // are set aside for `stats` (pass 381's figure). `full` is the port's whole derivation with the effect list.
        let offsets = std::mem::take(
            &mut world
                .rules
                .creatures
                .get_mut(&id)
                .expect("creature")
                .modifier_offset,
        );
        let full: Vec<f32> = member
            .modifiers
            .iter()
            .map(|&(stat, saved)| saved - world.rules.modifier_for_save(id, stat))
            .collect();
        let effects = std::mem::take(
            &mut world
                .rules
                .creatures
                .get_mut(&id)
                .expect("creature")
                .effects,
        );
        let stats: Vec<(i32, f32, f32)> = member
            .modifiers
            .iter()
            .map(|&(stat, saved)| (stat, saved, saved - world.rules.modifier_for_save(id, stat)))
            .collect();
        {
            let creature = world.rules.creatures.get_mut(&id).expect("creature");
            creature.effects = effects;
            creature.modifier_offset = offsets;
        }
        let creature = world.rules.creatures.get(&id).expect("creature");
        if std::env::var_os("DAO_GEAR").is_some() {
            let gear: Vec<String> = creature
                .inventory
                .equipped
                .iter()
                .filter_map(|(slot, item)| {
                    let item = world.rules.items.get(item)?;
                    let props: Vec<String> = item
                        .properties
                        .iter()
                        .filter_map(|p| p.property_modifier())
                        .map(|(s, a)| format!("{s}:{a}"))
                        .collect();
                    Some(format!(
                        "{slot}={} {} [{}]",
                        item.base_item,
                        item.resref,
                        props.join(" ")
                    ))
                })
                .collect();
            let eff: Vec<String> = creature
                .effects
                .modifiers()
                .map(|(p, a)| format!("{p}:{a}"))
                .collect();
            eprintln!("EFFECTS slot {slot} {}: {}", member.template, eff.join(" "));
            eprintln!(
                "GEAR slot {slot} {} set {:?}: {}",
                member.template,
                creature.weapon_set,
                gear.join("; ")
            );
        }
        rows.push(Row {
            slot,
            template: member.template.clone(),
            mode: world.rules.weapon_mode(id),
            passives,
            stats,
            full,
        });
    }
    rows
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn passive_pairs_bring_the_derived_modifiers_to_the_saves() {
    let slots: Vec<u32> = std::env::var("DAO_SLOTS")
        .ok()
        .map(|v| v.split(',').filter_map(|n| n.trim().parse().ok()).collect())
        .unwrap_or_else(|| (1..=21).collect());
    let (mut improved, mut worsened, mut same, mut exact_before, mut exact_after) = (0, 0, 0, 0, 0);
    let (mut dda_before, mut dda_after, mut dda_total) = (0usize, 0usize, 0usize);
    let verbose = std::env::var_os("DAO_VERBOSE").is_some();
    let (mut full_total, mut full_before, mut full_after) = (0usize, 0usize, 0usize);
    let (mut dual_total, mut dual_sheathed, mut dual_drawn) = (0usize, 0usize, 0usize);
    for slot in slots {
        let before = load(slot, false, false);
        let after = load(slot, true, false);
        let drawn = load(slot, true, true);
        for (b, a) in before.iter().zip(after.iter()) {
            for (fb, fa) in b.full.iter().zip(a.full.iter()) {
                full_total += 1;
                full_before += (fb.abs() <= 0.01) as usize;
                full_after += (fa.abs() <= 0.01) as usize;
            }
        }
        for ((b, a), d) in before.iter().zip(after.iter()).zip(drawn.iter()) {
            for (sa, sd) in a.stats.iter().zip(d.stats.iter()) {
                // The conditional dual-weapon rows (5200 on stats 9 and 10, 5201 on 21, 5202 on 41), for the creatures
                // the port puts in the dual mode: does the save hold them (the drawn run matches) or not (the sheathed
                // run matches)?
                if a.mode == 8 && sa.2 != sd.2 {
                    dual_total += 1;
                    dual_sheathed += (sa.2.abs() <= 0.01) as usize;
                    dual_drawn += (sd.2.abs() <= 0.01) as usize;
                }
            }
            for (k, (sb, sa)) in b.stats.iter().zip(a.stats.iter()).enumerate() {
                let (eb, ea) = (sb.2.abs(), sa.2.abs());
                exact_before += (eb <= 0.01) as usize;
                exact_after += (ea <= 0.01) as usize;
                match ea.partial_cmp(&eb) {
                    Some(std::cmp::Ordering::Less) => improved += 1,
                    Some(std::cmp::Ordering::Greater) => {
                        worsened += 1;
                        if std::env::var_os("DAO_FARTHER").is_some() {
                            eprintln!(
                                "FARTHER slot {:>2} {:<22} mode {:#x} stat {:>2} saved {:>6.2} before {:>6.2} after {:>6.2}",
                                b.slot, b.template, a.mode, sb.0, sb.1, sb.2, sa.2
                            );
                        }
                    }
                    _ => same += 1,
                }
                if std::env::var_os("DAO_OFF").is_some() && a.full[k].abs() > 0.01 {
                    eprintln!(
                        "OFF slot {:>2} {:<22} mode {:#x} stat {:>2} saved {:>7.2} residual before {:>7.2} after {:>7.2}",
                        b.slot, b.template, a.mode, sb.0, sb.1, b.full[k], a.full[k]
                    );
                }
                if [DEFENSE, ATTACK, ARMOR].contains(&sb.0) {
                    dda_total += 1;
                    dda_before += (eb > 0.01) as usize;
                    dda_after += (ea > 0.01) as usize;
                    if verbose {
                        eprintln!(
                            "slot {:>2} {:<22} mode {:#x} stat {:>2} saved {:>6.2}  offset before {:>6.2} after {:>6.2}  passives {:?}",
                            b.slot, b.template, a.mode, sb.0, sb.1, sb.2, sa.2, a.passives
                        );
                    }
                }
            }
        }
    }
    let total = improved + worsened + same;
    eprintln!(
        "stat modifiers compared: {total}; exact (offset 0) before {exact_before}, after {exact_after}; \
         closer to the save {improved}, farther {worsened}, unchanged {same}"
    );
    eprintln!(
        "Defense, Attack and Armor only: {dda_total} compared; off the save before {dda_before}, after {dda_after}"
    );
    eprintln!(
        "with the effect list (the port's whole derivation): {full_total} compared; exact before {full_before}, after {full_after}"
    );
    eprintln!(
        "stats the dual-weapon rows change, of creatures in the dual mode: {dual_total}; the save matches sheathed {dual_sheathed}, drawn {dual_drawn}"
    );
    assert!(total > 0);
    assert!(
        exact_after >= exact_before,
        "the passives made the match worse"
    );
}

/// Real data (pass 384): after a load, taking a worn item off lowers each modifier by exactly what the item gives (its
/// properties and its `itemstatdefines` columns that name a property), and putting it back restores the modifier. The
/// modifier is read without the clamp, so a minimum or maximum does not hide the change.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn a_worn_item_comes_off_a_loaded_creature_by_exactly_its_bonus() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let bytes =
        std::fs::read(saves_dir().join("Slot_4").join("savegame.das")).expect("read the save");
    let restore = restore_from_tree(&das::parse(&bytes).expect("parse")).expect("restore");
    let mut world = World::new(Arc::clone(&rm));
    world.set_resource_names(&names);
    world.set_perception(false);
    let pc = world.create_fake_pc();
    world.enter_module_from_save(pc);
    world.restore_plots_and_variables(&restore);
    let node = campaign.area_node(&restore.area).expect("the area node");
    let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
    world.enter_area(&area).expect("enter the area");
    world.apply_restore(pc, &restore).expect("apply");
    let stats: Vec<i32> = world.rules.tables.properties.keys().copied().collect();
    let worn: Vec<(u32, ObjectId)> = world
        .rules
        .creatures
        .get(&pc)
        .expect("the hero")
        .inventory
        .equipped
        .iter()
        .map(|(&slot, &item)| (slot, item))
        .collect();
    assert!(!worn.is_empty(), "the hero wears items");
    for (slot, item_id) in worn {
        let item = world
            .rules
            .items
            .get(&item_id)
            .expect("the worn item")
            .clone();
        let before: Vec<f32> = stats.iter().map(|&s| world.rules.modifier(pc, s)).collect();
        let taken = world
            .rules
            .creatures
            .get_mut(&pc)
            .expect("the hero")
            .inventory
            .unequip(slot);
        assert_eq!(taken, Some(item_id));
        let after: Vec<f32> = stats.iter().map(|&s| world.rules.modifier(pc, s)).collect();
        for (k, &stat) in stats.iter().enumerate() {
            // Its own properties and its runes' (Slot_1's axe holds the Dweomer rune's spell resistance +10)
            let from_properties: f32 = item
                .bonuses()
                .filter_map(|p| p.property_modifier())
                .filter(|&(p, _)| p == stat)
                .map(|(_, amount)| amount)
                .sum();
            let from_columns: f32 = world
                .rules
                .tables
                .item_stat_properties
                .iter()
                .filter(|&(_, &p)| p == stat)
                .map(|(&column, _)| {
                    world
                        .rules
                        .tables
                        .item_stat_value(item.base_item, item.material, column)
                })
                .sum();
            let drop = before[k] - after[k];
            assert!(
                (drop - (from_properties + from_columns)).abs() < 1e-3,
                "slot {slot} ({}): stat {stat} drops {drop}, the item gives {}",
                item.resref,
                from_properties + from_columns
            );
        }
        world
            .rules
            .creatures
            .get_mut(&pc)
            .expect("the hero")
            .inventory
            .equip(item_id, slot);
        let back: Vec<f32> = stats.iter().map(|&s| world.rules.modifier(pc, s)).collect();
        assert!(
            back.iter().zip(&before).all(|(b, a)| (b - a).abs() < 1e-3),
            "slot {slot} comes back on"
        );
    }
}

/// Real data (pass 390): which restored effects the script removers now leave alone. Loads every real slot and counts
/// the effects that stay on a creature after the restore with the engine's duration types 4 to 6 (a worn item's bonus or
/// visual, the kept death effect), by type; and checks that no injury (ability 500000 to 500100) carries one, since the
/// injury cures remove them with `RemoveEffect`, which would skip such an effect (0x7a0c90).
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn restored_effects_with_item_bound_durations_are_never_injuries() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let slots: Vec<u32> = std::env::var("DAO_SLOTS")
        .ok()
        .map(|v| v.split(',').filter_map(|n| n.trim().parse().ok()).collect())
        .unwrap_or_else(|| (1..=21).collect());
    let (mut bound, mut injuries, mut injuries_bound) = (0usize, 0usize, 0usize);
    for slot in slots {
        let bytes = std::fs::read(
            saves_dir()
                .join(format!("Slot_{slot}"))
                .join("savegame.das"),
        )
        .expect("read the save");
        let restore = restore_from_tree(&das::parse(&bytes).expect("parse")).expect("restore");
        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let pc = world.create_fake_pc();
        world.enter_module_from_save(pc);
        world.restore_plots_and_variables(&restore);
        let node = campaign.area_node(&restore.area).expect("the area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
        world.enter_area(&area).expect("enter the area");
        world.apply_restore(pc, &restore).expect("apply");
        let mut by_type = std::collections::BTreeMap::new();
        for creature in world.rules.creatures.values() {
            for e in creature.effects.active() {
                if e.spec.is_item_bound() {
                    bound += 1;
                    *by_type
                        .entry((e.spec.kind, e.spec.engine_duration, e.spec.ability_id))
                        .or_insert(0usize) += 1;
                }
                if (500_001..500_100).contains(&e.spec.ability_id) {
                    injuries += 1;
                    injuries_bound += e.spec.is_item_bound() as usize;
                }
            }
        }
        println!(
            "slot {slot}: item-bound effects kept (type, duration, ability) -> count: {by_type:?}"
        );
    }
    println!("item-bound effects kept: {bound}; injuries: {injuries}, of them item-bound: {injuries_bound}");
    assert_eq!(injuries_bound, 0, "an injury is a permanent (3) effect");
}

/// Real data (pass 485): a rune taken out of a worn item lowers the modifier its bonus feeds, and putting it back
/// restores it. The hero's axe in Slot_1 holds three runes; the Dweomer rune's +10 spell resistance is one of them.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn a_rune_taken_out_and_put_back_changes_the_worn_bonus() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let bytes =
        std::fs::read(saves_dir().join("Slot_1").join("savegame.das")).expect("read the save");
    let restore = restore_from_tree(&das::parse(&bytes).expect("parse")).expect("restore");
    let mut world = World::new(Arc::clone(&rm));
    world.set_resource_names(&names);
    world.set_perception(false);
    let pc = world.create_fake_pc();
    world.enter_module_from_save(pc);
    world.restore_plots_and_variables(&restore);
    let node = campaign.area_node(&restore.area).expect("the area node");
    let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
    world.enter_area(&area).expect("enter the area");
    world.apply_restore(pc, &restore).expect("apply");
    let axe = world
        .rules
        .creatures
        .get(&pc)
        .expect("the hero")
        .inventory
        .equipped
        .values()
        .copied()
        .find(|&item| {
            world.item_runes(item).len() == world.rune_slot_count(item)
                && world.rune_slot_count(item) == 3
        })
        .expect("a worn item with every rune slot full");
    let full = world.rules.modifier(pc, 52);
    let taken = world.remove_rune(axe, 0).expect("the first rune");
    assert_eq!(world.item_runes(axe).len(), 2);
    assert!(
        world.rules.modifier(pc, 52) < full,
        "the rune's bonus leaves the hero"
    );
    assert!(world.insert_rune(axe, &taken));
    assert!(!world.insert_rune(axe, &taken), "the slots are full again");
    assert_eq!(world.rules.modifier(pc, 52), full);
}
