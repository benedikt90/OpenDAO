//! Ignored checks of the idle sway (pass 301): the feet of a standing creature must stay where
//! they stand while its idle plays. Run with `DAO_PATH` set and `--ignored --nocapture`.

use render::anim_dragonage::{mat4_mul, skin_palette_layers_additive, transform_matrix, Mat4};
use viewer::assets;

fn apply(m: &Mat4, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r])
}

/// Maximum horizontal (x, y) distance of `points` from their first point, in metres, and the
/// x and y ranges.
fn horizontal_spread(points: &[[f32; 3]]) -> (f32, [f32; 2], [f32; 2]) {
    let first = points[0];
    let mut dist = 0.0f32;
    let mut lo = [f32::MAX; 2];
    let mut hi = [f32::MIN; 2];
    for p in points {
        let (dx, dy) = (p[0] - first[0], p[1] - first[1]);
        dist = dist.max((dx * dx + dy * dy).sqrt());
        for (a, v) in [p[0], p[1]].into_iter().enumerate() {
            lo[a] = lo[a].min(v);
            hi[a] = hi[a].max(v);
        }
    }
    (dist, lo, hi)
}

/// Where each foot of a standing creature is over ten seconds of its idle, in the model's own
/// space (the creature's placement is fixed, so a foot that moves here moves on the ground).
/// The feet must stay within 1 cm of where they start.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn idle_feet_stay_on_their_place() {
    let model = std::env::var("DUMP_MODEL").unwrap_or("hm_uhm_basa_0".into());
    let idle_name = std::env::var("DUMP_IDLE").unwrap_or("mh_m.p".into());
    check_feet(&model, &idle_name, 0.01);
}

/// The great bear's paws over its idle (pass 303): the toes stay within 1 cm and at one height.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn bear_paws_stay_on_the_ground() {
    check_feet("c_berkbeara_0", "c_beara.p", 0.01);
}

