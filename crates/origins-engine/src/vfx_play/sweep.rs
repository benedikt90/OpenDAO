//! Pass 687: the sweep of every visual effect the base game can apply (`gaps/presentation-vfx-audio.md`).
//!
//! `every_base_visual_effect_loads_and_draws_on_real_data` takes each `vfx_base` row and each row the install's
//! tables name (an ability's conjure and impacts, an item property, an appearance, a placeable's destruction, a
//! trap, a shape change, an ability's effect), starts it on a creature the way the window does
//! (`VfxPlay::request` then `VfxPlay::frame`), steps it for three seconds at 60 frames a second and draws samples of the frames offscreen
//! through the renderer. One TSV line per row goes to `$VFX_SWEEP_OUT`, the summary to stderr.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use aurora::gda::Table;
use dragonage::world::World;
use glam::Vec3;
use render::model_dragonage::ModelNode;
use viewer::camera::Camera;
use viewer::gpu::{headless, Renderer, OFFSCREEN_FORMAT};
use viewer::scene::{Draw, Scene, Surface, Texture, Vertex};
use viewer::window::Live;

use super::VfxPlay;

/// The tables and columns of the install that name a `vfx_base` row (every nonzero cell of each is a row id; the
/// other `Crust*` columns hold `crusts.gda` ids, which are not `vfx_base` rows).
const REFERENCES: [(&str, &str); 14] = [
    ("abi_base", "ConjureVFX"),
    ("abi_base", "VFX_Impact0"),
    ("abi_base", "VFX_Impact1"),
    ("ability_effects", "VFX"),
    ("apr_base", "Crust_Effect"),
    ("apr_base", "AppearVFX"),
    ("itemprps", "VFX"),
    ("itemprps", "ProjectileCrust"),
    ("partypicker", "VFX"),
    ("placeable_types", "DestroyVFX"),
    ("placeable_types", "CrustVFX"),
    ("shapechange", "Crust"),
    ("traps", "AOEVFX"),
    ("traps", "ProjectileCrust"),
];

/// What the sweep found for one row.
#[derive(Default)]
struct Found {
    /// The model could not be found or parsed (or the row names none).
    model: Option<&'static str>,
    emitters: usize,
    meshes: usize,
    lights: usize,
    splats: usize,
    /// The model has a remote material: a decal on the creature's body, which the sweep's bare scene cannot show.
    remote: bool,
    /// Distortion emitters (heat haze and shockwaves).
    distortion: usize,
    /// Materials that did not resolve to a texture: `name: error`.
    bad_materials: Vec<String>,
    /// Most draw vertices of any sampled frame (particles, meshes and splats).
    vertices: usize,
    /// Most pixels of a sampled frame that differ from the empty frame.
    pixels: usize,
}

fn walk<'a>(nodes: &'a [ModelNode], out: &mut Vec<&'a ModelNode>) {
    for node in nodes {
        out.push(node);
        walk(&node.children, out);
    }
}

/// The class of a row, in the order the table in the pass section lists them.
fn class(f: &Found) -> &'static str {
    if let Some(why) = f.model {
        return why;
    }
    if !f.bad_materials.is_empty() {
        return "material does not resolve";
    }
    let draws = f.emitters > 0 || f.meshes > 0 || f.splats > 0;
    if !draws && f.remote {
        return "body decal only (not drawable here)";
    }
    if !draws {
        return if f.distortion > 0 {
            if f.pixels > 0 {
                "refracts background"
            } else {
                "distortion only, no visible displacement"
            }
        } else if f.lights > 0 {
            "light only"
        } else {
            "empty model"
        };
    }
    if f.pixels == 0 {
        if f.vertices > 0 {
            "draws vertices, no pixels in frame"
        } else if f.remote {
            "body decal only (not drawable here)"
        } else {
            "draws nothing"
        }
    } else {
        "ok"
    }
}

