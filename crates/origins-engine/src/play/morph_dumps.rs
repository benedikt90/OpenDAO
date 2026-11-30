//! Ignored census tests of the head morph against the install (pass 293). They print numbers; run
//! them with `DAO_PATH` set and `--ignored --nocapture`.

use render::anim_dragonage::{skin_palette_layers_additive, AnimData, Mat4, TrackIndex};
use viewer::assets;

fn idle() -> AnimData {
    AnimData {
        additive: false,
        ignore_scale: false,
        name: "idle".into(),
        duration: 1.0,
        tracks: Vec::new(),
        skipped: Vec::new(),
        index: TrackIndex::default(),
    }
}

fn apply(m: &Mat4, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r])
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// DUMP (pass 293): is the morph's vertex stream the base mesh skinned by the moved bones (with
/// the old inverse binds)? Prints the mean distance of the stream to the base and to that skinning.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_morph_vs_bones() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let model = std::env::var("DUMP_MODEL").unwrap_or("hf_uhm_basa_0".into());
    let mor = std::env::var("DUMP_MOR").unwrap_or("hf_genfl_morrigan".into());
    let scene = assets::load_model_scene(&rm, &model).expect("model");
    let skel = assets::load_skeleton(&rm, &model)
        .unwrap()
        .expect("skeleton");
    let draw = scene
        .draws
        .iter()
        .find(|d| d.material.to_lowercase().contains("hed"))
        .expect("a head draw");
    let morph_bytes = rm
        .get(&mor, aurora::filetype::from_extension("mor").unwrap())
        .expect("mor");
    let morph = dragonage::morph::HeadMorph::parse(&morph_bytes).unwrap();
    let shape = crate::creature_model::HeadShape::of_nodes(&morph.nodes).unwrap();
    let mut moved = skel.with_bind_offsets(&shape.offsets);
    moved.inverse_bind = skel.inverse_bind.clone();
    let idle = idle();
    let pal = skin_palette_layers_additive(&moved, &[(&idle, 0.0, 1.0)], 1, None);
    let inf = draw.influences.as_ref().unwrap();
    let (mut to_base, mut to_bones, mut n) = (0.0f32, 0.0f32, 0.0f32);
    let (mut eb, mut ek, mut en) = (0.0f32, 0.0f32, 0.0f32);
    for (v, target) in shape.face.iter().enumerate() {
        let base = draw.vertices[v].position;
        let mut out = [0.0; 3];
        for k in 0..4 {
            let w = inf[v].weights[k];
            if w > 0.0 {
                let p = apply(&pal[inf[v].joints[k] as usize], base);
                for a in 0..3 {
                    out[a] += w * p[a];
                }
            }
        }
        to_base += dist(*target, base);
        to_bones += dist(*target, out);
        n += 1.0;
        if (base[0] + 0.0295).hypot(base[2] - 1.678) < 0.02 && base[1] > 0.085 {
            eb += dist(*target, base);
            ek += dist(*target, out);
            en += 1.0;
        }
    }
    println!(
        "all {n}: stream to base {:.5} m, to bones-only skin {:.5} m",
        to_base / n,
        to_bones / n
    );
    println!(
        "eye ring {en}: stream to base {:.5} m, to bones-only skin {:.5} m",
        eb / en,
        ek / en
    );
}

/// DUMP (pass 293): parents of the face bones in a head skeleton.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_face_bone_parents() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let model = std::env::var("DUMP_MODEL").unwrap_or("hf_uhm_basa_0".into());
    let skel = assets::load_skeleton(&rm, &model)
        .unwrap()
        .expect("skeleton");
    for (i, n) in skel.nodes.iter().enumerate() {
        let parent = n.parent.map(|p| skel.nodes[p].name.as_str());
        println!(
            "node {i} {} parent {:?} bone {:?} t {:?} r {:?}",
            n.name, parent, n.bone, n.bind.translation, n.bind.rotation
        );
    }
}

