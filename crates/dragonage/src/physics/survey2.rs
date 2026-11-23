//! Does the NAVI grid bake the static shapes in? (real data, ignored; see survey.rs)
use crate::det::HashSet;
use std::path::PathBuf;

use aurora::dao::index_dao;

use super::survey::{self, saved_positions};
use super::*;
use crate::area::load_area;
use crate::campaigns::Campaigns;

/// For the cells whose centre is inside a primitive (at a walker's band), in its 0.3 m margin, or
/// inside a steep triangle's footprint: the NAVI values there (1 open, 9 near an obstacle, 10 blocked).
#[test]
#[ignore = "needs DAO_PATH and DAO_SAVES"]
fn navi_values_inside_static_shapes() {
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
    let mut sum = [[0usize; 4]; 3];
    for area_name in &areas {
        let Some(node) = campaign.area_node(area_name) else {
            continue;
        };
        let Ok(area) = load_area(&rm, &node.area, &node.environment) else {
            continue;
        };
        let Ok(nav) = NavMesh::build_with(&rm, &area, WallPolicy::LEGACY) else {
            continue;
        };
        let g = &nav.grid;
        let col = &nav.collision;
        let interior = shape_cells_within(g, &col.primitives, &[], Footprint::Band, 0.0);
        let margin = shape_cells_within(g, &col.primitives, &[], Footprint::Band, WALL_RADIUS);
        let tri = shape_cells_within(g, &[], &col.triangles, Footprint::Off, 0.0);
        let mut local = [[0usize; 4]; 3];
        let class = |v: u8| match v {
            CELL_OPEN => 0,
            CELL_NEAR_OBSTACLE => 1,
            CELL_BLOCKED => 2,
            _ => 3,
        };
        for &i in &interior {
            local[0][class(g.cells[i])] += 1;
        }
        let interior_set: HashSet<usize> = interior.iter().copied().collect();
        for &i in &margin {
            if !interior_set.contains(&i) {
                local[1][class(g.cells[i])] += 1;
            }
        }
        for &i in &tri {
            local[2][class(g.cells[i])] += 1;
        }
        eprintln!(
            "{area_name}: prim interior [1/9/10/other] {:?} | margin only {:?} | triangle interior {:?}",
            local[0], local[1], local[2]
        );
        for k in 0..3 {
            for v in 0..4 {
                sum[k][v] += local[k][v];
            }
        }
    }
    eprintln!(
        "ALL: prim interior {:?} | margin only {:?} | triangle interior {:?}",
        sum[0], sum[1], sum[2]
    );
}

/// The NAVI values under the saved positions, and under the ones a primitive claims.
#[test]
#[ignore = "needs DAO_PATH and DAO_SAVES"]
fn navi_values_under_saved_positions() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found.campaign("Single Player").unwrap();
    let positions = saved_positions();
    let mut areas: Vec<String> = positions.iter().map(|p| p.1.clone()).collect();
    areas.sort();
    areas.dedup();
    let mut by_value = std::collections::BTreeMap::<u8, usize>::new();
    let mut walls_by_value = std::collections::BTreeMap::<u8, usize>::new();
    for area_name in &areas {
        let Some(node) = campaign.area_node(area_name) else {
            continue;
        };
        let Ok(area) = load_area(&rm, &node.area, &node.environment) else {
            continue;
        };
        let Ok(nav) = NavMesh::build_with(&rm, &area, WallPolicy::LEGACY) else {
            continue;
        };
        let g = &nav.grid;
        let interior: HashSet<usize> =
            shape_cells_within(g, &nav.collision.primitives, &[], Footprint::Band, 0.0)
                .into_iter()
                .collect();
        for (slot, _, label, p) in positions.iter().filter(|p| &p.1 == area_name) {
            let Some((c, r)) = g.cell_at(*p) else {
                continue;
            };
            let i = r * g.columns + c;
            *by_value.entry(g.cells[i]).or_default() += 1;
            if nav.walls[i] {
                *walls_by_value.entry(g.cells[i]).or_default() += 1;
                let tall: Vec<_> = nav
                    .collision
                    .primitives
                    .iter()
                    .filter(|pr| {
                        shape_cells_within(g, &[**pr], &[], Footprint::Band, WALL_RADIUS)
                            .contains(&i)
                    })
                    .collect();
                eprintln!(
                    "[wall] slot {slot} {area_name} {label} at {p:?} cell value {} interior {} navi height {:.1} prims {:?}",
                    g.cells[i],
                    interior.contains(&i),
                    f32::from(g.heights[i]) * NAVI_HEIGHT_UNIT,
                    tall.iter().take(2).collect::<Vec<_>>()
                );
            }
        }
    }
    eprintln!("saved positions by NAVI value {by_value:?}; in a band wall {walls_by_value:?}");
}

