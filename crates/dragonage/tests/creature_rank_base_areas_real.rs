//! A placed creature's saved rank against the area file the saves were made with (pass 428).
//!
//! The area loader (`FUN_00683820`, 0x683820) makes every `CreatureList` entry with `FUN_006abdc0` (0x6abdc0): the
//! blueprint is loaded first (vtable +0x1d4, `FUN_006a27b0`), then the creature's vtable +0x5c (`FUN_006c06f0`) reads
//! the entry over it in mode 2. Its `Rank` line is `rank = entry.Rank` when the entry holds an INT field of that
//! name (`FUN_00a37050`, type 5), else the current (blueprint) rank, written through the property's setter
//! (`0x4a97d0`, no clamp). Nothing afterwards changes it except the script routine `SetCreatureRank` (766), which the
//! scripts call with constants only: 100 (the party and its followers), 12 (`creature_core`, the one-hit-kill areas) and
//! a 2 in `spell_modal` and `talent_pet` (summons). No Redcliffe script touches a militia's rank.
//!
//! The 21 real saves were made with the BASE area files (`modules/single player/data/designerareas.erf`), not the
//! patched ones the install holds (`patch/patch001.erf` and `patch003.erf` carry 17 changed `.are` files, among them
//! `arl101ar_redcliffe_night`, whose militia 2, 3, 4 and drunks 1, 3 are `Rank` 1 in the base file and 2 in the
//! patches). The four night creatures that pass 425 found "saved at the blueprint's rank" are therefore the entry's
//! rank in the file the saves came from, and Tomas (`Rank` 2 in both files) is the same rule.
//!
//! Ignored: needs `DAO_PATH` (the install) and the sample saves (`DAO_SAVES`, default: the cache folder).
//! Run: `DAO_PATH=... cargo test -p dragonage --release --test creature_rank_base_areas_real -- --ignored --nocapture`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use aurora::erf::Archive;
use aurora::gff3::Gff3;
use aurora::gff4_write::Value;
use aurora::resman::ResMan;
use dragonage::campaigns::Campaigns;
use dragonage::das::{self, label};
use dragonage::world::World;

const AREA_CREATURES: u32 = 16011;
const CREATURE_RANK: u32 = 16612;

fn game_dir() -> PathBuf {
    PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"))
}

fn saves_dir() -> PathBuf {
    std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").expect("HOME");
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        })
}

/// `designerareas.erf`: the area files of the unpatched game.
fn base_areas(game: &Path) -> Archive {
    Archive::open_path(&game.join("modules/single player/data/designerareas.erf"))
        .expect("designerareas.erf")
}

/// The install's index with the base area archive layered over everything, so the area files are the base ones.
fn index_with_base_areas(game: &Path) -> ResMan {
    let (mut rm, _) = index_dao_with_names(game).expect("index the install");
    rm.add_archive(Arc::new(base_areas(game)), u32::MAX);
    rm
}

/// The `(template, Rank)` of every `CreatureList` entry of an `.are` file's bytes, in file order.
fn entry_ranks(are: &[u8]) -> Vec<(String, i64)> {
    let gff = Gff3::parse_expecting(are, u32::from_be_bytes(*b"ARE ")).expect("ARE");
    let top = gff.top();
    if !top.has_field("CreatureList") {
        return Vec::new();
    }
    top.list("CreatureList")
        .expect("CreatureList")
        .iter()
        .filter_map(|e| {
            let template = e.get_string("TemplateResRef").ok().flatten()?;
            let rank = e.get_sint("Rank").ok().flatten()?;
            Some((template.to_lowercase(), rank))
        })
        .collect()
}

fn int(v: Option<&Value>) -> Option<i64> {
    Some(match v? {
        Value::Uint8(v) => i64::from(*v),
        Value::Sint8(v) => i64::from(*v),
        Value::Uint16(v) => i64::from(*v),
        Value::Sint16(v) => i64::from(*v),
        Value::Uint32(v) => i64::from(*v),
        Value::Sint32(v) => i64::from(*v),
        _ => return None,
    })
}

/// One saved placed-or-spawned creature: `(slot, area resref, template, object id, saved rank)`.
type Saved = (u32, String, String, i64, i64);

/// Every creature record of every area of the saves.
fn saved_creatures(dir: &Path) -> Vec<Saved> {
    let mut out = Vec::new();
    for slot in das::list_slots(dir).expect("the saves folder") {
        let root = das::parse(&std::fs::read(&slot.das).expect("read")).expect("parse");
        let Some(Value::Struct(areas) | Value::Generic(areas)) = root.get(label::SAVEGAME_AREALIST)
        else {
            continue;
        };
        for (_, a) in areas.fields() {
            let (Value::Struct(area) | Value::Generic(area)) = a else {
                continue;
            };
            let Some(Value::String(resref)) = area.get(label::TAG) else {
                continue;
            };
            let Some(Value::List(_, list)) = area.get(AREA_CREATURES) else {
                continue;
            };
            for c in list {
                let (Value::Struct(c) | Value::Generic(c)) = c else {
                    continue;
                };
                let Some(Value::String(template)) = c.get(label::TEMPLATERESREF) else {
                    continue;
                };
                let (Some(id), Some(rank)) = (int(c.get(23)), int(c.get(CREATURE_RANK))) else {
                    continue;
                };
                out.push((
                    slot.number,
                    resref.to_lowercase(),
                    template.to_lowercase(),
                    id,
                    rank,
                ));
            }
        }
    }
    out
}

