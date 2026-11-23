//! What the skills do (pass 590): each skill's rank abilities in the 21 real saves against what the saves hold of its
//! effect. The tactics rows a creature fills are bounded by its Combat Tactics ranks (100110 to 100113).
//!
//! Ignored: needs the real saves (`DAO_SAVES`, default the sample folder in the cache).
//! Run: `cargo test -p dragonage --release --test skills_real -- --ignored --nocapture`.

use std::path::PathBuf;

use dragonage::das;
use dragonage::save_session::restore_from_tree;

fn saves_dir() -> PathBuf {
    std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").expect("HOME");
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        })
}

/// `exptable`'s Tactics column by level (m2da 164): 2 rows at levels 1 and 2, then 3, 4, 5, 6 and 7 rows from levels 3,
/// 6, 10, 15 and 20.
fn base_rows(level: i32) -> usize {
    match level {
        ..=2 => 2,
        3..=5 => 3,
        6..=9 => 4,
        10..=14 => 5,
        15..=19 => 6,
        _ => 7,
    }
}

/// The rows `sys_chargen` sizes the list to (`SetNumTactics`, 0x6D58): the level's row count plus 1, 2, 4 or 6 for the
/// highest of the Combat Tactics ranks 100110 to 100113 held. Every hero and companion of the 21 saves has exactly
/// that many rows (70 members, levels 5 to 22, ranks 0 to 4), so the rule is the one the saves were made with.
#[test]
#[ignore = "needs the real saves"]
fn tactics_rows_follow_the_level_and_the_combat_tactics_rank() {
    let (mut checked, mut misses) = (0, Vec::new());
    for n in 1..=21 {
        let path = saves_dir().join(format!("Slot_{n}/savegame.das"));
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let r = restore_from_tree(&das::parse(&bytes).unwrap()).unwrap();
        for m in std::iter::once(&r.hero).chain(r.companions.iter()) {
            if m.tactics.is_empty() {
                continue;
            }
            let ranks = (100110..=100113)
                .filter(|a| m.abilities.contains(a))
                .count();
            let bonus = [0, 1, 2, 4, 6][ranks];
            let level = m
                .stats
                .iter()
                .find(|(i, _)| *i == 15)
                .map_or(0.0, |(_, v)| *v) as i32;
            let want = base_rows(level) + bonus;
            checked += 1;
            if m.tactics.len() != want {
                misses.push(format!(
                    "slot {n} {} level {level} ranks {ranks}: {} rows, rule {want}",
                    m.template,
                    m.tactics.len()
                ));
            }
        }
    }
    println!("{checked} members checked, {} differ", misses.len());
    assert!(checked > 60 && misses.is_empty(), "{misses:?}");
}