/// The tower approach of Ostagar: NAVI values next to the walls the primitives make, one character per cell:
/// the NAVI value (`.` open 1, `9`, `X` blocked 10) and below it `P` (primitive interior), `p` (primitive
/// margin), `t` (triangle wall), `-` (none).
#[test]
#[ignore = "needs DAO_PATH"]
fn tower_approach_map() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found.campaign("Single Player").unwrap();
    let node = campaign.area_node("pre100ar_kings_camp_night").unwrap();
    let area = load_area(&rm, &node.area, &node.environment).unwrap();
    let nav = NavMesh::build_with(&rm, &area, WallPolicy::LEGACY).unwrap();
    let g = &nav.grid;
    let col = &nav.collision;
    let interior: HashSet<usize> =
        shape_cells_within(g, &col.primitives, &[], Footprint::Band, 0.0)
            .into_iter()
            .collect();
    let margin: HashSet<usize> =
        shape_cells_within(g, &col.primitives, &[], Footprint::Band, WALL_RADIUS)
            .into_iter()
            .collect();
    let tri: HashSet<usize> =
        shape_cells_within(g, &[], &col.triangles, Footprint::Off, WALL_RADIUS)
            .into_iter()
            .collect();
    let (c0, r0) = g.cell_at([677.6, 249.0, 16.0]).unwrap();
    for (c, r) in [(c0, r0), (c0 - 12, r0 - 12), (c0 + 12, r0 - 12)] {
        let i = r * g.columns + c;
        let covering: Vec<_> = col
            .primitives
            .iter()
            .filter(|pr| shape_cells_within(g, &[**pr], &[], Footprint::Band, 0.0).contains(&i))
            .collect();
        eprintln!(
            "cell {c},{r} navi {} covered by {} primitives: {:?}",
            g.cells[i],
            covering.len(),
            covering.iter().take(4).collect::<Vec<_>>()
        );
    }
    let mut a = String::new();
    let mut b = String::new();
    let mut h = String::new();
    for r in (r0 - 24..=r0 + 14).rev() {
        for c in c0 - 24..=c0 + 24 {
            let i = r * g.columns + c;
            a.push(match g.cells[i] {
                CELL_OPEN => '.',
                CELL_NEAR_OBSTACLE => '9',
                CELL_BLOCKED => 'X',
                _ => '?',
            });
            b.push(if (c, r) == (c0, r0) {
                '@'
            } else if interior.contains(&i) {
                'P'
            } else if margin.contains(&i) {
                'p'
            } else if tri.contains(&i) {
                't'
            } else {
                '-'
            });
            h.push(
                char::from_digit(
                    ((f32::from(g.heights[i]) * NAVI_HEIGHT_UNIT) as i32).rem_euclid(36) as u32,
                    36,
                )
                .unwrap(),
            );
        }
        a.push('\n');
        b.push('\n');
        h.push('\n');
    }
    eprintln!(
        "origin cell {c0},{r0} x {:?} y {:?}\nNAVI\n{a}\nprimitives\n{b}\nheights (m mod 36)\n{h}",
        g.cell_center(c0 - 24, r0 - 24),
        g.cell_center(c0 + 24, r0 + 14)
    );
}

