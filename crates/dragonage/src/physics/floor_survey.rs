//! Floor survey (real data, ignored): every surface under a point of the Dalish forest, the NAVI cell
//! and the terrain there, and the floor a walker at a given z would find. Printed, not asserted.
//!
//! Run: `DAO_PATH=... cargo test --release -p dragonage --lib -- --include-ignored floor_survey --nocapture`.
use std::path::PathBuf;

use aurora::dao::index_dao;

use super::*;
use crate::area::load_area;
use crate::campaigns::Campaigns;

/// Every floor (an upward surface) under `(x, y)`, from a probe far above, with its height and normal.
fn surfaces_under(col: &Collision, x: f32, y: f32) -> Vec<(f32, f32, &'static str)> {
    let origin = [x, y, 1000.0];
    let dir = [0.0, 0.0, -1.0];
    let mut out = Vec::new();
    for &item in col.index.at(x, y) {
        let kind = if item & PRIMITIVE_BIT != 0 {
            "primitive"
        } else {
            "triangle"
        };
        if let Some((t, n)) = col.hit_item(item, origin, dir) {
            out.push((1000.0 - t, n[2], kind));
        }
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    out
}

fn survey_point(nav: &NavMesh, label: &str, x: f32, y: f32, here_z: f32) {
    let col = nav.collision();
    let grid = nav.grid();
    let cell = grid.cell_at([x, y, 0.0]);
    let (navi, walk, solid) = match cell {
        Some((c, r)) => {
            let i = r * grid.columns + c;
            let h = grid
                .heights
                .get(i)
                .map(|&h| f32::from(h) * NAVI_HEIGHT_UNIT);
            (
                h,
                grid.is_walkable_cell(c, r),
                nav.inside_solid([x, y, 0.0]),
            )
        }
        None => (None, false, false),
    };
    eprintln!(
        "[point] {label} ({x:.2},{y:.2}) cell {cell:?} walkable {walk} solid {solid} navi {navi:?} terrain {:?}",
        col.terrain().and_then(|t| t.height_at(x, y))
    );
    for (z, n, kind) in surfaces_under(col, x, y) {
        eprintln!(
            "[surface] {label} z {z:.3} normal_z {n:.3} {kind} floor {}",
            n > FLOOR_NORMAL_Z
        );
    }
    for start in [here_z, here_z + 0.5, 1000.0] {
        eprintln!(
            "[floor] {label} start {start:.2} -> floor_height {:?}",
            col.floor_height(x, y, start)
        );
    }
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn floor_survey_dalish_forest() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found
        .campaign("Single Player")
        .expect("single player campaign");
    let node = campaign
        .area_node("bed100ar_forest_clearing")
        .expect("the forest node");
    let area = load_area(&rm, &node.area, &node.environment).expect("load the forest");
    for wp in &area.waypoints {
        if wp.tag.contains("unconscious") || wp.tag.contains("tr_start") {
            eprintln!("[waypoint] {} at {:?}", wp.tag, wp.position);
        }
    }
    let nav = NavMesh::build(&rm, &area).expect("navmesh");
    let col = nav.collision();
    eprintln!(
        "[collision] triangles {} primitives {} terrain {:?} bounds {:?}",
        col.triangle_count(),
        col.primitive_count(),
        col.terrain().is_some(),
        col.terrain().map(|t| t.bounds())
    );
    survey_point(&nav, "start", 64.4, 145.9, -12.53);
    survey_point(&nav, "p1", 121.0, 84.0, -12.53);
    survey_point(&nav, "p2", 122.0, 76.0, -12.53);
    survey_point(&nav, "trig", 121.95, 75.75, -12.53);
    survey_point(&nav, "worst", 123.15, 140.05, -4.91);
    survey_point(&nav, "worst_w", 123.15, 139.0, -4.91);
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn floor_survey_dwarf_palace() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found
        .campaign("Single Player")
        .expect("single player campaign");
    let node = campaign
        .area_node("bdn120ar_royal_palace")
        .expect("the palace node");
    let area = load_area(&rm, &node.area, &node.environment).expect("load the palace");
    let nav = NavMesh::build(&rm, &area).expect("navmesh");
    let col = nav.collision();
    eprintln!(
        "[collision] triangles {} primitives {} terrain {:?}",
        col.triangle_count(),
        col.primitive_count(),
        col.terrain().is_some()
    );
    survey_point(&nav, "ramp_a", -30.0, -38.6, 0.45);
    survey_point(&nav, "ramp_b", -73.6, 9.7, 1.3);
    survey_point(&nav, "flat", -51.8, -5.5, 1.25);
}

/// The ruins' Merrill entrance trigger (pass 78): its geometry and the floor under the walk to it.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn floor_survey_ruins_merrill() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found
        .campaign("Single Player")
        .expect("single player campaign");
    let node = campaign
        .area_node("bed110ar_elven_ruins")
        .expect("the ruins node");
    let area = load_area(&rm, &node.area, &node.environment).expect("load the ruins");
    for t in &area.triggers {
        if t.tag == "bed110tr_entrance_merrill" || t.tag == "bed110tr_spider_north" {
            eprintln!(
                "[trigger] {} at {:?} geometry {:?}",
                t.tag, t.position, t.geometry
            );
        }
    }
    let nav = NavMesh::build(&rm, &area).expect("navmesh");
    survey_point(&nav, "merrill_walk", 8.24, -0.26, 0.0);
    survey_point(&nav, "merrill_a", 8.0, -0.2, 0.0);
    survey_point(&nav, "spider_n", 12.2, 0.0, 0.0);
}