#[test]
#[ignore = "needs DAO_PATH; writes the sweep to $VFX_SWEEP_OUT; $VFX_SWEEP_PNG_DIR saves a picture of each row listed in $VFX_SWEEP_PNG_ROWS"]
fn every_base_visual_effect_loads_and_draws_on_real_data() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let out = std::path::PathBuf::from(std::env::var("VFX_SWEEP_OUT").expect("set VFX_SWEEP_OUT"));
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        assert!(
            parent.is_dir(),
            "missing sweep output directory {}",
            parent.display()
        );
    }
    let pngs: Vec<i32> = std::env::var("VFX_SWEEP_PNG_ROWS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    let png_dir = std::env::var("VFX_SWEEP_PNG_DIR").ok();
    let only: Vec<i32> = std::env::var("VFX_SWEEP_ONLY")
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    // The seconds each row is played ($VFX_SWEEP_SECONDS, 3 by default: the slow ambient emitters need more)
    let seconds: f32 = std::env::var("VFX_SWEEP_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3.0);
    let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let gda = aurora::filetype::from_extension("gda").expect("gda");
    let rm = Arc::new(rm);
    let table = |name: &str| Table::from_gda(&rm.get(name, gda).expect(name)).expect(name);

    // The rows, and how many table rows name each (its use)
    let mut uses: BTreeMap<i32, BTreeMap<String, usize>> = BTreeMap::new();
    let vfx = table("vfx_base");
    for i in 0..vfx.row_count() {
        let id = vfx.row(i).expect("row").int("ID");
        uses.entry(id).or_default();
    }
    for (name, column) in REFERENCES {
        let t = table(name);
        for i in 0..t.row_count() {
            let id = t.row(i).expect("row").float(column) as i32;
            if id != 0 {
                *uses
                    .entry(id)
                    .or_default()
                    .entry(format!("{name}.{column}"))
                    .or_default() += 1;
            }
        }
    }
    // A named row that the table does not have
    let in_table: std::collections::HashSet<i32> = (0..vfx.row_count())
        .map(|i| vfx.row(i).expect("row").int("ID"))
        .collect();

    let mut world = World::new(rm.clone());
    world.set_resource_names(&names);
    let pc = world.create_fake_pc();
    let rows = world.visual_effects();

    let gpu = headless().expect("a headless GPU");
    let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
    let camera = Camera::orbit(Vec3::new(0.0, 0.0, 1.0), 20.0, 10.0, 4.0, 1.0);
    let scene = reference_backdrop(&camera);
    let uploaded = renderer.upload(&gpu, &scene);
    let live = Live {
        gpu: &gpu,
        renderer: &renderer,
        scene: &uploaded,
    };
    // The effect sits at the creature's chest (1 m up); the camera looks at it from 4 m
    let view_proj = camera.view_proj(1.0);
    let size = 128u32;
    let frame_of = |renderer: &Renderer| {
        renderer
            .render_main_offscreen_with(&gpu, &uploaded, view_proj, size, size, &mut |_| {})
            .expect("render")
    };
    renderer.set_layers(viewer::particles::Layers::default());
    let empty = frame_of(&renderer);
    let levels: std::collections::BTreeSet<_> = empty.pixels().map(|p| p[0]).collect();
    assert!(
        levels.len() > 2,
        "the sweep needs a textured backdrop to measure refraction"
    );

    let hook = |_: nwscript::ObjectId, _: &super::HookRef| None;
    let draws_of = |_: nwscript::ObjectId, _: Option<u32>| Vec::new();
    let mut vp = VfxPlay::default();
    let mut tsv = String::from(
        "id\tlabel\ttype\tmodel\tclass\temitters\tmeshes\tlights\tsplats\tdistortion\tvertices\tpixels\tuses\tbad materials\n",
    );
    let mut summary: BTreeMap<&str, Vec<(i32, usize)>> = BTreeMap::new();
    let mut by_kind: BTreeMap<String, BTreeMap<&str, usize>> = BTreeMap::new();
    for (&id, used) in &uses {
        if !only.is_empty() && !only.contains(&id) {
            continue;
        }
        let row = rows.iter().find(|r| r.id == id);
        let mut f = Found::default();
        let model_name = row.and_then(|r| r.model_names.first().cloned());
        let model = match (&row, &model_name) {
            (None, _) => {
                f.model = Some("row not in vfx_base");
                None
            }
            (_, None) => {
                f.model = Some("no model name");
                None
            }
            (_, Some(name)) => {
                let m = vp.model(&rm, name);
                if m.is_none() {
                    f.model = Some("model does not load");
                }
                m
            }
        };
        if let Some(model) = &model {
            f.remote = model.remote_material.is_some();
            let mut nodes = Vec::new();
            walk(&model.roots, &mut nodes);
            for node in nodes {
                if let Some(e) = &node.emitter {
                    // Count splats and distortions separately from ordinary particles
                    if viewer::assets::is_splat_material(&rm, &e.material) {
                        f.splats += 1;
                        continue;
                    }
                    match viewer::assets::particle_material_in(
                        &rm,
                        &e.material,
                        &e.material_library,
                    ) {
                        Ok(Some((_, viewer::particles::ParticleBlend::Distortion(_))))
                        | Ok(None) => f.distortion += 1,
                        Ok(Some(_)) => f.emitters += 1,
                        Err(err) => {
                            f.emitters += 1;
                            f.bad_materials.push(format!("{}: {err:#}", e.material));
                        }
                    }
                }
                if node.light.is_some() {
                    f.lights += 1;
                }
            }
            for mesh in &model.meshes {
                match viewer::assets::particle_material(&rm, &mesh.material_name) {
                    Ok(Some((_, viewer::particles::ParticleBlend::Distortion(_)))) | Ok(None) => {
                        f.distortion += 1
                    }
                    Ok(Some(_)) => f.meshes += 1,
                    Err(err) => {
                        f.meshes += 1;
                        f.bad_materials
                            .push(format!("{}: {err:#}", mesh.material_name));
                    }
                }
            }
        }
        if f.model.is_none() {
            vp.effects.clear();
            vp.sims.clear();
            renderer.set_layers(viewer::particles::Layers::default());
            vp.request(pc, id, seconds);
            let dt = 1.0 / 60.0;
            for _ in 0..(seconds * 60.0) as usize {
                vp.frame(
                    dt,
                    &mut world,
                    &rm,
                    &live,
                    &camera,
                    &hook,
                    &draws_of,
                    &[],
                    Vec::new(),
                    0.,
                    &|_, _| false,
                );
                let vertices = renderer.layer_vertices();
                f.vertices = f.vertices.max(vertices);
                // Every frame that has something to draw is drawn
                if vertices > 0 {
                    let image = frame_of(&renderer);
                    let differs = image
                        .pixels()
                        .zip(empty.pixels())
                        .filter(|(a, b)| a.0.iter().zip(&b.0).any(|(x, y)| x.abs_diff(*y) > 3))
                        .count();
                    if differs > f.pixels {
                        f.pixels = differs;
                        if pngs.contains(&id) {
                            if let Some(dir) = &png_dir {
                                image
                                    .save(format!("{dir}/vfx_{id}.png"))
                                    .expect("write the picture");
                            }
                        }
                    }
                }
            }
        }
        let c = class(&f);
        let kind = row.map_or("?".to_owned(), |r| r.kind.clone());
        *by_kind
            .entry(kind.clone())
            .or_default()
            .entry(c)
            .or_default() += 1;
        let used_n: usize = used.values().sum();
        summary.entry(c).or_default().push((id, used_n));
        let uses_text = used
            .iter()
            .map(|(k, v)| format!("{k}x{v}"))
            .collect::<Vec<_>>()
            .join(" ");
        writeln!(
            tsv,
            "{id}\t{}\t{kind}\t{}\t{c}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{uses_text}\t{}",
            row.map_or("-", |r| r.label.as_str()),
            model_name.as_deref().unwrap_or("-"),
            f.emitters,
            f.meshes,
            f.lights,
            f.splats,
            f.distortion,
            f.vertices,
            f.pixels,
            f.bad_materials.join(" | "),
        )
        .expect("write");
    }
    std::fs::write(&out, &tsv).expect("write the sweep");
    eprintln!("rows {} (vfx_base {})", uses.len(), in_table.len());
    for (c, ids) in &mut summary {
        ids.sort_by_key(|&(id, n)| (std::cmp::Reverse(n), id));
        let top: Vec<String> = ids
            .iter()
            .take(5)
            .map(|(id, n)| format!("{id}x{n}"))
            .collect();
        eprintln!("class {c}: {} rows, most used {}", ids.len(), top.join(" "));
    }
    eprintln!("by type letter: {by_kind:?}");
}

/// Heat shimmer moves existing pixels. A uniform clear colour cannot expose that change.
fn reference_backdrop(camera: &Camera) -> Scene {
    let forward = camera.forward();
    let right = forward.cross(Vec3::Z).normalize();
    let up = right.cross(forward);
    let center = camera.eye + forward * 14.0;
    let vertices = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]].map(|uv| Vertex {
        position: (center + right * ((uv[0] - 0.5) * 24.0) + up * ((0.5 - uv[1]) * 24.0))
            .to_array(),
        normal: (-forward).to_array(),
        uv0: uv,
        ..Default::default()
    });
    let texture = Texture {
        name: "sweep backdrop".into(),
        width: 32,
        height: 32,
        rgba: (0..1024)
            .flat_map(|i| {
                let v = if (i / 32 + i % 32) % 2 == 0 { 70 } else { 150 };
                [v, v, v, 255]
            })
            .collect(),
        compressed: None,
    };
    let backdrop = Draw {
        transform: glam::Mat4::IDENTITY,
        vertices: vertices.to_vec(),
        indices: vec![0, 1, 2, 0, 2, 3],
        diffuse: 0,
        material: texture.name.clone(),
        lightmap: None,
        lit: false,
        influences: None,
        normal: None,
        specular: None,
        relief: None,
        emissive: None,
        cutout: false,
        fade: false,
        keep_near: false,
        plant_wind: [0.0; 4],
        terrain: false,
        terrain_blend: None,
        surface: Surface::Opaque,
        water: Default::default(),
        eye: [0.; 4],
        falloff: viewer::scene::DEFAULT_FALLOFF,
        reflection: viewer::scene::DEFAULT_REFLECTION,
        cast_shadow: false,
        receive_shadow: false,
    };
    let white = Texture {
        name: "white".into(),
        width: 1,
        height: 1,
        rgba: vec![255; 4],
        compressed: None,
    };
    Scene::new(vec![texture, white], vec![backdrop])
}