fn check_feet(model: &str, idle_name: &str, limit: f32) {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let (model, idle_name) = (model.to_string(), idle_name.to_string());
    let skel = assets::load_skeleton(&rm, &model).unwrap().unwrap();
    let idle = assets::load_anim(&rm, &idle_name).unwrap();

    // Bind-pose world matrices of every node, from the same chain the skin uses.
    let mut bind_world: Vec<Mat4> = Vec::new();
    for node in &skel.nodes {
        let local = transform_matrix(&node.bind);
        bind_world.push(match node.parent {
            Some(p) => mat4_mul(&bind_world[p], &local),
            None => local,
        });
    }
    let feet: Vec<usize> = skel
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| {
            let name = n.name.to_ascii_lowercase();
            n.bone.is_some() && (name.contains("ankle") || name.contains("toe"))
        })
        .map(|(i, _)| i)
        .collect();
    println!(
        "model {model}, idle {idle_name} ({:.2} s), feet: {:?}",
        idle.duration,
        feet.iter()
            .map(|&i| skel.nodes[i].name.as_str())
            .collect::<Vec<_>>()
    );
    if feet.is_empty() {
        let names: Vec<&str> = skel.nodes.iter().map(|n| n.name.as_str()).collect();
        panic!("the skeleton has no foot bones; nodes: {names:?}");
    }

    // The clip's own keys on the root and the legs: how many, and how far they move.
    for bone in [
        "GOB",
        "GOD",
        "Root",
        "LowerBack",
        "Pelvis",
        "RightHip",
        "LeftHip",
        "RightKnee",
        "LeftKnee",
        "RightAnkle",
        "LeftAnkle",
        "RightToe",
        "LeftToe",
    ] {
        match idle.track(bone) {
            None => println!("track {bone}: none"),
            Some(track) => {
                let span = |v: &[[f32; 3]]| -> String {
                    let mut lo = [f32::MAX; 3];
                    let mut hi = [f32::MIN; 3];
                    for p in v {
                        for a in 0..3 {
                            lo[a] = lo[a].min(p[a]);
                            hi[a] = hi[a].max(p[a]);
                        }
                    }
                    format!("{:.4?}..{:.4?}", lo, hi)
                };
                let pos: Vec<[f32; 3]> = track.positions.iter().map(|(_, p)| *p).collect();
                let rot: Vec<[f32; 3]> = track
                    .rotations
                    .iter()
                    .map(|(_, q)| [q[0], q[1], q[2]])
                    .collect();
                println!(
                    "track {bone}: {} position keys {}, {} rotation keys (xyz) {}",
                    pos.len(),
                    if pos.is_empty() {
                        String::new()
                    } else {
                        span(&pos)
                    },
                    rot.len(),
                    if rot.is_empty() {
                        String::new()
                    } else {
                        span(&rot)
                    },
                );
            }
        }
    }
    if let Ok(leaf) = std::env::var("DUMP_CHAIN") {
        let mut at = skel.nodes.iter().position(|n| n.name == leaf);
        while let Some(i) = at {
            let node = &skel.nodes[i];
            let rot_keys: Vec<[f32; 4]> = idle
                .track(&node.name)
                .map(|t| t.rotations.iter().map(|(_, q)| *q).collect())
                .unwrap_or_default();
            let span = |f: &dyn Fn(&[f32; 4]) -> f32| -> (f32, f32) {
                rot_keys
                    .iter()
                    .map(f)
                    .fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(v), h.max(v)))
            };
            println!(
                "chain {}: bind rot {:.3?} trans {:.3?}; rot keys {} x {:.3?} y {:.3?} z {:.3?} w {:.3?}",
                node.name,
                node.bind.rotation,
                node.bind.translation,
                rot_keys.len(),
                span(&|q| q[0]),
                span(&|q| q[1]),
                span(&|q| q[2]),
                span(&|q| q[3]),
            );
            at = node.parent;
        }
    }
    if std::env::var_os("DUMP_ALL").is_some() {
        for node in &skel.nodes {
            let Some(track) = idle.track(&node.name) else {
                continue;
            };
            if track.positions.is_empty() {
                continue;
            }
            let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
            for (_, p) in &track.positions {
                for a in 0..3 {
                    lo[a] = lo[a].min(p[a]);
                    hi[a] = hi[a].max(p[a]);
                }
            }
            println!(
                "node {} bind t {:.3?} key t {:.3?}..{:.3?} ({} keys) parent {:?}",
                node.name,
                node.bind.translation,
                lo,
                hi,
                track.positions.len(),
                node.parent.map(|p| skel.nodes[p].name.as_str())
            );
        }
    }
    let fps = 30.0f32;
    let frames = (10.0 * fps) as usize;
    let mut paths: Vec<Vec<[f32; 3]>> = vec![Vec::new(); feet.len()];
    for k in 0..=frames {
        let t = if idle.duration > 0.0 {
            (k as f32 / fps) % idle.duration
        } else {
            0.0
        };
        let palette = skin_palette_layers_additive(&skel, &[(&idle, t, 1.0)], 1, None);
        for (j, &node) in feet.iter().enumerate() {
            let bone = skel.nodes[node].bone.expect("feet are bones");
            let rest = [
                bind_world[node][12],
                bind_world[node][13],
                bind_world[node][14],
            ];
            paths[j].push(apply(&palette[bone], rest));
        }
    }
    let mut worst = 0.0f32;
    for (j, path) in paths.iter().enumerate() {
        let (dist, lo, hi) = horizontal_spread(path);
        let name = &skel.nodes[feet[j]].name;
        println!(
            "{name}: horizontal drift {:.2} cm, x {:.2}..{:.2} cm, y {:.2}..{:.2} cm, z {:.2}..{:.2} cm",
            dist * 100.0,
            lo[0] * 100.0,
            hi[0] * 100.0,
            lo[1] * 100.0,
            hi[1] * 100.0,
            path.iter().map(|p| p[2]).fold(f32::MAX, f32::min) * 100.0,
            path.iter().map(|p| p[2]).fold(f32::MIN, f32::max) * 100.0,
        );
        worst = worst.max(dist);
    }
    assert!(
        worst < limit,
        "a foot moves {:.2} cm sideways over the idle",
        worst * 100.0
    );
    // The toes stay at one height: no foot rises or sinks by more than a centimetre
    for (j, path) in paths.iter().enumerate() {
        let lo = path.iter().map(|p| p[2]).fold(f32::MAX, f32::min);
        let hi = path.iter().map(|p| p[2]).fold(f32::MIN, f32::max);
        assert!(
            hi - lo < limit,
            "{} rises and sinks by {:.2} cm",
            skel.nodes[feet[j]].name,
            (hi - lo) * 100.0
        );
    }
}

