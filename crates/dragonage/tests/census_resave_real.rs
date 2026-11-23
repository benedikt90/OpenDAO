//! The census chains' end saves, loaded, written, loaded and written again (pass 703). `scripts/census_resave.py` copies
//! the end save of every census scenario that writes one into a folder (`DAO_RESAVE_DIR`, one `NAME/savegame.das` per
//! scenario). For each, this test loads A as a load does (module, plots, area, restore), writes B (as the front end's
//! save path does: `snapshot` then `compact_ids`), loads B, writes C, and leaves `resave1.das` (B) and `resave2.das`
//! (C) beside A. B against C is compared leaf by leaf here, in the order the writer gives (no play between, so nothing
//! may differ); A against B is `census_resave.py`'s diff (it matches list entries by identity, as `save_diff.py`
//! does). A scenario that does not load prints `RESAVE name FAIL reason` and the test goes on.
//!
//! Ignored: needs `DAO_PATH` (the install) and `DAO_RESAVE_DIR`. Run:
//! `DAO_PATH=... DAO_RESAVE_DIR=... cargo test --release -p dragonage --test census_resave_real -- --ignored --nocapture`.
//! `ONLY=a,b` limits it to the named scenarios.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aurora::gff4_write::{Record, Value};
use aurora::resman::ResMan;
use dragonage::area::load_area;
use dragonage::campaign::Campaign;
use dragonage::das;
use dragonage::save_session::restore_from_tree;
use dragonage::save_snapshot::{compact_ids, played_seconds_of, Clock};
use dragonage::world::World;

/// Every leaf of `record` by its path (labels and list indices), as text: the value, with floats by their bits.
fn leaves(record: &Record, path: &str, generic: bool, out: &mut BTreeMap<String, String>) {
    for (label, value) in record.fields() {
        // A generic's entries are numbered by index: they are list positions, not fields
        let here = if generic {
            format!("{path}[{label}]")
        } else {
            format!("{path}/{label}")
        };
        match value {
            Value::Struct(r) => leaves(r, &here, false, out),
            Value::Generic(r) => leaves(r, &here, true, out),
            Value::List(_, items) => {
                out.insert(format!("{here}#len"), items.len().to_string());
                for (i, item) in items.iter().enumerate() {
                    match item {
                        Value::Struct(r) | Value::Generic(r) => {
                            leaves(r, &format!("{here}[{i}]"), false, out)
                        }
                        other => {
                            out.insert(format!("{here}[{i}]"), format!("{other:?}"));
                        }
                    }
                }
            }
            other => {
                out.insert(here, format!("{other:?}"));
            }
        }
    }
}

/// The path with its list indices dropped: the kind of field.
fn kind(path: &str) -> String {
    let mut out = String::new();
    let mut skip = false;
    for c in path.chars() {
        match c {
            '[' => skip = true,
            ']' => skip = false,
            _ if !skip => out.push(c),
            _ => {}
        }
    }
    out
}

/// A load of the save at `path` in a fresh world, written as the front end writes a save.
fn resave(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    campaign: &Campaign,
    path: &Path,
) -> Result<(Record, Record), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read: {e}"))?;
    let root = das::parse(&bytes).map_err(|e| format!("parse: {e}"))?;
    let mut restore = restore_from_tree(&root).map_err(|e| format!("restore: {e}"))?;
    restore.played_seconds = restore.played_seconds.or_else(|| played_seconds_of(path));
    let mut world = World::new(Arc::clone(rm));
    world.set_resource_names(names);
    world
        .load_module(campaign)
        .map_err(|e| format!("module: {e}"))?;
    let pc = world.create_fake_pc();
    world.enter_module_from_save(pc);
    world.restore_plots_and_variables(&restore);
    let node = campaign
        .area_node(&restore.area)
        .ok_or_else(|| format!("no area node {}", restore.area))?;
    let area = load_area(rm, &node.area, &node.environment).map_err(|e| format!("area: {e}"))?;
    world
        .enter_area_from_save(&area)
        .map_err(|e| format!("enter: {e}"))?;
    let warnings = world
        .apply_restore(pc, &restore)
        .map_err(|e| format!("apply: {e}"))?;
    for warning in warnings.iter().take(3) {
        println!(
            "RESAVE_WARN {} ({} in all): {warning}",
            path.display(),
            warnings.len()
        );
    }
    // As `load_world` and `Play::new` set the hero: its blueprint, and (after the restore) the place the save has it at
    if let Some(hero) = world.object_mut(pc) {
        hero.resref = restore.hero.template.clone();
        hero.position = restore.hero.position;
        hero.orientation = restore.hero.orientation;
    }
    let seconds = world.played_seconds();
    let tree = world
        .snapshot(Clock { seconds })
        .map_err(|e| format!("snapshot: {e}"))?;
    let display_area = dragonage::hud_backend::HudArea::new(rm, &area).name;
    let hero = world.object(pc).map_or("", |o| o.display_name()).to_owned();
    let met = world.slot_metadata(&display_area, &hero, Clock { seconds });
    Ok((compact_ids(&tree), met))
}