/// DUMP (pass 293): the lid tracks of an idle clip (`DUMP_ANI`, default `mh_m.p`) against the skeleton's bind.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_idle_lid_tracks() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let ani = std::env::var("DUMP_ANI").unwrap_or("mh_m.p".into());
    let model = std::env::var("DUMP_MODEL").unwrap_or("df_uhm_basa_0".into());
    let clip = assets::load_anim(&rm, &ani).expect("clip");
    let skel = assets::load_skeleton(&rm, &model)
        .unwrap()
        .expect("skeleton");
    for name in ["eyeBlink_Left", "lowLid_Left", "eye_Left"] {
        let node = skel
            .nodes
            .iter()
            .find(|n| n.name.eq_ignore_ascii_case(name))
            .unwrap();
        let bind = node.bind.rotation;
        println!("{name}: bind rot {bind:?} t {:?}", node.bind.translation);
        let Some(track) = clip.track(name) else {
            println!("  no track");
            continue;
        };
        let inv = [-bind[0], -bind[1], -bind[2], bind[3]];
        let mut max_angle = 0.0f32;
        let mut at = 0.0;
        for &(t, q) in &track.rotations {
            let r = render::anim_dragonage::quat_mul(inv, q);
            let angle = 2.0 * r[3].abs().clamp(0.0, 1.0).acos().to_degrees();
            if angle > max_angle {
                max_angle = angle;
                at = t;
            }
        }
        println!(
            "  {} rot keys, largest turn from the bind {max_angle:.1} deg at {at:.2} s; first key {:?}",
            track.rotations.len(),
            track.rotations.first()
        );
        for &(t, p) in track.positions.iter().take(12) {
            println!("  pos {t:.2} {p:?}");
        }
    }
}

/// The head draw skinned by `pal`: one position per vertex.
fn skin(draw: &viewer::scene::Draw, pal: &[Mat4]) -> Vec<[f32; 3]> {
    let inf = draw.influences.as_ref().unwrap();
    (0..draw.vertices.len())
        .map(|v| {
            let mut out = [0.0; 3];
            for k in 0..4 {
                let w = inf[v].weights[k];
                if w > 0.0 {
                    let p = apply(&pal[inf[v].joints[k] as usize], draw.vertices[v].position);
                    for a in 0..3 {
                        out[a] += w * p[a];
                    }
                }
            }
            out
        })
        .collect()
}

/// The points of the eyeball seen from the front (x, z on a grid inside 0.8 of the radius) that no
/// triangle of the head covers: a triangle covers a point when it is over it in x and z and in
/// front of the eyeball's surface there. `only` limits the points to test (default: the grid).
fn eye_visible(
    positions: &[[f32; 3]],
    indices: &[u16],
    centre: [f32; 3],
    radius: f32,
    only: Option<&[(f32, f32)]>,
) -> Vec<(f32, f32)> {
    let tris: Vec<[[f32; 3]; 3]> = indices
        .chunks(3)
        .map(|t| {
            [
                positions[t[0] as usize],
                positions[t[1] as usize],
                positions[t[2] as usize],
            ]
        })
        .filter(|t| {
            t.iter()
                .any(|p| (p[0] - centre[0]).abs() < radius && (p[2] - centre[2]).abs() < radius)
        })
        .collect();
    let covered = |x: f32, z: f32, y_surface: f32| -> bool {
        tris.iter().any(|t| {
            let (a, b, c) = ((t[0][0], t[0][2]), (t[1][0], t[1][2]), (t[2][0], t[2][2]));
            let d = (b.1 - c.1) * (a.0 - c.0) + (c.0 - b.0) * (a.1 - c.1);
            if d.abs() < 1e-12 {
                return false;
            }
            let l1 = ((b.1 - c.1) * (x - c.0) + (c.0 - b.0) * (z - c.1)) / d;
            let l2 = ((c.1 - a.1) * (x - c.0) + (a.0 - c.0) * (z - c.1)) / d;
            let l3 = 1.0 - l1 - l2;
            if l1 < 0.0 || l2 < 0.0 || l3 < 0.0 {
                return false;
            }
            let y = l1 * t[0][1] + l2 * t[1][1] + l3 * t[2][1];
            y > y_surface + 0.0003
        })
    };
    let mut out = Vec::new();
    let step = 0.0004;
    let mut points = Vec::new();
    match only {
        Some(list) => points.extend(
            list.iter()
                .map(|&(dx, dz)| (centre[0] + dx, centre[2] + dz)),
        ),
        None => {
            let mut x = centre[0] - radius;
            while x <= centre[0] + radius {
                let mut z = centre[2] - radius;
                while z <= centre[2] + radius {
                    points.push((x, z));
                    z += step;
                }
                x += step;
            }
        }
    }
    for (x, z) in points {
        let r = (x - centre[0]).hypot(z - centre[2]);
        if r >= 0.8 * radius {
            continue;
        }
        let y_surface = centre[1] + (radius * radius - r * r).sqrt();
        if !covered(x, z, y_surface) {
            out.push((x - centre[0], z - centre[2]));
        }
    }
    out
}