/// DUMP (pass 303): the `GOD` and `Root` tracks of every clip that animates the human body: the
/// angle of the first root rotation key from the standing reference (0.5, 0.5, 0.5, 0.5), the span
/// of the root's translation keys over the clip, and the first `GOD` keys.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_root_tracks() {
    use render::anim_dragonage::AnimData;
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let ty = aurora::filetype::from_extension("ani").unwrap();
    let filter = std::env::var("DUMP_FILTER").unwrap_or_default();
    let reference = [0.5f32, 0.5, 0.5, 0.5];
    let mut rows: Vec<(f32, String)> = Vec::new();
    let mut god_identity = 0;
    let mut god_other = 0;
    let mut clips = 0;
    for (name, t) in names.iter().filter(|(_, t)| *t == ty) {
        if !name.contains(&filter) {
            continue;
        }
        let Ok(data) = rm.get(name, *t) else { continue };
        let Ok(clip) = AnimData::parse(&data) else {
            continue;
        };
        if clip.track("lowerback").is_none() || clip.track("root").is_none() {
            continue;
        }
        clips += 1;
        let root = clip.track("root").unwrap();
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for (_, p) in &root.positions {
            for a in 0..3 {
                lo[a] = lo[a].min(p[a]);
                hi[a] = hi[a].max(p[a]);
            }
        }
        let span = if root.positions.is_empty() {
            0.0
        } else {
            (0..3).map(|a| (hi[a] - lo[a]).powi(2)).sum::<f32>().sqrt()
        };
        let ang = root.rotations.first().map_or(-1.0, |(_, q)| {
            let d: f32 = (0..4)
                .map(|i| q[i] * reference[i])
                .sum::<f32>()
                .abs()
                .min(1.0);
            2.0 * d.acos().to_degrees()
        });
        let god = match clip.track("god").and_then(|g| g.rotations.first()) {
            None => "none".to_string(),
            Some((_, q)) => {
                if q[3].abs() > 0.999 {
                    god_identity += 1;
                } else {
                    god_other += 1;
                }
                format!("{q:.2?}")
            }
        };
        rows.push((
            span,
            format!(
                "{name}: root pos span {span:.3} m ({} keys), first-rot angle from ref {ang:.1} deg, god {god}",
                root.positions.len(),
            ),
        ));
    }
    if let Ok(needle) = std::env::var("DUMP_LIST") {
        let mut found: Vec<String> = names
            .iter()
            .filter(|(n, t)| n.contains(&needle) && aurora::filetype::extension(*t) == "mmh")
            .map(|(n, t)| format!("{n}.{}", aurora::filetype::extension(*t)))
            .collect();
        found.sort();
        found.truncate(80);
        println!("LIST {found:?}");
        return;
    }
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    println!(
        "{clips} clips with root and lowerback; god identity {god_identity} other {god_other}"
    );
    let n = rows.len();
    for (i, (_, row)) in rows.iter().enumerate() {
        if i < 40 || i % (n / 40).max(1) == 0 {
            println!("{i}: {row}");
        }
    }
}

