//! Ignored census tests of the blink (pass 297). They print numbers; run them with `DAO_PATH` set
//! and `--ignored --nocapture`.
#![allow(clippy::needless_range_loop, clippy::type_complexity)]

use render::anim_dragonage::{
    mat4_mul, skin_palette_layers_additive, transform_matrix, AnimData, Mat4, TrackIndex,
};
use render::model_dragonage::{msh_name, ModelData, MshFile};
use viewer::assets;

fn apply(m: &Mat4, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r])
}

/// DUMP (pass 297): pivots of the lid bones and where the lid ring goes at the blink's peak,
/// relative to the eyeball centre.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_lid_ring_path() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let model = std::env::var("DUMP_MODEL").unwrap_or("hf_uhm_basa_0".into());
    let actor_name = std::env::var("DUMP_ACTOR").unwrap_or("humanfemale".into());
    let scene = assets::load_model_scene(&rm, &model).unwrap();
    let skel = assets::load_skeleton(&rm, &model).unwrap().unwrap();
    let draw = &scene.draws[0];
    let eye_scene = assets::load_model_scene(&rm, &model.replace("uhm", "uem")).unwrap();
    let mut world: Vec<Mat4> = Vec::new();
    for n in &skel.nodes {
        let local = transform_matrix(&n.bind);
        world.push(match n.parent {
            Some(p) => mat4_mul(&world[p], &local),
            None => local,
        });
    }
    for name in [
        "Head",
        "eyeBlink_Left",
        "lowLid_Left",
        "eye_Left",
        "brow_left",
        "underEye_left",
    ] {
        let i = skel
            .nodes
            .iter()
            .position(|n| n.name.eq_ignore_ascii_case(name))
            .unwrap();
        println!("bind world {name}: {:?}", &world[i][12..15]);
    }
    let eye: Vec<[f32; 3]> = eye_scene.draws[0]
        .vertices
        .iter()
        .map(|v| v.position)
        .filter(|p| p[0] < 0.0)
        .collect();
    let n = eye.len() as f32;
    let centre: [f32; 3] = std::array::from_fn(|a| eye.iter().map(|p| p[a]).sum::<f32>() / n);
    let len = |p: [f32; 3]| (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
    let rel = |p: [f32; 3]| [p[0] - centre[0], p[1] - centre[1], p[2] - centre[2]];
    let mut ds: Vec<f32> = eye.iter().map(|&p| len(rel(p))).collect();
    ds.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!(
        "eye centre {centre:?} radius min {:.4} median {:.4} max {:.4}",
        ds[0],
        ds[ds.len() / 2],
        ds[ds.len() - 1]
    );
    let timing = assets::load_anim(&rm, "mh_o.eyelids").unwrap();
    let fxa = aurora::filetype::from_extension("fxa").unwrap();
    let dragonage::facefx::FaceFx::Actor(actor) =
        dragonage::facefx::parse(&rm.get(&actor_name, fxa).unwrap()).unwrap()
    else {
        panic!()
    };
    let blink = crate::face::facefx_blink_clip(&actor, &timing).unwrap();
    let idle = match std::env::var("DUMP_IDLE") {
        Ok(name) => assets::load_anim(&rm, &name).unwrap(),
        Err(_) => AnimData {
            additive: false,
            ignore_scale: false,
            name: "idle".into(),
            duration: 1.0,
            tracks: Vec::new(),
            skipped: Vec::new(),
            index: TrackIndex::default(),
        },
    };
    let rest = skin_palette_layers_additive(&skel, &[(&idle, 0.0, 1.0)], 1, None);
    let peak =
        skin_palette_layers_additive(&skel, &[(&idle, 0.0, 1.0), (&blink, 3.2, 1.0)], 1, None);
    for name in [
        "Head",
        "eyeBlink_Left",
        "lowLid_Left",
        "eye_Left",
        "brow_left",
    ] {
        let b = skel
            .nodes
            .iter()
            .find(|n| n.name == name)
            .unwrap()
            .bone
            .unwrap();
        let (r, p) = (&rest[b], &peak[b]);
        println!(
            "palette {name}: rest trace {:.4} t {:?} | peak trace {:.4} t {:?}",
            r[0] + r[5] + r[10],
            &r[12..15],
            p[0] + p[5] + p[10],
            &p[12..15]
        );
    }
    let eye_inf = eye_scene.draws[0].influences.as_ref().unwrap();
    let eye_centre = |pal: &[Mat4]| -> [f32; 3] {
        let mut sum = [0.0f32; 3];
        let mut count = 0.0;
        for (v, vert) in eye_scene.draws[0].vertices.iter().enumerate() {
            if vert.position[0] >= 0.0 {
                continue;
            }
            let mut out = [0.0; 3];
            for k in 0..4 {
                let w = eye_inf[v].weights[k];
                if w > 0.0 {
                    let p = apply(&pal[eye_inf[v].joints[k] as usize], vert.position);
                    for a in 0..3 {
                        out[a] += w * p[a];
                    }
                }
            }
            for a in 0..3 {
                sum[a] += out[a];
            }
            count += 1.0;
        }
        sum.map(|x| x / count)
    };
    let (centre_rest, centre_peak) = (eye_centre(&rest), eye_centre(&peak));
    println!("eye centre posed: rest {centre_rest:?} peak {centre_peak:?}");
    let relr = |p: [f32; 3]| {
        [
            p[0] - centre_rest[0],
            p[1] - centre_rest[1],
            p[2] - centre_rest[2],
        ]
    };
    let relp = |p: [f32; 3]| {
        [
            p[0] - centre_peak[0],
            p[1] - centre_peak[1],
            p[2] - centre_peak[2],
        ]
    };
    let inf = draw.influences.as_ref().unwrap();
    let skinned = |v: usize, pal: &[Mat4]| -> [f32; 3] {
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
    };
    let lid_bone = skel
        .nodes
        .iter()
        .find(|n| n.name == "eyeBlink_Left")
        .unwrap()
        .bone
        .unwrap() as u32;
    if std::env::var_os("DUMP_RING").is_some() {
        // every vertex within 25 mm of the eye centre in x and z and in front of it, by height
        let mut rows: Vec<(f32, String)> = Vec::new();
        for v in 0..draw.vertices.len() {
            let r = relr(skinned(v, &rest));
            if (r[0] * r[0] + r[2] * r[2]).sqrt() < 0.016 && r[1] > 0.008 && r[0] < 0.02 {
                let p = relp(skinned(v, &peak));
                let bones: Vec<String> = (0..4)
                    .filter(|&k| inf[v].weights[k] > 0.03)
                    .map(|k| {
                        format!(
                            "{}:{:.2}",
                            skel.nodes[skel.bone_nodes[inf[v].joints[k] as usize]].name,
                            inf[v].weights[k]
                        )
                    })
                    .collect();
                rows.push((
                    r[2],
                    format!(
                        "v{v} dx {:+.4} dy {:+.4} dz {:+.4} -> peak dz {:+.4} dy {:+.4} {}",
                        r[0],
                        r[1],
                        r[2],
                        p[2],
                        p[1],
                        bones.join(" ")
                    ),
                ));
            }
        }
        rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        for (_, row) in rows {
            println!("{row}");
        }
    }
    // Triangles that lie over a point of the eyeball (x, z offsets) in front view, at rest and peak
    for (dx, dz) in [(0.0f32, 0.0f32), (0.0, 0.004), (0.0, -0.004), (0.0, 0.008)] {
        for (label, pal) in [("rest", &rest), ("peak", &peak)] {
            let pos: Vec<[f32; 3]> = (0..draw.vertices.len())
                .map(|v| {
                    if label == "rest" {
                        relr(skinned(v, pal))
                    } else {
                        relp(skinned(v, pal))
                    }
                })
                .collect();
            let mut hits = Vec::new();
            for t in draw.indices.chunks(3) {
                let [a, b, c] = [t[0] as usize, t[1] as usize, t[2] as usize];
                let (pa, pb, pc) = (pos[a], pos[b], pos[c]);
                let edge = |p: [f32; 3], q: [f32; 3]| {
                    (q[0] - p[0]) * (dz - p[2]) - (q[2] - p[2]) * (dx - p[0])
                };
                let (e1, e2, e3) = (edge(pa, pb), edge(pb, pc), edge(pc, pa));
                let inside =
                    (e1 >= 0.0 && e2 >= 0.0 && e3 >= 0.0) || (e1 <= 0.0 && e2 <= 0.0 && e3 <= 0.0);
                let y = (pa[1] + pb[1] + pc[1]) / 3.0;
                if inside && y > 0.0 {
                    hits.push(format!("({a},{b},{c} y {y:+.4})"));
                }
            }
            println!("{label} over ({dx:+.3},{dz:+.3}): {}", hits.join(" "));
        }
    }
    println!("vertex: weight on lid | rest rel eye centre | peak");
    for v in 0..draw.vertices.len() {
        let w: f32 = (0..4)
            .filter(|&k| inf[v].joints[k] == lid_bone)
            .map(|k| inf[v].weights[k])
            .sum();
        let r = relr(skinned(v, &rest));
        if w > 0.4 && len(r) < 0.03 && r[0].abs() < 0.02 {
            let p = relp(skinned(v, &peak));
            println!(
                "v{v} w {w:.2} | {:+.4} {:+.4} {:+.4} |{:.4}| | {:+.4} {:+.4} {:+.4} |{:.4}|",
                r[0],
                r[1],
                r[2],
                len(r),
                p[0],
                p[1],
                p[2],
                len(p)
            );
        }
    }
}