/// The walk from the hero of slot 2 to the tower entrance under each policy.
#[test]
#[ignore = "needs DAO_PATH and DAO_SAVES"]
fn tower_walk_by_policy() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found.campaign("Single Player").unwrap();
    let node = campaign.area_node("pre100ar_kings_camp_night").unwrap();
    let area = load_area(&rm, &node.area, &node.environment).unwrap();
    let hero = saved_positions()
        .into_iter()
        .find(|p| p.0 == 2 && p.2 == "hero")
        .unwrap()
        .3;
    eprintln!("hero {hero:?}");
    let policies = survey::POLICIES;
    for (name, p) in policies {
        let nav = NavMesh::build_with(&rm, &area, p).unwrap();
        for goal in [
            [677.0, 248.1, 16.0],
            [678.0, 249.7, 16.0],
            [668.0, 249.0, 16.0],
        ] {
            let r = nav.find_route(hero, goal, &[]).unwrap();
            eprintln!(
                "[tower] {name}: goal {goal:?} reached {} end {:?}",
                r.reached,
                r.points.last()
            );
        }
        if name == "band, NAVI confirms primitives" {
            let dir = std::env::temp_dir();
            std::fs::write(
                dir.join("tower_band_navi.txt"),
                nav.describe_region([677.6, 249.0, 16.0], 24),
            )
            .unwrap();
        }
    }
}

/// What is a NAVI 9 cell? Its overlap with the walls the static shapes make, and the slope under it.
#[test]
#[ignore = "needs DAO_PATH and DAO_SAVES"]
fn navi_nine_cells() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found.campaign("Single Player").unwrap();
    let mut areas: Vec<String> = saved_positions().into_iter().map(|p| p.1).collect();
    areas.sort();
    areas.dedup();
    // [9 & wall, 9 & no wall & steep, 9 & no wall & flat, 1 & wall, 1 & no wall]
    let mut sum = [0usize; 5];
    for area_name in &areas {
        let Some(node) = campaign.area_node(area_name) else {
            continue;
        };
        let Ok(area) = load_area(&rm, &node.area, &node.environment) else {
            continue;
        };
        let Ok(nav) = NavMesh::build_with(&rm, &area, WallPolicy::LEGACY) else {
            continue;
        };
        let g = &nav.grid;
        let mut local = [0usize; 5];
        for r in 1..g.rows - 1 {
            for c in 1..g.columns - 1 {
                let i = r * g.columns + c;
                let v = g.cells[i];
                if v != CELL_OPEN && v != CELL_NEAR_OBSTACLE {
                    continue;
                }
                let h = |j: usize| f32::from(g.heights[j]) * NAVI_HEIGHT_UNIT;
                let slope = [i - 1, i + 1, i - g.columns, i + g.columns]
                    .iter()
                    .map(|&j| (h(j) - h(i)).abs())
                    .fold(0.0f32, f32::max);
                let steep = slope > 0.35;
                let k = match (v == CELL_NEAR_OBSTACLE, nav.walls[i], steep) {
                    (true, true, _) => 0,
                    (true, false, true) => 1,
                    (true, false, false) => 2,
                    (false, true, _) => 3,
                    (false, false, _) => 4,
                };
                local[k] += 1;
            }
        }
        eprintln!(
            "{area_name}: 9&wall {} 9&steep {} 9&flat {} | 1&wall {} 1&free {}",
            local[0], local[1], local[2], local[3], local[4]
        );
        for k in 0..5 {
            sum[k] += local[k];
        }
    }
    eprintln!(
        "ALL: 9&wall {} 9&steep {} 9&flat-no-wall {} | 1&wall {} 1&free {}",
        sum[0], sum[1], sum[2], sum[3], sum[4]
    );
}