#[test]
#[ignore = "needs DAO_PATH (the install) and DAO_RESAVE_DIR (census_resave.py's copies)"]
fn every_census_end_save_survives_a_load_and_a_save() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let dir = PathBuf::from(std::env::var("DAO_RESAVE_DIR").expect("set DAO_RESAVE_DIR"));
    let only: Vec<String> = std::env::var("ONLY")
        .unwrap_or_default()
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let campaigns = dragonage::campaigns::Campaigns::discover(&game);
    let campaign = campaigns
        .campaign("Single Player")
        .expect("read the campaign");
    let (rm, names) = campaigns
        .mount(&game, campaign)
        .expect("mount the player's campaign");
    let rm = Arc::new(rm);
    let mut scenarios: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("DAO_RESAVE_DIR")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("savegame.das").is_file())
        .collect();
    scenarios.sort();
    // kind of field -> (leaves that differ, first scenario)
    let mut table: BTreeMap<String, (usize, String, String)> = BTreeMap::new();
    let (mut ok, mut failed) = (0, 0);
    for folder in scenarios {
        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        if !only.is_empty() && !only.contains(&name) {
            continue;
        }
        let a = folder.join("savegame.das");
        let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (b, b_met) = resave(&rm, &names, campaign, &a)?;
            let b_path = folder.join("resave1.das");
            std::fs::write(
                &b_path,
                das::write(&b).map_err(|e| format!("write B: {e}"))?,
            )
            .map_err(|e| format!("write B: {e}"))?;
            let b_meta = das::write_met(&b_met).map_err(|e| format!("encode B metadata: {e}"))?;
            std::fs::write(b_path.with_added_extension("met"), &b_meta)
                .map_err(|e| format!("write B metadata: {e}"))?;
            let b_back = das::parse(&std::fs::read(&b_path).unwrap())
                .map_err(|e| format!("parse B: {e}"))?;
            let (c, c_met) = resave(&rm, &names, campaign, &b_path)?;
            let c_meta = das::write_met(&c_met).map_err(|e| format!("encode C metadata: {e}"))?;
            std::fs::write(folder.join("resave2.das.met"), &c_meta)
                .map_err(|e| format!("write C metadata: {e}"))?;
            if b_meta != c_meta {
                return Err("the second save changed the save-browser metadata".to_owned());
            }
            let c_path = folder.join("resave2.das");
            std::fs::write(
                &c_path,
                das::write(&c).map_err(|e| format!("write C: {e}"))?,
            )
            .map_err(|e| format!("write C: {e}"))?;
            let c_back = das::parse(&std::fs::read(&c_path).unwrap())
                .map_err(|e| format!("parse C: {e}"))?;
            Ok::<_, String>((b_back, c_back))
        }));
        match attempt {
            Ok(Ok((b, c))) => {
                let (mut lb, mut lc) = (BTreeMap::new(), BTreeMap::new());
                leaves(&b, "", false, &mut lb);
                leaves(&c, "", false, &mut lc);
                let mut differing = 0;
                for path in lb
                    .keys()
                    .chain(lc.keys().filter(|key| !lb.contains_key(*key)))
                {
                    if lb.get(path) != lc.get(path) {
                        differing += 1;
                        let shown = |m: &BTreeMap<String, String>| {
                            m.get(path).cloned().unwrap_or_else(|| "-".into())
                        };
                        let example = format!("{path}: {} -> {}", shown(&lb), shown(&lc));
                        let entry = table
                            .entry(kind(path))
                            .or_insert((0, name.clone(), example));
                        entry.0 += 1;
                    }
                }
                println!("RESAVE {name} ok, B against C: {differing} leaves differ");
                ok += 1;
            }
            Ok(Err(reason)) => {
                println!("RESAVE {name} FAIL {reason}");
                failed += 1;
            }
            Err(_) => {
                println!("RESAVE {name} FAIL panic");
                failed += 1;
            }
        }
    }
    println!("RESAVE total {ok} ok, {failed} failed");
    assert!(
        ok > 0 && failed == 0,
        "every selected fixture must load and save"
    );
    for (kind, (count, first, example)) in &table {
        println!("RESAVE_DIFF {count:6} {kind} first in {first}, e.g. {example}");
    }
    assert!(table.is_empty(), "a second save without play changed state");
}