/// Pass 687: the `.evt` events of the phases of every effect model that has a burst emitter (field 6234 = 1).
#[test]
#[ignore = "needs DAO_PATH"]
fn the_events_of_the_burst_emitters_phases_on_real_data() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
    let gda = aurora::filetype::from_extension("gda").expect("gda");
    let evt = aurora::filetype::from_extension("evt").expect("evt");
    let vfx = Table::from_gda(&rm.get("vfx_base", gda).unwrap()).unwrap();
    let rm = Arc::new(rm);
    let mut vp = VfxPlay::default();
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..vfx.row_count() {
        let row = vfx.row(i).unwrap();
        let name = row.string("ModelName").to_owned();
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        let Some(model) = vp.model(&rm, &name) else {
            continue;
        };
        let mut nodes = Vec::new();
        walk(&model.roots, &mut nodes);
        let bursts: Vec<String> = nodes
            .iter()
            .filter(|n| n.emitter.as_ref().is_some_and(|e| e.burst))
            .map(|n| {
                format!(
                    "{}({})",
                    n.name,
                    n.emitter.as_ref().map_or(0.0, |e| e.birth_rate)
                )
            })
            .collect();
        if bursts.is_empty() {
            continue;
        }
        let mut line = format!("{name}: bursts {bursts:?};");
        for phase in ["impa", "dura", "cess"] {
            let Ok(bytes) = rm.get(&format!("{name}.{phase}"), evt) else {
                continue;
            };
            let Ok(gff) = aurora::gff4::Gff4::parse(bytes) else {
                continue;
            };
            let Ok(Some(list)) = gff.top_level().get_struct_list(4020) else {
                continue;
            };
            for e in list.into_iter().flatten() {
                line += &format!(
                    " {phase}@{:?}:id{:?}:{:?}",
                    e.get_f32(4016).ok().flatten(),
                    e.get_sint(4017).ok().flatten(),
                    e.get_string(4019).ok().flatten()
                );
            }
        }
        eprintln!("EVT {line}");
    }
}
