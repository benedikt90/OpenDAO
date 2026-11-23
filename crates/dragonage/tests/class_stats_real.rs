//! The class row's Attack and Defense, read from the install's `cla_data`, and the 21 real saves.
//!
//! The saves store each creature's property bases. A creature's Attack (property 9) and Defense (property 10)
//! bases are one constant per class at every level (Warrior 60 and 45, Rogue 55 and 50, Mage 50 and 40), and the
//! port's derived values must match them: `cla_data`'s BaseAttack and BaseDefense (pass 42, the coordinator's
//! column check). The creation scripts set those bases to 0 (SELECT_RACE), so the port clears them for a new hero
//! (`World::clear_class_derived_bases`), and the derived values apply.
//!
//! Ignored: needs `DAO_PATH` (the install) and, for the saves, `DAO_SAVES` (default: the sample folder in the cache).
//! Run: `DAO_PATH=... cargo test -p dragonage --release --test class_stats_real -- --ignored --nocapture`.

use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use aurora::gff4_write::Value;
use dragonage::das::{self, label};
use dragonage::rules::stats::PROPERTY_BASE;
use dragonage::rules::tables::{ATTACK, DEFENSE};
use dragonage::world::World;

/// The saved Attack and Defense bases by `cla_data` class id (1 warrior, 2 mage, 3 rogue).
const SAVED: &[(i32, f32, f32)] = &[(1, 60.0, 45.0), (2, 50.0, 40.0), (3, 55.0, 50.0)];

fn game_dir() -> PathBuf {
    PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"))
}

fn world() -> World {
    let (rm, names) = index_dao_with_names(&game_dir()).expect("index the install");
    let mut world = World::new(Arc::new(rm));
    world.set_resource_names(&names);
    world
}

#[test]
#[ignore = "needs DAO_PATH (the install)"]
fn a_new_hero_takes_the_class_rows_attack_and_defense_at_every_level() {
    let mut world = world();
    for &(class, attack, defense) in SAVED {
        for level in [1, 5, 21] {
            let hero = world.create_fake_pc();
            world.set_player_class(hero, class, level);
            world.clear_class_derived_bases(hero);
            assert_eq!(
                world.creature_property(hero, ATTACK, PROPERTY_BASE),
                attack,
                "class {class} level {level} attack base"
            );
            assert_eq!(
                world.creature_property(hero, DEFENSE, PROPERTY_BASE),
                defense,
                "class {class} level {level} defense base"
            );
        }
    }
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_ports_attack_and_defense_match_the_saves() {
    let dir = std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").expect("HOME");
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        });
    let mut world = world();
    let mut checked = 0;
    for slot in das::list_slots(&dir).expect("the saves folder") {
        let root =
            das::parse(&std::fs::read(&slot.das).expect("read the save")).expect("parse the save");
        let Some(Value::Struct(player)) = root.get(label::SAVEGAME_PLAYERCHAR) else {
            continue;
        };
        let Some(Value::Struct(hero)) = player.get(label::SAVEGAME_PLAYERCHAR_CHAR) else {
            continue;
        };
        let mut creatures = vec![hero];
        if let Some(Value::Struct(party)) = root.get(label::SAVEGAME_PARTYLIST) {
            if let Some(Value::List(_, members)) = party.get(label::SAVEGAME_PARTYPOOLMEMBERS) {
                creatures.extend(members.iter().filter_map(|m| match m {
                    Value::Struct(m) => Some(m),
                    _ => None,
                }));
            }
        }
        for creature in creatures {
            let bases = stat_bases(creature);
            let base = |id: u32| bases.iter().find(|(i, _)| *i == id).map(|(_, b)| *b);
            let (Some(class), Some(level), Some(attack), Some(defense)) =
                (base(27), base(15), base(9), base(10))
            else {
                continue;
            };
            // The playable classes (the Dog and the wolf have classes of their own, with no row here).
            if !(1..=3).contains(&(class as i32)) {
                continue;
            }
            let id = world.create_fake_pc();
            world.set_player_class(id, class as i32, level as i32);
            world.clear_class_derived_bases(id);
            assert_eq!(
                world.creature_property(id, ATTACK, PROPERTY_BASE),
                attack,
                "slot {} class {class} attack base",
                slot.number
            );
            assert_eq!(
                world.creature_property(id, DEFENSE, PROPERTY_BASE),
                defense,
                "slot {} class {class} defense base",
                slot.number
            );
            checked += 1;
        }
    }
    assert!(checked > 100, "only {checked} creatures checked");
}