/// DUMP (pass 293): how much of the eyeball the lids hide at a blink, without and with the morph.
/// `DUMP_MODEL`, `DUMP_MOR`, `DUMP_ACTOR` pick the head.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_blink_closure() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let model = std::env::var("DUMP_MODEL").unwrap_or("hf_uhm_basa_0".into());
    let mor = std::env::var("DUMP_MOR").unwrap_or("hf_genfl_morrigan".into());
    let actor_name = std::env::var("DUMP_ACTOR").unwrap_or("humanfemale".into());
    let scene = assets::load_model_scene(&rm, &model).expect("model");
    let skel = assets::load_skeleton(&rm, &model)
        .unwrap()
        .expect("skeleton");
    let draw = scene
        .draws
        .iter()
        .find(|d| d.material.to_lowercase().contains("hed"))
        .expect("a head draw");
    let timing = assets::load_anim(&rm, "mh_o.eyelids").expect("clip");
    let fxa = aurora::filetype::from_extension("fxa").unwrap();
    let bytes = rm.get(&actor_name, fxa).expect("actor");
    let dragonage::facefx::FaceFx::Actor(actor) = dragonage::facefx::parse(&bytes).unwrap() else {
        panic!("not an actor")
    };
    let blink = crate::face::facefx_blink_clip(&actor, &timing).expect("blink");
    let morph_bytes = match std::env::var("DUMP_MOR_FILE") {
        Ok(path) => std::fs::read(path).unwrap(),
        Err(_) => rm
            .get(&mor, aurora::filetype::from_extension("mor").unwrap())
            .expect("mor"),
    };
    let morph = dragonage::morph::HeadMorph::parse(&morph_bytes).unwrap();
    let shape = crate::creature_model::HeadShape::of_nodes(&morph.nodes).unwrap();
    let eye_scene = assets::load_model_scene(&rm, &model.replace("uhm", "uem")).unwrap();
    let idle = match std::env::var("DUMP_IDLE") {
        Ok(name) => assets::load_anim(&rm, &name).expect("idle"),
        Err(_) => idle(),
    };
    let idle_t: f32 = std::env::var("DUMP_IDLE_T")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0);
    for morphed in [false, true] {
        let mut draw = draw.clone();
        let mut skel = skel.clone();
        let mut eye_vertices: Vec<[f32; 3]> = eye_scene.draws[0]
            .vertices
            .iter()
            .map(|v| v.position)
            .collect();
        if morphed {
            skel = skel.with_bind_offsets(&shape.offsets);
            if shape.face.len() == draw.vertices.len() {
                for (v, p) in draw.vertices.iter_mut().zip(&shape.face) {
                    v.position = *p;
                }
            }
            if shape.eyes.len() == eye_vertices.len() {
                eye_vertices = shape.eyes.clone();
            }
        }
        // The eyeball on the character's left side (x < 0): its centre and radius from the mesh
        let side: Vec<[f32; 3]> = eye_vertices
            .iter()
            .copied()
            .filter(|p| p[0] < 0.0)
            .collect();
        let n = side.len() as f32;
        let centre: [f32; 3] = std::array::from_fn(|a| side.iter().map(|p| p[a]).sum::<f32>() / n);
        let mut ds: Vec<f32> = side.iter().map(|&p| dist(p, centre)).collect();
        ds.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let radius = ds[ds.len() / 2];
        let mut eye_draw = eye_scene.draws[0].clone();
        for (v, p) in eye_draw.vertices.iter_mut().zip(&eye_vertices) {
            v.position = *p;
        }
        let eye_centre = |pal: &[Mat4]| -> [f32; 3] {
            let skinned = skin(&eye_draw, pal);
            let side: Vec<[f32; 3]> = skinned
                .iter()
                .zip(&eye_vertices)
                .filter(|(_, base)| base[0] < 0.0)
                .map(|(p, _)| *p)
                .collect();
            let n = side.len() as f32;
            std::array::from_fn(|a| side.iter().map(|p| p[a]).sum::<f32>() / n)
        };
        let rest = skin_palette_layers_additive(&skel, &[(&idle, idle_t, 1.0)], 1, None);
        let rest_positions = skin(&draw, &rest);
        let centre = eye_centre(&rest);
        let open = eye_visible(&rest_positions, &draw.indices, centre, radius, None);
        println!(
            "morph {morphed}: eyeball centre {centre:?} radius {radius:.4}, visible at rest {} points",
            open.len()
        );
        let gain: f32 = std::env::var("DUMP_GAIN")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.0);
        let mut blink = blink.clone();
        for track in &mut blink.tracks {
            for (_, q) in &mut track.rotations {
                // scale the turn: q = (axis sin(a/2), cos(a/2))
                let half = q[3].clamp(-1.0, 1.0).acos() * gain;
                let s = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2]).sqrt();
                if s > 1e-9 {
                    let k = half.sin() / s;
                    *q = [q[0] * k, q[1] * k, q[2] * k, half.cos()];
                }
            }
        }
        for k in 0..13 {
            let t = 3.1 + k as f32 * 0.02;
            let pal = skin_palette_layers_additive(
                &skel,
                &[(&idle, idle_t, 1.0), (&blink, t, 1.0)],
                1,
                None,
            );
            let positions = skin(&draw, &pal);
            let centre = eye_centre(&pal);
            let still = eye_visible(&positions, &draw.indices, centre, radius, Some(&open));
            println!(
                "   t={t:.2}: eyeball still visible {:.0} %",
                100.0 * still.len() as f32 / open.len().max(1) as f32
            );
        }
    }
}