/// The distinct ranks of each template among an area's entries.
fn rank_sets(entries: &[(String, i64)]) -> BTreeMap<String, BTreeSet<i64>> {
    let mut sets: BTreeMap<String, BTreeSet<i64>> = BTreeMap::new();
    for (t, r) in entries {
        sets.entry(t.clone()).or_default().insert(*r);
    }
    sets
}

/// A saved rank that differs from the entry's: `(slot, area, template, entry rank, saved rank)`.
type Differing = (u32, String, String, i64, i64);

/// Rank counts of the saved placed creatures against an area-file source: `(checked, differing)`. Only templates whose
/// entries in the area all share one rank are checked (a template with two ranks cannot be tied to its entry), and
/// the party's rank 100 and a script-made `.utc` creature (a pool or a summon) are left out.
fn compare(saved: &[Saved], are_of: &dyn Fn(&str) -> Option<Vec<u8>>) -> (usize, Vec<Differing>) {
    let mut cache: BTreeMap<String, BTreeMap<String, BTreeSet<i64>>> = BTreeMap::new();
    let (mut checked, mut differ) = (0, Vec::new());
    for (slot, area, template, _, rank) in saved {
        if template.ends_with(".utc") || *rank == 100 {
            continue;
        }
        let sets = cache.entry(area.clone()).or_insert_with(|| {
            are_of(area)
                .map(|b| rank_sets(&entry_ranks(&b)))
                .unwrap_or_default()
        });
        let Some(ranks) = sets.get(template) else {
            continue;
        };
        if ranks.len() != 1 {
            continue;
        }
        checked += 1;
        let entry = *ranks.iter().next().expect("one rank");
        if entry != *rank {
            differ.push((*slot, area.clone(), template.clone(), entry, *rank));
        }
    }
    (checked, differ)
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn every_saved_placed_creatures_rank_is_its_entry_rank_in_the_base_area_files() {
    let game = game_dir();
    let saved = saved_creatures(&saves_dir());
    assert!(saved.len() > 5000, "only {} creature records", saved.len());
    let rm = index_with_base_areas(&game);
    let are = aurora::filetype::from_extension("are").expect("are");
    let (checked, differ) = compare(&saved, &|area| rm.get(area, are).ok());
    eprintln!(
        "base area files: {checked} placed creature records checked, {} differ",
        differ.len()
    );
    for d in differ.iter().take(30) {
        eprintln!("  differ: {d:?}");
    }
    assert!(checked > 1500, "only {checked} records checked");
    // The entry's rank is the creature's, not the blueprint's: many checked records have an entry rank that is not
    // their blueprint's (up, down, and a blueprint of 0), and all of them were saved at the entry's.
    let utc = aurora::filetype::from_extension("utc").expect("utc");
    let are_cache: std::cell::RefCell<BTreeMap<String, BTreeMap<String, BTreeSet<i64>>>> =
        Default::default();
    let mut instance_only = 0usize;
    for (_, area, template, _, rank) in &saved {
        if template.ends_with(".utc") || *rank == 100 {
            continue;
        }
        let mut cache = are_cache.borrow_mut();
        let sets = cache.entry(area.clone()).or_insert_with(|| {
            rm.get(area, are)
                .map(|b| rank_sets(&entry_ranks(&b)))
                .unwrap_or_default()
        });
        let Some(set) = sets.get(template) else {
            continue;
        };
        if set.len() != 1 {
            continue;
        }
        let blueprint = rm
            .get(template, utc)
            .ok()
            .and_then(|b| Gff3::parse_expecting(&b, u32::from_be_bytes(*b"UTC ")).ok())
            .and_then(|g| g.top().get_sint("Rank").ok().flatten());
        if blueprint.is_some_and(|b| b != *set.iter().next().expect("one")) {
            instance_only += 1;
        }
    }
    eprintln!("{instance_only} of them have an entry rank that is not the blueprint's");
    assert!(
        instance_only > 1000,
        "only {instance_only} records tell the entry from the blueprint"
    );
    assert!(
        differ.is_empty(),
        "{} of {checked} saved ranks differ from the entry's rank in the base area files, for example {:?}",
        differ.len(),
        &differ[..differ.len().min(5)]
    );
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_patched_area_files_do_not_match_the_saves_where_the_patches_changed_a_rank() {
    // The same records against the install's own (patched) files: the night's militia 2 and 4 and drunks 1 and 3
    // (base `Rank` 1, patched 2) are among the differences, so the saves cannot be the patched game's.
    let game = game_dir();
    let saved = saved_creatures(&saves_dir());
    let (rm, _) = index_dao_with_names(&game).expect("index the install");
    let are = aurora::filetype::from_extension("are").expect("are");
    let (checked, differ) = compare(&saved, &|area| rm.get(area, are).ok());
    eprintln!(
        "patched area files: {checked} checked, {} differ",
        differ.len()
    );
    let night: BTreeSet<&str> = differ
        .iter()
        .filter(|d| d.1 == "arl101ar_redcliffe_night")
        .map(|d| d.2.as_str())
        .collect();
    assert_eq!(
        night,
        BTreeSet::from([
            "arl100cr_militia_2",
            "arl100cr_militia_4",
            "arl150cr_drunk_1",
            "arl150cr_drunk_3"
        ]),
        "the night creatures that differ"
    );
    assert!(differ.len() > 100, "{} differences", differ.len());
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn no_saved_redcliffe_undead_is_a_placed_entry() {
    // All 30 undead records of every night save are made by `CreatePool(30, "arl101cr_undead.utc")` in the area
    // script (template `arl101cr_undead.utc`), at the blueprint's rank 2 (a pool creature has no entry). The `.are`'s
    // 18 placed undead (two of them rank 3) were made at the load, in file order, between militia 1 (id 121701) and
    // thug 1 (id 121742): ids 121705 to 121741, two per undead, and none of those is in any save. So the saves say
    // nothing about the placed entries, and the saved base of 171.9 (the class 19 row's 125 + 6 x 11 at level 12,
    // times the rank 2 scale 0.9) is the pool's blueprint rank.
    let saved = saved_creatures(&saves_dir());
    let night: Vec<&Saved> = saved
        .iter()
        .filter(|s| s.1 == "arl101ar_redcliffe_night" && s.2.contains("undead"))
        .collect();
    assert!(night.len() >= 30, "{} undead records", night.len());
    assert!(
        night
            .iter()
            .all(|s| s.2 == "arl101cr_undead.utc" && s.4 == 2),
        "an undead record that is not a pool creature at rank 2"
    );
    let batch = 121705..=121741;
    assert!(
        saved
            .iter()
            .filter(|s| s.1 == "arl101ar_redcliffe_night")
            .all(|s| !batch.contains(&s.3)),
        "a saved night creature in the placed undead's id batch"
    );
    assert!(
        saved
            .iter()
            .any(|s| s.1 == "arl101ar_redcliffe_night" && s.3 == 121701)
            && saved
                .iter()
                .any(|s| s.1 == "arl101ar_redcliffe_night" && s.3 == 121742),
        "the creatures before and after the batch are saved"
    );
}

/// `area` with a hero of `level`, indexed from `rm`.
fn world_in(rm: ResMan, game: &Path, area: &str, level: i32) -> World {
    let (_, names) = index_dao_with_names(game).expect("names");
    let rm = Arc::new(rm);
    let campaigns = Campaigns::discover(game);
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

fn rank_of(world: &World, tag: &str) -> i32 {
    let id = *world
        .objects_with_tag(tag)
        .first()
        .unwrap_or_else(|| panic!("no {tag}"));
    world.creature_rank(id)
}

#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn the_night_squad_has_the_saved_ranks_with_the_base_area_file_and_rank_2_with_the_patched_one() {
    let game = game_dir();
    // The saves' night: the base file. Rank 1 for militia 2 and 4 and drunks 1, 2 and 3, rank 2 for Tomas, as saved.
    let world = world_in(
        index_with_base_areas(&game),
        &game,
        "arl101ar_redcliffe_night",
        19,
    );
    for (tag, saved) in [
        ("arl100cr_militia_2", 1),
        ("arl100cr_militia_4", 1),
        ("arl150cr_drunk_1", 1),
        ("arl150cr_drunk_2", 1),
        ("arl150cr_drunk_3", 1),
        ("arl100cr_militia_1", 1),
        ("arl100cr_militia_5", 1),
        ("arl100cr_tomas", 2),
        ("arl100cr_murdock", 2),
    ] {
        assert_eq!(rank_of(&world, tag), saved, "{tag} (base area file)");
    }
    // The install's own file (patch001 and patch003): the same entries are rank 2.
    let (rm, _) = index_dao_with_names(&game).expect("index the install");
    let world = world_in(rm, &game, "arl101ar_redcliffe_night", 19);
    for tag in [
        "arl100cr_militia_2",
        "arl100cr_militia_4",
        "arl150cr_drunk_1",
        "arl150cr_drunk_3",
        "arl100cr_tomas",
    ] {
        assert_eq!(rank_of(&world, tag), 2, "{tag} (patched area file)");
    }
    for tag in ["arl150cr_drunk_2", "arl100cr_militia_1"] {
        assert_eq!(rank_of(&world, tag), 1, "{tag} (patched area file)");
    }
}