/// DUMP (pass 297): the skin elements of the head chunk, the raw weight sums and a sample of the
/// vertices that hang on the left upper lid.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_skin_elements() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let model = std::env::var("DUMP_MODEL").unwrap_or("hf_uhm_basa_0".into());
    let mmh = rm
        .get(&model, aurora::filetype::from_extension("mmh").unwrap())
        .unwrap();
    let msh_ref = msh_name(&mmh).unwrap();
    let msh_ref = msh_ref.trim_end_matches(".msh");
    println!("msh {msh_ref}");
    let msh_bytes = rm
        .get(msh_ref, aurora::filetype::from_extension("msh").unwrap())
        .unwrap();
    let msh = MshFile::parse(&msh_bytes).unwrap();
    for chunk in &msh.chunks {
        println!(
            "chunk {} count {} size {}",
            chunk.name, chunk.vertex_count, chunk.vertex_size
        );
        for e in &chunk.elements {
            println!("   {:?} {:?} at {}", e.usage, e.format, e.offset);
        }
    }
    let data = ModelData::parse(&mmh, Some(&msh_bytes)).unwrap();
    let skel = viewer::assets::load_skeleton(&rm, &model).unwrap().unwrap();
    for mesh in &data.meshes {
        let v = &mesh.vertices;
        let (mut lo, mut hi, mut sum_total) = (9.0f32, 0.0f32, 0.0f32);
        for w in &v.bone_weights {
            let s: f32 = w.iter().sum();
            lo = lo.min(s);
            hi = hi.max(s);
            sum_total += s;
        }
        println!(
            "mesh {} verts {} weight sum min {lo} max {hi} mean {} table {:?}",
            mesh.material_name,
            v.positions.len(),
            sum_total / v.bone_weights.len().max(1) as f32,
            mesh.bones
        );
        let mut shown = 0;
        for (i, idx) in v.bone_indices.iter().enumerate() {
            let w = v.bone_weights[i];
            let names: Vec<String> = (0..4)
                .map(|k| {
                    let local = idx[k] as usize;
                    let bone = mesh.bones.get(local).copied().unwrap_or(local as u32);
                    skel.nodes[skel.bone_nodes[bone as usize]].name.clone()
                })
                .collect();
            if names
                .iter()
                .zip(w)
                .any(|(n, w)| n == "eyeBlink_Left" && w > 0.0)
                && shown < 40
            {
                shown += 1;
                println!(
                    "  v{i} pos {:?} idx {idx:?} w {w:?} {names:?}",
                    v.positions[i]
                );
            }
        }
    }
}