/// DUMP (pass 293): the signed turn about x of a lid bone's track from the skeleton's bind, over time.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_lid_turn_over_time() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let ani = std::env::var("DUMP_ANI").unwrap_or("mh_m.p".into());
    let model = std::env::var("DUMP_MODEL").unwrap_or("df_uhm_basa_0".into());
    let bone = std::env::var("DUMP_BONE").unwrap_or("eyeBlink_Left".into());
    let clip = assets::load_anim(&rm, &ani).expect("clip");
    let skel = assets::load_skeleton(&rm, &model)
        .unwrap()
        .expect("skeleton");
    let node = skel
        .nodes
        .iter()
        .find(|n| n.name.eq_ignore_ascii_case(&bone))
        .unwrap();
    let bind = node.bind.rotation;
    let inv = [-bind[0], -bind[1], -bind[2], bind[3]];
    let track = clip.track(&bone).expect("track");
    println!("{ani} {bone}: duration {}", clip.duration);
    let mut t = 0.0;
    while t < clip.duration {
        let q = track.sample(t).rotation.unwrap_or(bind);
        let r = render::anim_dragonage::quat_mul(inv, q);
        // the signed angle about x of the relative rotation
        let angle = 2.0 * r[0].atan2(r[3]).to_degrees();
        let pos = track.sample(t).position;
        println!("  t {t:.2} turn about x {angle:+.1} deg pos {pos:?}");
        t += 0.25;
    }
}

/// DUMP (pass 293): the blink curves of the install's `.fxe` lines: how often, how high, how long.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_fxe_blinks() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let ty = aurora::filetype::from_extension("fxe").unwrap();
    let limit: usize = std::env::var("DUMP_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400);
    let mut curve_names: std::collections::BTreeMap<String, usize> = Default::default();
    let (mut lines, mut with_blink, mut blinks, mut seconds) = (0usize, 0usize, 0usize, 0.0f32);
    let mut peaks: Vec<f32> = Vec::new();
    let mut widths: Vec<f32> = Vec::new();
    let mut shown = 0;
    for (name, t) in names.iter().filter(|(_, t)| *t == ty).take(limit) {
        let Ok(data) = rm.get(name, *t) else { continue };
        let Ok(dragonage::facefx::FaceFx::Anims(set)) = dragonage::facefx::parse(&data) else {
            continue;
        };
        for anim in &set.anims {
            lines += 1;
            seconds += anim.duration();
            for c in &anim.curves {
                if c.name.to_lowercase().contains("blink") {
                    *curve_names.entry(c.name.clone()).or_default() += 1;
                }
            }
            let Some(curve) = anim.curve("Blink") else {
                continue;
            };
            with_blink += 1;
            // blinks: runs of keys above 0.5 of the curve's peak
            let top = curve.keys.iter().map(|k| k.value).fold(0.0, f32::max);
            let mut start: Option<f32> = None;
            let mut n = 0;
            for w in 0..=2000 {
                let t = w as f32 * 0.01;
                let v = curve.value_at(t);
                match (start, v > 0.5) {
                    (None, true) => start = Some(t),
                    (Some(s), false) => {
                        widths.push(t - s);
                        n += 1;
                        start = None;
                    }
                    _ => {}
                }
            }
            blinks += n;
            peaks.push(top);
            if shown < 4 {
                shown += 1;
                println!(
                    "{name} {}: {} keys, duration {:.2}, peak {top:.2}",
                    anim.name,
                    curve.keys.len(),
                    anim.duration()
                );
                for k in curve.keys.iter().take(16) {
                    println!(
                        "   t {:.3} v {:.2} slopes {:.2} {:.2}",
                        k.time, k.value, k.slope_in, k.slope_out
                    );
                }
            }
        }
    }
    peaks.sort_by(|a, b| a.partial_cmp(b).unwrap());
    widths.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let q = |v: &Vec<f32>, f: f32| v.get(((v.len() as f32 - 1.0) * f) as usize).copied();
    println!(
        "{lines} lines, {seconds:.0} s, {with_blink} with a Blink curve, {blinks} blinks above 0.5"
    );
    println!("curve names with blink: {curve_names:?}");
    println!(
        "peak min/median/max {:?} {:?} {:?}",
        q(&peaks, 0.0),
        q(&peaks, 0.5),
        q(&peaks, 1.0)
    );
    println!(
        "width above 0.5, s: 10% {:?} median {:?} 90% {:?}; blinks per second of speech {:.3}",
        q(&widths, 0.1),
        q(&widths, 0.5),
        q(&widths, 0.9),
        blinks as f32 / seconds.max(1.0)
    );
}