/// A creature's stat bases by property index, from its `CREATURE_STATS` list (label 16350 is a generic keyed by index).
fn stat_bases(creature: &aurora::gff4_write::Record) -> Vec<(u32, f32)> {
    let mut out = Vec::new();
    let Some(Value::Struct(stats) | Value::Generic(stats)) =
        creature.get(label::SAVEGAME_CREATURE_STATS)
    else {
        return out;
    };
    let Some(Value::Struct(list) | Value::Generic(list)) = stats.get(label::SAVEGAME_STATLIST)
    else {
        return out;
    };
    for (_, entry) in list.fields() {
        let (Value::Struct(e) | Value::Generic(e)) = entry else {
            continue;
        };
        let index = match e.get(label::SAVEGAME_STATPROPERTY_INDEX) {
            Some(Value::Sint32(v)) => *v as u32,
            Some(Value::Uint32(v)) => *v,
            Some(Value::Uint16(v)) => u32::from(*v),
            Some(Value::Sint16(v)) => *v as u32,
            _ => continue,
        };
        if let Some(Value::Float32(b)) = e.get(label::SAVEGAME_STATPROPERTY_BASE) {
            out.push((index, *b));
        }
    }
    out
}

/// The growth terms (progression G17, pass 590): the party's saved Health (7) and Mana or Stamina (8) bases against
/// the class row's `BaseHealth + HealthPerLevel * (level - 1)` and `BaseManaStamina + DepletableProgression * (level - 1)`
/// (what `derived_base` gives a creature with no base set). Prints the hits and every miss with its creature.
/// Companions and the hero are in the saves with levels 1 to 20, so the per-level terms are exercised. All 302 bases of
/// the hero and companions match (and the dog's, wolf's and others are skipped: classes 1 to 3 only). The summoned
/// `animated_dead` (warrior class, levels 12 to 15) holds 0.9 of the row's health and 0.75 of its pool: the spell's
/// own scaling (its script sets them), not a growth term, so it is left out.
#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn the_class_growth_terms_match_the_saved_health_and_pool_bases() {
    let dir = std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").expect("HOME");
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        });
    let (rm, _) = index_dao_with_names(&game_dir()).expect("index the install");
    let tables = dragonage::rules::tables::Tables::load(&rm);
    let (mut hits, mut misses) = (0, Vec::new());
    for slot in das::list_slots(&dir).expect("the saves folder") {
        let root =
            das::parse(&std::fs::read(&slot.das).expect("read the save")).expect("parse the save");
        let Some(Value::Struct(player)) = root.get(label::SAVEGAME_PLAYERCHAR) else {
            continue;
        };
        let Some(Value::Struct(hero)) = player.get(label::SAVEGAME_PLAYERCHAR_CHAR) else {
            continue;
        };
        let mut creatures = vec![hero];
        if let Some(Value::Struct(party)) = root.get(label::SAVEGAME_PARTYLIST) {
            if let Some(Value::List(_, members)) = party.get(label::SAVEGAME_PARTYPOOLMEMBERS) {
                creatures.extend(members.iter().filter_map(|m| match m {
                    Value::Struct(m) => Some(m),
                    _ => None,
                }));
            }
        }
        for creature in creatures {
            let bases = stat_bases(creature);
            let base = |id: u32| bases.iter().find(|(i, _)| *i == id).map(|(_, b)| *b);
            let (Some(class), Some(level), Some(health), Some(pool)) =
                (base(27), base(15), base(7), base(8))
            else {
                continue;
            };
            if matches!(creature.get(label::TEMPLATERESREF), Some(Value::String(s)) if s.starts_with("animated_dead"))
            {
                continue;
            }
            let Some(row) = tables.class(class as i32) else {
                continue;
            };
            if !(1..=3).contains(&(class as i32)) {
                continue;
            }
            let steps = level - 1.0;
            let want_health = row.base_health + row.health_per_level * steps;
            let want_pool = row.base_mana_stamina + row.depletable_progression * steps;
            for (what, saved, want) in [("health", health, want_health), ("pool", pool, want_pool)]
            {
                if (saved - want).abs() < 0.01 {
                    hits += 1;
                } else {
                    misses.push(format!(
                        "slot {} {} class {class} level {level} {what}: saved {saved}, class row {want}",
                        slot.number,
                        match creature.get(label::TEMPLATERESREF) {
                            Some(Value::String(s)) => s.as_str(),
                            _ => "hero",
                        }
                    ));
                }
            }
        }
    }
    println!("{hits} bases match, {} differ", misses.len());
    for miss in misses.iter().take(40) {
        println!("MISS {miss}");
    }
    assert!(
        misses.is_empty() && hits > 250,
        "{hits} hits, misses {misses:?}"
    );
}
