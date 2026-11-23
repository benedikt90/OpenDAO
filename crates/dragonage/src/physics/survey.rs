//! The planner-wall survey (real data, ignored): which static shapes of an area may be walls for the
//! planner. Numbers are in NOTES.md ('Planner walls: verified vs guessed').
//!
//! Run: `DAO_PATH=... DAO_SAVES=... cargo test --release -p dragonage --lib -- --include-ignored survey --nocapture`.
use std::path::PathBuf;

use aurora::dao::index_dao;

use super::*;
use crate::area::load_area;
use crate::campaigns::Campaigns;
use crate::das;
use crate::save_session::restore_from_tree;

pub(super) const POLICIES: [(&str, WallPolicy); 6] = [
    (
        "old (plan footprint)",
        WallPolicy {
            triangles: true,
            primitives: Footprint::Plan,
            navi_confirms_primitives: false,
            navi_confirms_triangles: false,
        },
    ),
    (
        "band (corrected)",
        WallPolicy {
            triangles: true,
            primitives: Footprint::Band,
            navi_confirms_primitives: false,
            navi_confirms_triangles: false,
        },
    ),
    ("band, NAVI confirms primitives", WallPolicy::LEGACY),
    (
        "band, NAVI confirms all",
        WallPolicy {
            triangles: true,
            primitives: Footprint::Band,
            navi_confirms_primitives: true,
            navi_confirms_triangles: true,
        },
    ),
    (
        "triangles only",
        WallPolicy {
            triangles: true,
            primitives: Footprint::Off,
            navi_confirms_primitives: false,
            navi_confirms_triangles: false,
        },
    ),
    (
        "NAVI only",
        WallPolicy {
            triangles: false,
            primitives: Footprint::Off,
            navi_confirms_primitives: false,
            navi_confirms_triangles: false,
        },
    ),
];

fn saves_dir() -> PathBuf {
    std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .expect("set DAO_SAVES")
}

/// (slot, area, label, position) of every saved hero, companion and living creature.
pub(super) fn saved_positions() -> Vec<(u32, String, String, [f32; 3])> {
    let mut out = Vec::new();
    for slot in 1..=21u32 {
        let bytes = std::fs::read(
            saves_dir()
                .join(format!("Slot_{slot}"))
                .join("savegame.das"),
        )
        .expect("read the save");
        let root = das::parse(&bytes).expect("parse the save");
        let restore = restore_from_tree(&root).expect("restore");
        out.push((
            slot,
            restore.area.clone(),
            "hero".into(),
            restore.hero.position,
        ));
        for m in &restore.companions {
            out.push((slot, restore.area.clone(), "party".into(), m.position));
        }
        if std::env::var_os("SURVEY_DEBUG").is_some() {
            for c in restore.creatures.iter().take(3) {
                eprintln!(
                    "[creature] slot {slot} {} health {:?} active {} at {:?}",
                    c.template, c.current_health, c.active, c.position
                );
            }
        }
        for c in &restore.creatures {
            if c.active != 0 {
                out.push((slot, restore.area.clone(), "creature".into(), c.position));
            }
        }
    }
    out
}

