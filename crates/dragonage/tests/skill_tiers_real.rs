//! The `gen00pt_skills` tier flags (`GEN_PERSUADE_LOW..VERY_HIGH` 287-290, `GEN_INTIMIDATE_*` and the other skills)
//! that persuade, intimidate and the other skill-gated replies test. They are derived flags (index 0x80 and up): the
//! plot's script answers a GET_PLOT with the hero's skill rank, and the saves store none of them (all zero in
//! Slot_2, whose hero has the persuade abilities 100011-100013). So there is no setter to port: the port answers
//! them through `plot_flag_value` like any derived flag. This test prints every flag of the plot per save, next to the
//! hero's skill abilities, and asserts that the persuade tiers follow the ranks.
//!
//! Ignored: needs `DAO_PATH` and the real saves (`DAO_SAVES`, default the sample folder in the cache).
//! Run: `DAO_PATH=... cargo test -p dragonage --release --test skill_tiers_real -- --ignored --nocapture`.

use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use aurora::filetype;
use dragonage::area::load_area;
use dragonage::campaign::Campaign;
use dragonage::das;
use dragonage::plot::Plot;
use dragonage::save_session::restore_from_tree;
use dragonage::script::funcs_plot::plot_flag_value;
use dragonage::world::World;

/// The persuade skill: its ranks are the abilities 100011..100014, its tiers the flags 287..290.
const PERSUADE_FLAG: i64 = 287;
const PERSUADE_ABILITY: i32 = 100011;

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
fn the_persuade_tiers_follow_the_heros_ranks() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let saves = saves_dir();
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let plo = filetype::from_extension("plo").expect("the plo type");
    let data = rm.get("plt_gen00pt_skills", plo).expect("the skills plot");
    let plot = Plot::parse(&data).expect("parse the skills plot");
    let entry = plot.entries.first().expect("the plot's entry");

    for slot in [2u32, 12, 17] {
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
        let node = campaign.area_node(&restore.area).expect("the area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("load the area");
        world.enter_area(&area).expect("enter the area");
        world
            .apply_restore(pc, &restore)
            .expect("apply the restore");

        let abilities = &restore.hero.abilities;
        let ranks = (0..4)
            .filter(|n| abilities.contains(&(PERSUADE_ABILITY + n)))
            .count() as i64;
        let mut line = String::new();
        for flag in &entry.flags {
            let on = plot_flag_value(&mut world, &entry.guid, flag.id);
            if on {
                line.push_str(&format!(" {}={}", flag.name, flag.id));
            }
        }
        eprintln!(
            "slot {slot}: hero abilities {abilities:?}; persuade ranks {ranks}; tiers on:{line}"
        );
        for tier in 0..4 {
            let on = plot_flag_value(&mut world, &entry.guid, PERSUADE_FLAG + tier);
            assert_eq!(
                on,
                tier < ranks,
                "slot {slot}: persuade tier {tier} with {ranks} ranks"
            );
        }
        assert!(
            world.stats().errors.is_empty(),
            "{:?}",
            world.stats().errors
        );
    }
}
