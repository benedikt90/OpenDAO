//! The derived plot flags (index 256 and up) of every plot with a defined script, read from real saves.
//!
//! A derived flag is computed by its plot's script (`script::funcs_plot::plot_flag_value`). The saves
//! store the flags the game had set, derived ones included, so a derived flag the port answers should
//! match the save's bit for it. The test reports every derived flag with its value and the save's bit,
//! and fails on a script error (a VM error or a stack overflow would show here).
//!
//! Ignored: needs `DAO_PATH` (the install) and the real saves (`DAO_SAVES`, default the sample folder in
//! the cache). Run: `DAO_PATH=... cargo test -p dragonage --release --test derived_flags_real -- --ignored --nocapture`.

use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use aurora::filetype;
use dragonage::area::load_area;
use dragonage::campaign::Campaign;
use dragonage::das;
use dragonage::plot::Plot;
use dragonage::save_session::restore_from_tree;
use dragonage::script::funcs_plot::{plot_flag_value, DERIVED_FLAG_BASE};
use dragonage::world::World;

/// The plots with a defined script (`*defined*`, the `_cond` variants included) in the install.
const DEFINED_PLOTS: &[&str] = &[
    "bdcpt_defined_cond",
    "bdnpt_defined",
    "genpt_alistair_defined",
    "genpt_dog_defined",
    "genpt_leliana_defined",
    "genpt_loghain_defined",
    "genpt_morrigan_defined",
    "genpt_oghren_defined",
    "genpt_shale_defined",
    "genpt_sten_defined",
    "genpt_zevran_defined",
    "lotpt_defined",
    "orzpt_defined",
    "prept_defined_cond",
];

/// The saves to read: the Ostagar save (Slot_2) and two later ones.
const SLOTS: &[u32] = &[2, 12, 17];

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
fn derived_flags_of_every_defined_plot_read_from_the_saves() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let saves = saves_dir();
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let plo = filetype::from_extension("plo").expect("the plo type");

    let mut mismatches = Vec::new();
    let mut evaluated = 0usize;
    for &slot in SLOTS {
        let bytes = std::fs::read(saves.join(format!("Slot_{slot}")).join("savegame.das"))
            .expect("read the save");
        let root = das::parse(&bytes).expect("parse the save");
        let restore = restore_from_tree(&root).expect("restore");
        let party: Vec<&str> = restore
            .companions
            .iter()
            .map(|m| m.template.as_str())
            .collect();
        eprintln!("slot {slot:>2} companions in the save: {party:?}");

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

        for &resref in DEFINED_PLOTS {
            // The plot files are named plt_<name>.plo
            let data = rm
                .get(&format!("plt_{resref}"), plo)
                .unwrap_or_else(|e| panic!("{resref}: {e:#}"));
            let plot = Plot::parse(&data).unwrap_or_else(|e| panic!("{resref}: {e:#}"));
            for entry in &plot.entries {
                if entry.guid.is_empty() || entry.script.is_empty() {
                    continue;
                }
                let saved_bits: Vec<i64> = restore
                    .plots
                    .iter()
                    .find(|(guid, _)| guid.eq_ignore_ascii_case(&entry.guid))
                    .map(|(_, bits)| bits.clone())
                    .unwrap_or_default();
                for flag in entry.flags.iter().filter(|f| f.id >= DERIVED_FLAG_BASE) {
                    let derived = plot_flag_value(&mut world, &entry.guid, flag.id);
                    let saved = saved_bits.contains(&flag.id);
                    evaluated += 1;
                    eprintln!(
                        "slot {slot:>2} {resref:<26} {:>4} {:<52} derived {derived:<5} save {saved}",
                        flag.id, flag.name
                    );
                    if derived != saved {
                        mismatches.push(format!(
                            "slot {slot}: {resref} {} {}: derived {derived}, save {saved}",
                            flag.id, flag.name
                        ));
                    }
                }
            }
        }
        let errors = &world.stats().errors;
        assert!(
            errors.is_empty(),
            "slot {slot}: script errors while reading the derived flags:\n{}",
            errors.join("\n")
        );
    }
    eprintln!(
        "{evaluated} derived flags evaluated, {} differ from the saves",
        mismatches.len()
    );
    for mismatch in &mismatches {
        eprintln!("MISMATCH {mismatch}");
    }
    assert!(
        evaluated > 0,
        "no derived flag was found in the defined plots"
    );
}