#[test]
#[ignore = "needs DAO_PATH and DAO_SAVES"]
fn saved_positions_against_each_policy() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found.campaign("Single Player").unwrap();
    let positions = saved_positions();
    let mut areas: Vec<String> = positions.iter().map(|p| p.1.clone()).collect();
    areas.sort();
    areas.dedup();
    // totals[policy] = (positions, off-grid, not NAVI-walkable, NAVI-walkable but wall, next to wall)
    let mut totals = [(0usize, 0usize, 0usize, 0usize, 0usize); 6];
    let mut hero_totals = [0usize; 6];
    let mut hero_n = 0;
    for area_name in &areas {
        let Some(node) = campaign.area_node(area_name) else {
            eprintln!("[skip] {area_name}: no node");
            continue;
        };
        let Ok(area) = load_area(&rm, &node.area, &node.environment) else {
            eprintln!("[skip] {area_name}: no area");
            continue;
        };
        let mine: Vec<_> = positions.iter().filter(|p| &p.1 == area_name).collect();
        let mut line = format!("{area_name} ({} positions):", mine.len());
        for (k, (name, policy)) in POLICIES.iter().enumerate() {
            let Ok(nav) = NavMesh::build_with(&rm, &area, *policy) else {
                continue;
            };
            let (mut off, mut blocked, mut wall, mut near) = (0, 0, 0, 0);
            for (_, _, label, p) in &mine {
                match nav.grid.cell_at(*p) {
                    None => off += 1,
                    Some((c, r)) => {
                        if !nav.grid.is_walkable_cell(c, r) {
                            blocked += 1;
                        } else if nav.walls[r * nav.grid.columns + c] {
                            wall += 1;
                            if label == "hero" || label == "party" {
                                hero_totals[k] += 1;
                            }
                        } else if nav.near_solid[r * nav.grid.columns + c] {
                            near += 1;
                        }
                    }
                }
            }
            line += &format!(" [{name}: wall {wall}]");
            totals[k].0 += mine.len();
            totals[k].1 += off;
            totals[k].2 += blocked;
            totals[k].3 += wall;
            totals[k].4 += near;
        }
        hero_n += mine
            .iter()
            .filter(|p| p.2 == "hero" || p.2 == "party")
            .count();
        eprintln!("{line}");
    }
    for (k, (name, _)) in POLICIES.iter().enumerate() {
        eprintln!(
            "TOTAL {name}: positions {} off-grid {} NAVI-blocked {} WALL {} (party/hero {} of {hero_n}) next-to-wall {}",
            totals[k].0, totals[k].1, totals[k].2, totals[k].3, hero_totals[k], totals[k].4
        );
    }
}

#[test]
#[ignore = "needs DAO_PATH and DAO_SAVES"]
fn primitive_walls_against_navi() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found.campaign("Single Player").unwrap();
    let mut areas: Vec<String> = saved_positions().into_iter().map(|p| p.1).collect();
    for extra in std::env::var("SURVEY_AREAS").unwrap_or_default().split(',') {
        if !extra.is_empty() {
            areas.push(extra.to_owned());
        }
    }
    areas.sort();
    areas.dedup();
    let mut sum = [0usize; 8];
    for area_name in &areas {
        let Some(node) = campaign.area_node(area_name) else {
            continue;
        };
        let Ok(area) = load_area(&rm, &node.area, &node.environment) else {
            continue;
        };
        let navs: Vec<NavMesh> = [POLICIES[0].1, POLICIES[1].1, POLICIES[4].1]
            .iter()
            .filter_map(|p| NavMesh::build_with(&rm, &area, *p).ok())
            .collect();
        if navs.len() != 3 {
            continue;
        }
        let (old, band, tri) = (&navs[0], &navs[1], &navs[2]);
        let g = &band.grid;
        let walkable = g.walkable_count();
        let (mut tri_w, mut old_w, mut band_w, mut band_only, mut band_only_open) = (0, 0, 0, 0, 0);
        let mut old_only = 0;
        for i in 0..g.cells.len() {
            if !g.is_walkable_cell(i % g.columns, i / g.columns) {
                continue;
            }
            tri_w += tri.walls[i] as usize;
            old_w += old.walls[i] as usize;
            band_w += band.walls[i] as usize;
            if band.walls[i] && !tri.walls[i] {
                band_only += 1;
                // The primitive walls a cell NAVI calls plain open floor (value 1), not one
                // next to an obstacle (9): the NAVI did not bake this shape.
                band_only_open += (g.cells[i] == CELL_OPEN) as usize;
            }
            old_only += (old.walls[i] && !tri.walls[i]) as usize;
        }
        eprintln!(
            "{area_name}: navi walkable {walkable} | triangle walls {tri_w} | old walls {old_w} (primitive-only {old_only}) | band walls {band_w} (primitive-only {band_only}, of them NAVI-open {band_only_open})"
        );
        for (k, v) in [
            walkable,
            tri_w,
            old_w,
            band_w,
            old_only,
            band_only,
            band_only_open,
            1,
        ]
        .into_iter()
        .enumerate()
        {
            sum[k] += v;
        }
    }
    eprintln!(
        "ALL {} areas: navi walkable {} | triangle walls {} | old walls {} (primitive-only {}) | band walls {} (primitive-only {}, NAVI-open {})",
        sum[7], sum[0], sum[1], sum[2], sum[4], sum[3], sum[5], sum[6]
    );
}