/// DUMP (pass 297): the raw keys of the lid tracks of a clip and the bind of the bones.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_idle_lid_tracks() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let ani = std::env::var("DUMP_ANI").unwrap_or("mh_m.p".into());
    let model = std::env::var("DUMP_MODEL").unwrap_or("em_uhm_basa_0".into());
    let clip = assets::load_anim(&rm, &ani).unwrap();
    let skel = assets::load_skeleton(&rm, &model).unwrap().unwrap();
    println!(
        "{ani}: {} tracks, duration {}",
        clip.tracks.len(),
        clip.duration
    );
    for name in [
        "eyeBlink_Left",
        "lowLid_Left",
        "eye_Left",
        "brow_left",
        "Head",
        "jawBone",
    ] {
        let node = skel.nodes.iter().find(|n| n.name == name).unwrap();
        println!(
            "{name}: bind t {:?} q {:?}",
            node.bind.translation, node.bind.rotation
        );
        match clip.track(name) {
            None => println!("   no track"),
            Some(t) => {
                println!(
                    "   {} position keys, {} rotation keys",
                    t.positions.len(),
                    t.rotations.len()
                );
                for (time, p) in t.positions.iter().take(4) {
                    println!("   pos {time:.3} {p:?}");
                }
                for (time, q) in t.rotations.iter().take(4) {
                    println!("   rot {time:.3} {q:?}");
                }
            }
        }
    }
    let mut with_zero = 0;
    for t in &clip.tracks {
        if t.positions
            .first()
            .is_some_and(|(_, p)| p.iter().all(|x| x.abs() < 1e-6))
        {
            with_zero += 1;
            print!("{} ", t.bone);
        }
    }
    println!("\ntracks whose first position is zero: {with_zero}");
}