/// The Ostagar night camp's north ridge (pass 263): the floors under the attackers' trigger footprints.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn ridge_survey_kings_camp_night() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found
        .campaign("Single Player")
        .expect("single player campaign");
    let node = campaign
        .area_node("pre100ar_kings_camp_night")
        .expect("the night camp node");
    let area = load_area(&rm, &node.area, &node.environment).expect("load the night camp");
    let nav = NavMesh::build(&rm, &area).expect("navmesh");
    let col = nav.collision();
    eprintln!(
        "[collision] triangles {} primitives {} terrain {:?}",
        col.triangle_count(),
        col.primitive_count(),
        col.terrain().map(|t| t.bounds())
    );
    for (label, x, y) in [
        ("close2", 633.9, 247.2),
        ("close2_n", 633.9, 250.0),
        ("appear2", 636.6, 298.4),
        ("close3", 639.4, 238.0),
        ("appear3", 633.2, 253.0),
        ("alpha", 652.4, 235.1),
        ("close1", 621.3, 302.3),
    ] {
        survey_point(&nav, label, x, y, 0.7);
        survey_point(&nav, label, x, y, 12.0);
    }
    for (label, from, goal) in [
        ("camp_to_close2", [568.2, 458.1, 0.7], [633.9, 247.2, 10.3]),
        ("camp_to_appear2", [568.2, 458.1, 0.7], [636.6, 298.4, 6.4]),
        ("camp_to_close1", [568.2, 458.1, 0.7], [621.3, 302.3, 5.7]),
    ] {
        let route = nav.find_route(from, goal, &[]);
        match route {
            Some(r) => {
                let last = r.points.last().copied();
                let top = r.points.iter().map(|p| p[2]).fold(f32::MIN, f32::max);
                eprintln!(
                    "[route] {label} reached {} points {} last {last:?} max_z {top:.2}",
                    r.reached,
                    r.points.len()
                );
                for p in &r.points {
                    eprintln!("[route-pt] {label} {:.2} {:.2} {:.2}", p[0], p[1], p[2]);
                }
            }
            None => eprintln!("[route] {label} none"),
        }
    }
}

/// The sight line from a genlock on the ridge's south slope (634.2, 233.2) to the hero on the ridge (633.9, 247.2)
/// (pass 269): the terrain and the surfaces along it, and what the perception line test hits.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn ridge_sight_genlock_to_hero() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = index_dao(&game).expect("index the install");
    let found = Campaigns::discover(&game);
    let campaign = found
        .campaign("Single Player")
        .expect("single player campaign");
    let node = campaign
        .area_node("pre100ar_kings_camp_night")
        .expect("the night camp node");
    let area = load_area(&rm, &node.area, &node.environment).expect("load the night camp");
    let nav = NavMesh::build(&rm, &area).expect("navmesh");
    let col = nav.collision();
    let eye = [634.2, 233.2, 11.8];
    let to = [633.9, 247.2, 12.1];
    let dir = [to[0] - eye[0], to[1] - eye[1], to[2] - eye[2]];
    eprintln!(
        "[sight] ray hit {:?}",
        col.ray_cast(eye, dir).map(|h| (h.distance, h.point))
    );
    for k in 0..=14 {
        let t = k as f32 / 14.0;
        let x = eye[0] + (to[0] - eye[0]) * t;
        let y = eye[1] + (to[1] - eye[1]) * t;
        let terrain = col.terrain().and_then(|tr| tr.height_at(x, y));
        let down = col
            .ray_cast([x, y, 60.0], [0.0, 0.0, -1.0])
            .map(|h| 60.0 - h.distance);
        eprintln!(
            "[sight] t {t:.2} ({x:.2},{y:.2}) terrain {terrain:?} first_surface_down {down:?} floor {:?} sight_z {:.2}",
            col.floor_height(x, y, 60.0),
            eye[2] + (to[2] - eye[2]) * t
        );
    }
    for (x, y) in [(634.1, 237.8), (634.2, 234.0), (634.0, 236.0)] {
        survey_point(&nav, "sight", x, y, 12.0);
    }
    // Every indexed item the sight ray meets, with its hit point and normal, and the blocking obstacles.
    let len = dir.iter().map(|v| v * v).sum::<f32>().sqrt();
    let d = [dir[0] / len, dir[1] / len, dir[2] / len];
    col.index.along(eye, d, f32::INFINITY, |item| {
        if let Some((t, n)) = col.hit_item(item, eye, d) {
            if t < len + 1.0 {
                let kind = if item & PRIMITIVE_BIT != 0 {
                    "primitive"
                } else {
                    "triangle"
                };
                let at = [eye[0] + d[0] * t, eye[1] + d[1] * t, eye[2] + d[2] * t];
                if item & PRIMITIVE_BIT != 0 {
                    eprintln!(
                        "[sight-prim] {:?}",
                        col.primitives[(item & !PRIMITIVE_BIT) as usize]
                    );
                }
                eprintln!(
                    "[sight-item] {kind} {item} t {t:.3} at {:.2},{:.2},{:.2} normal {:.2},{:.2},{:.2} mat {} groups {:#x}",
                    at[0], at[1], at[2], n[0], n[1], n[2], col.material_of(item), col.groups_of(item)
                );
            }
        }
    });
    for o in col.obstacles.iter().filter(|o| o.blocking) {
        let mid = [(o.min[0] + o.max[0]) / 2.0, (o.min[1] + o.max[1]) / 2.0];
        if (mid[0] - 634.0).abs() < 12.0 && (mid[1] - 240.0).abs() < 12.0 {
            eprintln!(
                "[sight-obstacle] {:?} min {:?} max {:?} shape {}",
                o.object,
                o.min,
                o.max,
                o.shape.is_some()
            );
        }
    }
}