/// DUMP (pass 293): write the hero's head morph of a save (`DUMP_SAVES`, else `DAO_SAVES`; `DUMP_SLOT` default
/// Slot_1) to `DUMP_OUT`. `DUMP_SAVES` is read first because `frontend::tests::the_in_game_menu_loads_a_save` sets
/// `DAO_SAVES` to a temp folder for the whole process while the tests run in parallel (pass 342).
#[test]
#[ignore = "needs a save folder"]
fn dump_hero_morph() {
    let saves = std::env::var("DUMP_SAVES")
        .or_else(|_| std::env::var("DAO_SAVES"))
        .expect("set DUMP_SAVES or DAO_SAVES");
    let dir = std::path::PathBuf::from(saves);
    let slot = std::env::var("DUMP_SLOT").unwrap_or("Slot_1".into());
    let bytes = std::fs::read(dir.join(slot).join("savegame.das")).unwrap();
    let root = dragonage::das::parse(&bytes).unwrap();
    let restore = dragonage::save_session::restore_from_tree(&root).unwrap();
    let out = std::env::var("DUMP_OUT").expect("set DUMP_OUT");
    std::fs::write(&out, &restore.hero.head_morph).unwrap();
    let head = dragonage::morph::HeadMorph::parse(&restore.hero.head_morph).unwrap();
    for n in &head.nodes {
        if !n.vertices.is_empty() {
            println!("node {} vertices {}", n.name, n.vertices.len());
        }
    }
    let moved: Vec<_> = head
        .nodes
        .iter()
        .filter(|n| n.moves_a_bone())
        .map(|n| (n.name.clone(), n.translation))
        .collect();
    println!("{} bone moves: {moved:?}", moved.len());
}

/// DUMP (pass 293): the rotation keys of `mh_o.eyelids`' upper lid that are not the rest.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_overlay_keys() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let clip = assets::load_anim(&rm, "mh_o.eyelids").expect("clip");
    let track = clip.track("eyeBlink_Left").unwrap();
    println!("duration {} keys {}", clip.duration, track.rotations.len());
    for &(t, q) in &track.rotations {
        let angle = 2.0 * q[3].abs().clamp(0.0, 1.0).acos().to_degrees();
        if angle > 0.5 {
            println!("  t {t:.3} angle {angle:.1}");
        }
    }
}

/// DUMP (pass 650): the shape targets a head preset names (`DUMP_MOP`, default `hm_cps_p02`): each one's weight, its
/// draws' materials and vertex counts against the base head's, and how far its vertices are from the base's.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_preset_targets() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let mop = std::env::var("DUMP_MOP").unwrap_or("hm_cps_p02".into());
    let bytes = rm
        .get(&mop, aurora::filetype::from_extension("mop").unwrap())
        .expect("mop");
    let preset = dragonage::chargen::HeadPreset::parse(&bytes).unwrap();
    println!("parts {:?}", preset.parts);
    let base = assets::load_model_scene(&rm, &preset.parts[0]).expect("base");
    for d in &base.draws {
        println!("base draw {} vertices {}", d.material, d.vertices.len());
    }
    for (name, weight) in &preset.targets {
        match assets::load_model_scene(&rm, &name.to_lowercase()) {
            Ok(scene) => {
                for d in &scene.draws {
                    let twin = base
                        .draws
                        .iter()
                        .find(|b| b.vertices.len() == d.vertices.len());
                    let far = twin.map(|b| {
                        b.vertices
                            .iter()
                            .zip(&d.vertices)
                            .map(|(x, y)| dist(x.position, y.position))
                            .fold(0.0f32, f32::max)
                    });
                    println!(
                        "{name} w {weight}: draw {} vertices {} same-count base {} max distance {:?}",
                        d.material,
                        d.vertices.len(),
                        twin.is_some(),
                        far
                    );
                }
            }
            Err(e) => println!("{name} w {weight}: {e}"),
        }
    }
}