/// DUMP (pass 297): are the translation keys of the install's clips absolute (near the node's bind
/// translation) or relative (near zero)? Counted per bone over every clip, for the human skeleton.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_translation_kinds() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let skel = assets::load_skeleton(&rm, "em_uhm_basa_0")
        .unwrap()
        .unwrap();
    let ty = aurora::filetype::from_extension("ani").unwrap();
    let mut by_bone: std::collections::BTreeMap<String, (usize, usize, usize, f32)> =
        Default::default();
    let mut clips = 0;
    for (name, t) in names.iter().filter(|(_, t)| *t == ty) {
        let Ok(data) = rm.get(name, *t) else { continue };
        let Ok(clip) = AnimData::parse(&data) else {
            continue;
        };
        clips += 1;
        for track in &clip.tracks {
            let Some((_, first)) = track.positions.first() else {
                continue;
            };
            let Some(node) = skel
                .nodes
                .iter()
                .find(|n| n.name.eq_ignore_ascii_case(&track.bone))
            else {
                continue;
            };
            let norm = |p: [f32; 3]| (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
            let d_bind = norm([
                first[0] - node.bind.translation[0],
                first[1] - node.bind.translation[1],
                first[2] - node.bind.translation[2],
            ]);
            let d_zero = norm(*first);
            let e = by_bone.entry(track.bone.to_lowercase()).or_default();
            if norm(node.bind.translation) < 0.004 {
                e.2 += 1;
            } else if d_bind < d_zero {
                e.0 += 1;
            } else {
                e.1 += 1;
            }
            e.3 = norm(node.bind.translation);
        }
    }
    println!("{clips} clips; per bone: absolute, relative(near zero), bind-near-zero, |bind|");
    for (bone, (a, r, z, b)) in &by_bone {
        println!("{bone}: absolute {a} relative {r} neutral {z} |bind| {b:.3}");
    }
}

/// DUMP (pass 297): top-level flags of the ANI files (4011 to 4013 and 4040), counted,
/// with the clips that have translation tracks per value of 4011 and some of their names.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_ani_flags() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let ty = aurora::filetype::from_extension("ani").unwrap();
    let mut counts: std::collections::BTreeMap<(u64, u64, u64, u64), (usize, usize, Vec<String>)> =
        Default::default();
    for (name, t) in names.iter().filter(|(_, t)| *t == ty) {
        let Ok(data) = rm.get(name, *t) else { continue };
        let Ok(gff) = aurora::gff4::Gff4::parse(data.to_vec()) else {
            continue;
        };
        let top = gff.top_level();
        let f = |l: u32| top.get_uint(l).ok().flatten().unwrap_or(u64::MAX);
        let key = (f(4011), f(4012), f(4013), f(4040));
        let has_pos = rm
            .get(name, *t)
            .ok()
            .and_then(|d| AnimData::parse(&d).ok())
            .is_some_and(|c| c.tracks.iter().any(|t| !t.positions.is_empty()));
        let e = counts.entry(key).or_default();
        e.0 += 1;
        if has_pos {
            e.1 += 1;
            if e.2.len() < 6 {
                e.2.push(name.clone());
            }
        }
    }
    for (k, (n, with_pos, examples)) in counts {
        println!("4011 {} 4012 {} 4013 {} 4040 {}: {n} clips, {with_pos} with translation tracks {examples:?}", k.0, k.1, k.2, k.3);
    }
}

/// DUMP (pass 297): for one bone (`DUMP_BONE`), the first and middle translation key of some clips against the bind.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn dump_bone_translations() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let bone = std::env::var("DUMP_BONE").unwrap_or("leftknee".into());
    let skel = assets::load_skeleton(&rm, "em_uhm_basa_0")
        .unwrap()
        .unwrap();
    let node = skel
        .nodes
        .iter()
        .find(|n| n.name.eq_ignore_ascii_case(&bone))
        .unwrap();
    println!("{bone} bind t {:?}", node.bind.translation);
    let ty = aurora::filetype::from_extension("ani").unwrap();
    let mut shown = 0;
    for (name, t) in names.iter().filter(|(_, t)| *t == ty) {
        let Ok(data) = rm.get(name, *t) else { continue };
        let Ok(clip) = AnimData::parse(&data) else {
            continue;
        };
        if let Some(track) = clip.track(&bone) {
            if track.positions.is_empty() || shown > 8 {
                continue;
            }
            shown += 1;
            let mid = track.positions[track.positions.len() / 2];
            println!(
                "{name}: {} keys first {:?} mid t {:.2} {:?}",
                track.positions.len(),
                track.positions[0].1,
                mid.0,
                mid.1
            );
        }
    }
}
