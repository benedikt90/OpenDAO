//! No dead creature does anything after a real save loads (todo-inventory 2b.10).
//!
//! For each save, the creatures the restored world holds as dead (`World::is_dead`, set by the restore from the save's
//! zero health or its kept death effect) must not run a command, perceive or be perceived, swing, or be named by another
//! creature's queued attack or swing. The check runs at the load and again after `TICKS` ticks (0.1 s each), and a
//! creature that is dead at the load must still be dead after the ticks.
//!
//! Ignored: needs `DAO_PATH` (the install) and the saves (`DAO_SAVES`: each `Slot_N` folder with a `savegame.das`;
//! default the sample folder in the cache). The gate runs it on a scratch copy of `resave/port_saves`. Run:
//! `DAO_PATH=... DAO_SAVES=... cargo test -p dragonage --release --test dead_on_load_real -- --ignored --nocapture`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use dragonage::area::load_area;
use dragonage::campaign::Campaign;
use dragonage::das;
use dragonage::death::Activity;
use dragonage::save_session::restore_from_tree;
use dragonage::world::{object_type, World};
use nwscript::ObjectId;

/// Ticks run after the load, at 0.1 s each.
const TICKS: usize = 200;

fn saves_dir() -> PathBuf {
    std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").expect("HOME");
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        })
}

/// The slots of `dir` that hold a `savegame.das`, by number, with the file's path.
fn slots(dir: &Path) -> Vec<(u32, PathBuf)> {
    let mut out: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)
        .expect("read the saves folder")
        .filter_map(|entry| {
            let folder = entry.ok()?.path();
            let slot = folder
                .file_name()?
                .to_str()?
                .strip_prefix("Slot_")?
                .parse()
                .ok()?;
            let file = folder.join("savegame.das");
            file.is_file().then_some((slot, file))
        })
        .collect();
    out.sort_unstable();
    out
}

/// The dead creatures of the area (the party is not among them).
fn dead_creatures(world: &World, pc: ObjectId) -> Vec<ObjectId> {
    world
        .area_instances()
        .into_iter()
        .filter(|&id| {
            id != pc
                && world
                    .object(id)
                    .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
                && world.is_dead(id)
        })
        .collect()
}

/// Record each dead creature that still runs, perceives, is perceived, swings or is attacked, at `when`.
fn check(world: &World, dead: &[ObjectId], slot: u32, when: &str, failures: &mut Vec<String>) {
    for &id in dead {
        let name = world
            .object(id)
            .map(|o| o.resref.clone())
            .unwrap_or_default();
        if !world.is_dead(id) {
            failures.push(format!(
                "slot {slot} {when}: {name} ({id:?}) is no longer dead"
            ));
        }
        let activity = world.activity(id);
        if activity != Activity::default() {
            failures.push(format!(
                "slot {slot} {when}: dead {name} ({id:?}) has {activity:?}"
            ));
        }
    }
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn dead_creatures_do_nothing_after_each_real_load() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let saves = saves_dir();
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let mut failures = Vec::new();
    let (mut checked, mut living_total, mut living_active) = (0, 0, 0);
    for (slot, file) in slots(&saves) {
        let bytes = std::fs::read(&file).expect("read the save");
        let restore =
            restore_from_tree(&das::parse(&bytes).expect("parse the save")).expect("restore");
        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(&names);
        world.load_module(&campaign).expect("load the module");
        let pc = world.create_fake_pc();
        world.enter_module_from_save(pc);
        world.restore_plots_and_variables(&restore);
        let node = campaign
            .area_node(&restore.area)
            .unwrap_or_else(|| panic!("slot {slot}: no area node {}", restore.area));
        let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
        world.enter_area_from_save(&area).expect("enter the area");
        world
            .apply_restore(pc, &restore)
            .expect("apply the restore");

        let dead = dead_creatures(&world, pc);
        let recorded = restore
            .creatures
            .iter()
            .filter(|c| c.current_health.is_some_and(|h| h <= 0.0))
            .count();
        eprintln!(
            "slot {slot:>3} {:<28} dead {:>3} (zero-health records {recorded:>3})",
            restore.area,
            dead.len()
        );
        checked += dead.len();
        check(&world, &dead, slot, "at the load", &mut failures);
        for _ in 0..TICKS {
            world.tick(0.1);
        }
        check(&world, &dead, slot, "after the ticks", &mut failures);
        // The control: the living creatures do something, so an empty activity for the dead is not the probe's blindness.
        for id in world.area_instances() {
            let living = id != pc
                && world
                    .object(id)
                    .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
                && !world.is_dead(id);
            if living && world.activity(id) != Activity::default() {
                living_active += 1;
            }
            living_total += living as usize;
        }
    }
    eprintln!("{checked} dead creatures checked; {living_active} of {living_total} living creatures show activity");
    assert!(
        living_active > 0,
        "the probe sees no activity in any living creature"
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