/// DUMP (pass 650): do the head meshes of the shape targets share the base head's vertices? For the targets of a
/// preset with the base's `UH_` twin's vertex count: the distance of each to that twin, and how many vertices of the
/// creature's own head (`HM_UHM_BASa_0`) have a vertex of the twin within 1 mm.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_preset_target_correspondence() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let head = assets::load_model_scene(&rm, "hm_uhm_basa_0").expect("head");
    let twin = assets::load_model_scene(&rm, "uh_uhm_basa_0").expect("twin");
    let (h, t) = (&head.draws[0].vertices, &twin.draws[0].vertices);
    let matched = h
        .iter()
        .filter(|a| t.iter().any(|b| dist(a.position, b.position) < 0.001))
        .count();
    println!(
        "head {} twin {} head vertices with a twin vertex within 1 mm: {matched}",
        h.len(),
        t.len()
    );
    for name in [
        "uh_jaw_03a_0",
        "uh_jaw_07a_0",
        "uh_chk_01a_0",
        "uh_nos_11a_0",
        "uh_brw_05a_0",
    ] {
        let scene = assets::load_model_scene(&rm, name).expect("target");
        let v = &scene.draws[0].vertices;
        if v.len() == t.len() {
            let far = v
                .iter()
                .zip(t)
                .map(|(a, b)| dist(a.position, b.position))
                .fold(0.0f32, f32::max);
            let mean = v
                .iter()
                .zip(t)
                .map(|(a, b)| dist(a.position, b.position))
                .sum::<f32>()
                / v.len() as f32;
            println!(
                "{name}: {} vertices, max distance to the twin {far:.4} m, mean {mean:.5}",
                v.len()
            );
        } else {
            println!("{name}: {} vertices (the twin has {})", v.len(), t.len());
        }
    }
}

/// DUMP (pass 653): the frame and index order of the head against its shape-target twin: bounding boxes, the
/// centroid offset, and the nearest-neighbour distance of every head vertex to the twin once the centroids agree.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
#[allow(clippy::needless_range_loop)]
fn dump_head_vs_twin_frame() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let head = assets::load_model_scene(&rm, "hm_uhm_basa_0").expect("head");
    let twin = assets::load_model_scene(&rm, "uh_uhm_basa_0").expect("twin");
    let (h, t) = (&head.draws[0].vertices, &twin.draws[0].vertices);
    let bb = |v: &Vec<viewer::scene::Vertex>| {
        let mut lo = [f32::MAX; 3];
        let mut hi = [f32::MIN; 3];
        for x in v {
            for k in 0..3 {
                lo[k] = lo[k].min(x.position[k]);
                hi[k] = hi[k].max(x.position[k]);
            }
        }
        (lo, hi)
    };
    println!("head bbox {:?}\ntwin bbox {:?}", bb(h), bb(t));
    let cen = |v: &Vec<viewer::scene::Vertex>| {
        let mut c = [0.0f32; 3];
        for x in v {
            for k in 0..3 {
                c[k] += x.position[k] / v.len() as f32;
            }
        }
        c
    };
    let (ch, ct) = (cen(h), cen(t));
    println!("centroids {ch:?} {ct:?}");
    for off in [[0.0; 3], [ch[0] - ct[0], ch[1] - ct[1], ch[2] - ct[2]]] {
        let mut within = [0usize; 4];
        let mut idx_same = 0;
        for (i, a) in h.iter().enumerate() {
            let (mut best, mut bj) = (f32::MAX, 0);
            for (j, b) in t.iter().enumerate() {
                let p = [
                    b.position[0] + off[0],
                    b.position[1] + off[1],
                    b.position[2] + off[2],
                ];
                let d = dist(a.position, p);
                if d < best {
                    best = d;
                    bj = j;
                }
            }
            for (k, lim) in [0.0005f32, 0.002, 0.01, 0.05].iter().enumerate() {
                if best < *lim {
                    within[k] += 1;
                }
            }
            if bj == i {
                idx_same += 1;
            }
        }
        println!("offset {off:?}: nearest within .5mm/2mm/1cm/5cm of {} head verts: {within:?}, same index {idx_same}", h.len());
    }
    // uv0 identity: how many head vertices share their uv0 with a twin vertex, and do the positions then agree?
    let mut shared = 0;
    let mut agree = 0;
    for a in h {
        if let Some(b) = t.iter().find(|b| b.uv0 == a.uv0) {
            shared += 1;
            if dist(a.position, b.position) < 0.002 {
                agree += 1;
            }
        }
    }
    println!("head verts whose uv0 a twin vertex has: {shared}, of those within 2 mm: {agree}");
    // The uv0 as a key: of the twin vertices with the head vertex's uv0, take the nearest by position.
    let mut by_uv: std::collections::HashMap<[u32; 2], Vec<usize>> = Default::default();
    for (j, b) in t.iter().enumerate() {
        by_uv
            .entry([b.uv0[0].to_bits(), b.uv0[1].to_bits()])
            .or_default()
            .push(j);
    }
    let mut dists = Vec::new();
    let mut multi = 0;
    for a in h {
        let c = &by_uv[&[a.uv0[0].to_bits(), a.uv0[1].to_bits()]];
        if c.len() > 1 {
            multi += 1;
        }
        dists.push(
            c.iter()
                .map(|&j| dist(a.position, t[j].position))
                .fold(f32::MAX, f32::min),
        );
    }
    dists.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = dists.len();
    println!(
        "uv-keyed nearest: {multi} heads have several twin vertices on their uv; distance median {:.5} p90 {:.5} p99 {:.5} max {:.5}",
        dists[n / 2], dists[n * 9 / 10], dists[n * 99 / 100], dists[n - 1]
    );
    // The pairs' mean offset, then the spread about it.
    let pairs: Vec<(usize, usize)> = h
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let c = &by_uv[&[a.uv0[0].to_bits(), a.uv0[1].to_bits()]];
            let j = *c
                .iter()
                .min_by(|&&x, &&y| {
                    dist(a.position, t[x].position)
                        .partial_cmp(&dist(a.position, t[y].position))
                        .unwrap()
                })
                .unwrap();
            (i, j)
        })
        .collect();
    let mut mean = [0.0f32; 3];
    for &(i, j) in &pairs {
        for k in 0..3 {
            mean[k] += (h[i].position[k] - t[j].position[k]) / pairs.len() as f32;
        }
    }
    let mut res: Vec<f32> = pairs
        .iter()
        .map(|&(i, j)| {
            dist(
                h[i].position,
                [
                    t[j].position[0] + mean[0],
                    t[j].position[1] + mean[1],
                    t[j].position[2] + mean[2],
                ],
            )
        })
        .collect();
    res.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!(
        "mean offset {mean:?}; residual median {:.5} p90 {:.5} max {:.5}",
        res[n / 2],
        res[n * 9 / 10],
        res[n - 1]
    );
    println!("twin distinct uvs {}, head distinct uvs {}", by_uv.len(), {
        let mut u: Vec<[u32; 2]> = h
            .iter()
            .map(|a| [a.uv0[0].to_bits(), a.uv0[1].to_bits()])
            .collect();
        u.sort();
        u.dedup();
        u.len()
    });
}