/// DUMP (pass 303): for every creature prefix with a loadable skeleton and an idle clip, how far
/// the standing pose moves when the tracks of the non-bone nodes (root, controllers) are applied:
/// the largest distance over all bones, at the clip's start, and over its length.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_standing_offset() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let ty = aurora::filetype::from_extension("ani").unwrap();
    let mut prefixes: std::collections::BTreeSet<String> = Default::default();
    for (name, _) in names.iter().filter(|(_, t)| *t == ty) {
        if let Some((p, _)) = name.split_once('.') {
            prefixes.insert(p.to_string());
        }
    }
    let mut done = std::collections::BTreeSet::new();
    for p in &prefixes {
        for suffix in ["", "a", "b", "c", "d"] {
            let model = format!("{p}{suffix}_0");
            let Ok(Some(skel)) = assets::load_skeleton(&rm, &model) else {
                continue;
            };
            if !done.insert(model.clone()) {
                continue;
            }
            let Some((idle_name, idle)) = ["p", "rdy", "idle", "id"].iter().find_map(|s| {
                let n = format!("{p}.{s}");
                assets::load_anim(&rm, &n).ok().map(|a| (n, a))
            }) else {
                println!("{model}: no idle");
                continue;
            };
            let mut worst = [0.0f32; 2];
            let mut stripped = idle.clone();
            stripped.tracks.retain(|t| {
                skel.nodes
                    .iter()
                    .any(|n| n.bone.is_some() && n.name.eq_ignore_ascii_case(&t.bone))
            });
            stripped.index = Default::default();
            let pal = skin_palette_layers_additive(&skel, &[(&idle, 0.0, 1.0)], 1, None);
            let bare = skin_palette_layers_additive(&skel, &[(&stripped, 0.0, 1.0)], 1, None);
            for (m0, m1) in pal.iter().zip(&bare) {
                let d = ((m0[12] - m1[12]).powi(2)
                    + (m0[13] - m1[13]).powi(2)
                    + (m0[14] - m1[14]).powi(2))
                .sqrt();
                worst[0] = worst[0].max(d);
                let r = (0..9)
                    .map(|i| (m0[i / 3 * 4 + i % 3] - m1[i / 3 * 4 + i % 3]).abs())
                    .fold(0.0f32, f32::max);
                worst[1] = worst[1].max(r);
            }
            println!(
                "{model} ({idle_name}): standing pose moves by up to {:.3} m (palette translation), {:.3} (rotation entry)",
                worst[0], worst[1]
            );
        }
    }
}

/// DUMP (pass 303): the non-bone nodes of each creature skeleton that have a track in its idle:
/// the angle between the node's bind rotation and the track's first rotation key, the first
/// translation key, and the bind translation.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_nonbone_tracks() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let ty = aurora::filetype::from_extension("ani").unwrap();
    let mut prefixes: std::collections::BTreeSet<String> = Default::default();
    for (name, _) in names.iter().filter(|(_, t)| *t == ty) {
        if let Some((p, _)) = name.split_once('.') {
            prefixes.insert(p.to_string());
        }
    }
    let mut done = std::collections::BTreeSet::new();
    let mut models: Vec<(String, String)> = vec![("hm_uhm_basa_0".into(), "mh_m.p".into())];
    for p in &prefixes {
        for suffix in ["", "a"] {
            for s in ["p", "rdy", "idle"] {
                models.push((format!("{p}{suffix}_0"), format!("{p}.{s}")));
            }
        }
    }
    for (model, idle_name) in models {
        let Ok(Some(skel)) = assets::load_skeleton(&rm, &model) else {
            continue;
        };
        let Ok(idle) = assets::load_anim(&rm, &idle_name) else {
            continue;
        };
        if !done.insert(model.clone()) {
            continue;
        }
        println!("{model} / {idle_name}:");
        let mut has_bone_below = vec![false; skel.nodes.len()];
        for i in (0..skel.nodes.len()).rev() {
            if skel.nodes[i].bone.is_some() {
                has_bone_below[i] = true;
            }
            if has_bone_below[i] {
                if let Some(p) = skel.nodes[i].parent {
                    has_bone_below[p] = true;
                }
            }
        }
        for (i, n) in skel.nodes.iter().enumerate() {
            if n.bone.is_some() || !has_bone_below[i] {
                continue;
            }
            let Some(tr) = idle.track(&n.name) else {
                println!("  {}: no track, bind t {:.3?}", n.name, n.bind.translation);
                continue;
            };
            let ang = tr.rotations.first().map(|(_, q)| {
                let b = n.bind.rotation;
                let d: f32 = (0..4).map(|k| q[k] * b[k]).sum::<f32>().abs().min(1.0);
                2.0 * d.acos().to_degrees()
            });
            println!(
                "  {}: key0 vs bind rotation {:?} deg, key0 t {:.3?}, bind t {:.3?}, {} rot keys",
                n.name,
                ang,
                tr.positions.first().map(|(_, p)| *p),
                n.bind.translation,
                tr.rotations.len()
            );
        }
    }
}
