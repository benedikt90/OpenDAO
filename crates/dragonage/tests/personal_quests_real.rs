//! The companions' personal-quest plots (`genpt_<name>_main`) read from real saves: every flag, the stored bits as
//! the save holds them and the derived flags (index 0x80 and up) as the plot's script answers them. The camp talk
//! (`party_camp`) offers a quest start when its flag is true, e.g. `genpt_leliana_main` 256
//! `LELIANA_MAIN_READY_TO_TALK_ABOUT_ORLAIS`. Those flags are derived, so there is no setter: the script reads other
//! plots' flags. `GUIDS` (env, `guid:flag,guid:flag`) names the plots a script reads.
//!
//! Ignored: needs `DAO_PATH` and the real saves (`DAO_SAVES`, default the sample folder in the cache).
//! Run: `DAO_PATH=... PLOTS=genpt_leliana_main,genpt_alistair_main SLOTS=5 GUIDS=F946F721D12446098F911F45F196CDE8:0 \
//!   cargo test -p dragonage --release --test personal_quests_real -- --ignored --nocapture`.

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
fn the_personal_quest_flags_of_the_saves() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let cif = game.join("modules/single player/singleplayer.cif");
    let campaign = Campaign::read(&cif, None, "").expect("read the campaign");
    let plo = filetype::from_extension("plo").expect("the plo type");
    let plots: Vec<Plot> = names
        .iter()
        .filter(|(_, ty)| *ty == plo)
        .filter_map(|(name, _)| rm.get(name, plo).ok().and_then(|d| Plot::parse(&d).ok()))
        .collect();
    let list = |var: &str, default: &str| -> Vec<String> {
        std::env::var(var)
            .unwrap_or_else(|_| default.into())
            .split(',')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    };
    for spec in list("GUIDS", "") {
        let (guid, flag) = spec.split_once(':').expect("guid:flag");
        let flag: i64 = flag.parse().expect("flag");
        for plot in &plots {
            for entry in plot
                .entries
                .iter()
                .filter(|e| e.guid.eq_ignore_ascii_case(guid))
            {
                let name = entry
                    .flags
                    .iter()
                    .find(|f| f.id == flag)
                    .map_or("?", |f| f.name.as_str());
                eprintln!("guid {guid} = {} flag {flag} {name}", entry.resref);
            }
        }
    }
    let saves = saves_dir();
    for slot in list("SLOTS", "5") {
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
        for spec in list("GUIDS", "") {
            let (guid, flag) = spec.split_once(':').expect("guid:flag");
            let flag: i64 = flag.parse().expect("flag");
            eprintln!(
                "slot {slot} {spec} = {}",
                plot_flag_value(&mut world, guid, flag)
            );
        }
        for want in list("PLOTS", "genpt_leliana_main") {
            for plot in &plots {
                for entry in plot
                    .entries
                    .iter()
                    .filter(|e| e.resref.eq_ignore_ascii_case(&want))
                {
                    let mut on = String::new();
                    for flag in &entry.flags {
                        let value = plot_flag_value(&mut world, &entry.guid, flag.id);
                        let kind = if flag.id >= DERIVED_FLAG_BASE {
                            "d"
                        } else {
                            "s"
                        };
                        if value {
                            on.push_str(&format!(" {}{}={}", kind, flag.id, flag.name));
                        }
                    }
                    eprintln!("slot {slot} {want} on:{on}");
                }
            }
        }
        assert!(
            world.stats().errors.is_empty(),
            "{:?}",
            world.stats().errors
        );
    }
}