/// DUMP (pass 653): how far the shape the preset's targets make (`creature_model::preset_shape_nodes`) moves the
/// head's face, eye and lash vertices, for the whole preset and with each group's weights left out in turn.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_preset_shape_displacement() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let mop = std::env::var("DUMP_MOP").unwrap_or("hm_cps_p02".into());
    let bytes = rm
        .get(&mop, aurora::filetype::from_extension("mop").unwrap())
        .expect("mop");
    let preset = dragonage::chargen::HeadPreset::parse(&bytes).unwrap();
    let parts: Vec<String> = preset
        .parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect();
    let mut sums = std::collections::BTreeMap::<String, f32>::new();
    for (n, w) in &preset.targets {
        let key = if n.to_ascii_lowercase().contains("_bas") {
            "base"
        } else {
            n.split('_').nth(1).unwrap_or("")
        };
        *sums.entry(key.to_string()).or_default() += w;
    }
    println!("weight sums by middle token {sums:?}");
    let report = |label: &str, targets: &[(String, f32)]| {
        let nodes = crate::creature_model::preset_shape_nodes(&rm, &parts, targets);
        for node in nodes {
            let model = match node.name.as_str() {
                "FaceM1" => "hm_uhm_basa_0",
                "EyesM1" => "hm_uem_basa_0",
                _ => "hm_ulm_basa_0",
            };
            let scene = assets::load_model_scene(&rm, model).unwrap();
            let base = &scene.draws[0].vertices;
            let d: Vec<f32> = base
                .iter()
                .zip(&node.vertices)
                .map(|(b, p)| dist(b.position, *p))
                .collect();
            let max = d.iter().cloned().fold(0.0f32, f32::max);
            let mean = d.iter().sum::<f32>() / d.len() as f32;
            println!(
                "{label}: {} {} vertices, moved by mean {mean:.5} max {max:.5} m",
                node.name,
                d.len()
            );
        }
    };
    report("whole preset", &preset.targets);
    for group in ["BRW", "NOS", "JAW", "CHK", "CHM", "EYE"] {
        let left: Vec<(String, f32)> = preset
            .targets
            .iter()
            .map(|(n, w)| {
                let hit = n
                    .split('_')
                    .nth(1)
                    .is_some_and(|g| g.eq_ignore_ascii_case(group));
                (n.clone(), if hit { 0.0 } else { *w })
            })
            .collect();
        report(&format!("without {group}"), &left);
    }
}

/// Install test (pass 653): the preset's targets move the face by millimetres (not by the 0.2 m an index-wise
/// blend of `UH_JAW_03a_0` would), and leaving a group's weights out changes the face.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn the_preset_shape_moves_the_face_a_little_and_a_group_changes_it() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let bytes = rm
        .get(
            "hm_cps_p02",
            aurora::filetype::from_extension("mop").unwrap(),
        )
        .expect("mop");
    let preset = dragonage::chargen::HeadPreset::parse(&bytes).unwrap();
    let parts: Vec<String> = preset
        .parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect();
    let face = |targets: &[(String, f32)]| {
        crate::creature_model::preset_shape_nodes(&rm, &parts, targets)
            .into_iter()
            .find(|n| n.name == "FaceM1")
            .expect("a face node")
            .vertices
    };
    let base = assets::load_model_scene(&rm, "hm_uhm_basa_0").unwrap();
    let whole = face(&preset.targets);
    assert_eq!(whole.len(), base.draws[0].vertices.len());
    let moved: Vec<f32> = base.draws[0]
        .vertices
        .iter()
        .zip(&whole)
        .map(|(b, p)| dist(b.position, *p))
        .collect();
    let max = moved.iter().cloned().fold(0.0f32, f32::max);
    assert!(
        max > 0.002 && max < 0.05,
        "the face moves by {max} m at most"
    );
    let no_jaw: Vec<(String, f32)> = preset
        .targets
        .iter()
        .map(|(n, w)| (n.clone(), if n.contains("_JAW_") { 0.0 } else { *w }))
        .collect();
    let without = face(&no_jaw);
    assert!(
        whole
            .iter()
            .zip(&without)
            .any(|(a, b)| dist(*a, *b) > 0.001),
        "the jaw targets change the face"
    );
}

/// DUMP (pass 663): the shape-target groups the creation's head presets use (the three letters after `UH_` and the like),
/// how many presets name each, and the talk table's strings 374691 to 374740 (the screen's slider labels).
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_preset_target_groups() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let mut groups: std::collections::BTreeMap<String, (usize, f32)> = Default::default();
    for race in ["h", "d", "e"] {
        for sex in ["m", "f"] {
            for n in 1..=8 {
                let name = format!("{race}{sex}_cps_p0{n}");
                let Ok(bytes) = rm.get(&name, aurora::filetype::from_extension("mop").unwrap())
                else {
                    continue;
                };
                let preset = dragonage::chargen::HeadPreset::parse(&bytes).unwrap();
                for (target, weight) in &preset.targets {
                    let key = target
                        .to_uppercase()
                        .split('_')
                        .take(2)
                        .collect::<Vec<_>>()
                        .join("_");
                    let entry = groups.entry(key).or_default();
                    entry.0 += 1;
                    entry.1 += weight.abs();
                }
            }
        }
    }
    for (group, (count, weight)) in &groups {
        println!("{group}: {count} entries, sum |w| {weight:.2}");
    }
    let table = dragonage::guibackend::load_talk_table(&rm).expect("talk table");
    for id in 374743..=374762u32 {
        println!("{id}: {:?}", table.text(id));
    }
}

/// Install test (pass 663): the mouth, ear and neck target groups of the human male presets (the new sliders): each group
/// that a preset names changes the face node (`FaceM1`) when its weights double; the mouth's must.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn the_mouth_ear_and_neck_groups_move_vertices() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let mut totals = [(0usize, 0usize); 3];
    for n in 1..=8 {
        let bytes = rm
            .get(
                &format!("hm_cps_p0{n}"),
                aurora::filetype::from_extension("mop").unwrap(),
            )
            .expect("mop");
        let preset = dragonage::chargen::HeadPreset::parse(&bytes).unwrap();
        let parts: Vec<String> = preset
            .parts
            .iter()
            .filter(|p| !p.is_empty())
            .cloned()
            .collect();
        let face = |targets: &[(String, f32)]| {
            crate::creature_model::preset_shape_nodes(&rm, &parts, targets)
                .into_iter()
                .find(|n| n.name == "FaceM1")
                .expect("a face node")
                .vertices
        };
        let whole = face(&preset.targets);
        for (k, group) in ["MTH", "EAR", "NEC"].into_iter().enumerate() {
            let of = |n: &str| n.to_uppercase().split('_').nth(1) == Some(group);
            let named = preset.targets.iter().filter(|(n, _)| of(n)).count();
            if named == 0 {
                continue;
            }
            let scaled: Vec<(String, f32)> = preset
                .targets
                .iter()
                .map(|(n, w)| (n.clone(), if of(n) { *w * 2.0 } else { *w }))
                .collect();
            let moved = whole
                .iter()
                .zip(&face(&scaled))
                .filter(|(a, b)| dist(**a, **b) > 0.0005)
                .count();
            println!("hm_cps_p0{n} {group}: {named} targets, {moved} vertices move by over 0.5 mm at double weight");
            totals[k].0 += named;
            totals[k].1 += moved;
        }
    }
    assert!(
        totals[0].0 > 0 && totals[0].1 > 0,
        "the mouth changes the face: {totals:?}"
    );
    println!("totals (targets, moved) mouth, ear, neck: {totals:?}");
}
