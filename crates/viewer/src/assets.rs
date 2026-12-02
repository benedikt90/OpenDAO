//! Loads models and rooms from a Dragon Age install into a [`Scene`].
//!
//! Follows `src/graphics/aurora/model_dragonage.cpp`, `src/engines/dragonage/room.cpp` and
//! `src/engines/dragonage/area.cpp`:
//! - a model `<name>` without an MMH falls back to `<name>_0` (the LOD variant), or the lowest
//!   `<name>_<d>` that exists (see [`model_variant`]),
//! - the diffuse texture is `mml_tDiffuse`, then `mml_tPackedTexture`, then `LowLodMap`,
//! - a room's lightmap atlas lights the diffuse, if the material has an `mml_tLightmap` slot,
//!   and the mesh has an entry in the room's lightmaps. The light is the atlas RGB plus the sun
//!   of the area's ARL, gated by the atlas alpha (see [`lighting_for`] and NOTES.md),
//! - a room's layout is `<room>`, `<room>_0` and `<room>_1` (RML files),
//! - an area is an ARL whose ROOM entries name the room layouts,
//! - a model with a skeleton (an MMH with bones) is skinned: a mesh whose vertices carry bone
//!   indices follows the skeleton, and its node transform is not applied. See [`load_skeleton`]
//!   for the palette convention.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, bail, Context, Result};
use aurora::filetype;
use aurora::gff4::Gff4;
use aurora::resman::ResMan;
use glam::{Mat4, Vec3};
use render::anim_dragonage::{AnimData, Skeleton, SkeletonNode, Transform};
use render::dds;
use render::model_dragonage::{
    room_layouts, Lightmaps, MaterialData, MeshData, Mmh, ModelData, ModelNode, RoomModels, Vertices,
};
use render::speedtree;

use crate::scene::{
    bounds_of, node_local, placed_meshes, placed_nodes, quat, Aabb, Animation, Compressed, Draw,
    EmitterSource, Influence, LightProbeSource, Lighting, PointLightSource, Pose, ProbeCube, Scene,
    Surface, TerrainBlend, TerrainParams, Texture, Vertex, WaterParams,
};
use crate::scene::{BLACK_TEXTURE, GREY_TEXTURE, MISSING_TEXTURE, WATER_TEXTURE, WHITE_TEXTURE};
use crate::trees;

// File type ids, as in aurora's file type table. The tests check them against the extensions.
pub(crate) const DDS: u16 = 2033;
pub const MAO: u16 = 22013;
const MMH: u16 = 22014;
const MSH: u16 = 22017;
const ARL: u16 = 22025;
const RML: u16 = 25016;

// GFF4 fields of the area (ARL) and room structs, and the struct label of a room.
const F_AREA_ROOM_LIST: u32 = 3016;
const F_ROOM_FILE: u32 = 3033;
const LABEL_ROOM: u32 = u32::from_be_bytes(*b"ROOM");
// The sunlight of an area, at the top level of its ARL (`EnvAreaSunlight*`).
const F_SUN_DIRECTION: u32 = 3150;
const F_SUN_ENABLED: u32 = 3151;
/// `DAOrigins.exe` `FUN_005d1290` reads 3122 as the area's environment mode: with it set the area's
/// sun colour, direction and character colour are used, without it the engine hands the lights the
/// zero colour (`FUN_004625d0`, mode 2). Interiors carry a placeholder sun colour with it unset.
const F_ENV_MODE: u32 = 3122;
const F_SUN_COLOR: u32 = 3152;
const F_SUN_COLOR_MULT: u32 = 3153;
// The sun colour of dynamic objects (`EnvAreaSunlightColorChar`).
const F_SUN_COLOR_CHAR: u32 = 3149;
/// The light probe matrices (`<layout>_probe_<id>.mtx`).
const MTX: u16 = 22018;
// The atmosphere of an area: `AtmoData`, and its `AtmoFogColor`.
const F_ATMO_DATA: u32 = 22500;
// The frame buffer effects of an area: `EnvAreaFrameBufEffectList`, each with its effect name and its
// list of parameters (a name and a generic holding the value at label 0).
const F_FBE_LIST: u32 = 3026;
const F_FBE_NAME: u32 = 5521;
const F_FBE_PARAMS: u32 = 5522;
const F_FBE_PARAM_NAME: u32 = 5523;
const F_FBE_PARAM_VALUE: u32 = 5524;
const F_ATMO_FOG_COLOR: u32 = 22529;
const F_ATMO_FOG_INTENSITY: u32 = 22530;
const F_ATMO_FOG_CAP: u32 = 22531;
// The rest of the sky object's fields (`FUN_005d00b0`, see `sky.rs`): `AtmoData` (22500) and the
// sibling struct 22600 hold them.
const F_ATMO_SUN_COLOR: u32 = 22519;
const F_ATMO_SUN_INTENSITY: u32 = 22520;
const F_ATMO_TURBIDITY: u32 = 22521;
const F_ATMO_P0F: u32 = 22522;
const F_ATMO_MIE_SCALE: u32 = 22523;
const F_ATMO_RAYLEIGH_SCALE: u32 = 22524;
const F_ATMO_P12: u32 = 22526;
const F_ATMO_P13: u32 = 22528;
const F_ATMO_HAZE_DEGREES: u32 = 22532;
const F_ATMO_FOG_BLEND: u32 = 22535;
const F_ATMO_BODY_SIZE: u32 = 22700;
const F_ATMO_BODY_INTENSITY: u32 = 22701;
const F_ATMO_P20: u32 = 22702;
const F_ATMO_P7: u32 = 22533;
const F_ATMO_P8: u32 = 22534;
const F_SKY_CLOUD_DATA: u32 = 22600;
const F_SKY_CLOUD: [u32; 4] = [22620, 22621, 22622, 22623];
const F_SKY_CLOUD_TILING_B: u32 = 22624;
const F_SKY_CLOUD_TINT: u32 = 22625;

/// Extensions that may be given with a resource name. They are removed.
const KNOWN_EXTENSIONS: &[&str] = &["dds", "mao", "mmh", "msh", "rml", "arl", "tga", "ani"];

/// Load a scene by name. A name with an MMH (or LOD MMH) is a model, anything else is a room or
/// an area.
pub fn load_scene(rm: &ResMan, resref: &str) -> Result<Scene> {
    if model_variant(rm, resref).is_some() {
        load_model_scene(rm, resref)
    } else {
        load_room_scene(rm, resref)
    }
}

/// Load one model, at the origin. A model with a skeleton is skinned in its bind pose, so its
/// palette is the identity. [`crate::scene::Animation`] poses it over time.
pub fn load_model_scene(rm: &ResMan, resref: &str) -> Result<Scene> {
    Ok(load_model_with_skeleton(rm, resref)?.0)
}

/// Load the model and retain the bind skeleton used to build its skinning palette.
pub fn load_model_with_skeleton(rm: &ResMan, resref: &str) -> Result<(Scene, Option<Skeleton>)> {
    let mut loader = Loader::new(rm);
    let lightmaps = Lightmaps::new();
    let (name, mmh) = read_hierarchy(rm, resref)?;
    let model = loader.read_hierarchy_model(&name, &mmh, &lightmaps)?;
    // A model whose skeleton does not parse still draws, unskinned.
    let skeleton = match hierarchy_skeleton(&name, &mmh) {
        Ok(skeleton) => skeleton,
        Err(e) => {
            loader.warn_once(format!("model {resref}: skeleton: {e:#}"));
            None
        }
    };
    let bones = skeleton.as_ref().map(Skeleton::bone_count);

    let mut draws = Vec::new();
    let skin = bones.map(|bones| Skin { bones, base: 0 });
    loader.add_model(&model, Mat4::IDENTITY, &lightmaps, skin, false, &mut draws);
    if draws.is_empty() {
        bail!("model {resref} has no drawable meshes");
    }
    let mut scene = loader.finish(draws);
    // The bind pose is `world_bind * inverse_bind = identity` for every bone.
    scene.palette = vec![Mat4::IDENTITY; bones.unwrap_or(0)];
    Ok((scene, skeleton))
}

/// The skeleton of a model, from its MMH. `None` if the model has no bones.
///
/// Skin convention:
/// - Skin bone `b` is the node whose MMH field 6254 is `b`. Its palette entry is
///   `world_anim(bone) * inverse_bind(bone)` (see `render::anim_dragonage::skin_palette`), so
///   the bind pose gives the identity and a bind-pose vertex stays where the MSH put it.
/// - A vertex's bone index is local to its mesh. The mesh node's bone table (MMH field 6255,
///   `MeshData::bones`) maps it to the skin bone, with weight `w` moving the vertex by
///   `w * palette[skin bone]`.
pub fn load_skeleton(rm: &ResMan, resref: &str) -> Result<Option<Skeleton>> {
    let (name, mmh) = read_hierarchy(rm, resref)?;
    hierarchy_skeleton(&name, &mmh)
}

fn hierarchy_skeleton(name: &str, mmh: &Mmh) -> Result<Option<Skeleton>> {
    let skeleton = Skeleton::from_hierarchy(mmh).with_context(|| format!("skeleton of {name}"))?;
    Ok((skeleton.bone_count() > 0).then_some(skeleton))
}

/// The node tree of a model's MMH, without its meshes: the crust hooks of a weapon, which is a rigid model with no
/// bones and whose hooks hang under its mesh node (not a skeleton node), are among them.
pub fn load_nodes(rm: &ResMan, resref: &str) -> Result<ModelData> {
    let name = resolve_model(rm, resref);
    let mmh = rm
        .get(&name, MMH)
        .with_context(|| format!("reading {name}.mmh"))?;
    ModelData::parse(&mmh, None).with_context(|| format!("nodes of {name}"))
}

/// Load an animation (`.ani`) by name.
pub fn load_anim(rm: &ResMan, name: &str) -> Result<AnimData> {
    let ani = filetype::from_extension("ani").context("ani file type unknown")?;
    let name = base_name(name);
    let bytes = rm
        .get(name, ani)
        .with_context(|| format!("reading {name}.ani"))?;
    AnimData::parse(&bytes).with_context(|| format!("parsing {name}.ani"))
}

/// Load a room, or every room of an area if `resref` names an ARL.
pub fn load_room_scene(rm: &ResMan, resref: &str) -> Result<Scene> {
    load_room_scene_with_loader(Loader::new(rm), resref)
}

fn load_room_scene_with_loader(mut loader: Loader<'_>, resref: &str) -> Result<Scene> {
    let rm = loader.rm;
    let mut draws = Vec::new();
    let mut terrain_lod = Vec::new();
    let mut layouts = 0;
    let use_room_proxies = crate::gpu::material_reflections();
    let mut rooms = Vec::new();

    for room in room_files(rm, resref)? {
        let first = draws.len();
        for layout in room_layouts(rm, &room) {
            let bytes = rm
                .get(&layout, RML)
                .with_context(|| format!("reading {layout}.rml"))?;
            let mut rml =
                RoomModels::parse(&bytes).with_context(|| format!("parsing {layout}.rml"))?;
            let distance_lod = std::env::var("ORIGINS_TERRAIN_LOD").as_deref() == Ok("1");
            let mut low = rml.clone();
            if distance_lod || std::env::var("ORIGINS_TERRAIN_LOW").as_deref() == Ok("1") {
                low_terrain_layout(rm, &room, &layout, &mut low, &mut loader);
            }
            if !distance_lod {
                rml = low.clone();
            }
            layouts += 1;
            if !distance_lod {
                loader.add_room(&rml, &mut draws);
                continue;
            }
            for (model, low_model) in rml.models.iter().zip(&low.models) {
                let first = draws.len();
                let mut single = rml.clone();
                single.models = vec![model.clone()];
                loader.add_room(&single, &mut draws);
                let high = first..draws.len();
                if distance_lod && model.resref != low_model.resref {
                    single.models = vec![low_model.clone()];
                    let first = draws.len();
                    loader.add_room(&single, &mut draws);
                    let low = first..draws.len();
                    if !high.is_empty() && !low.is_empty() {
                        terrain_lod.push((high.clone(), low, bounds_of(draws[high].iter())));
                    }
                }
            }
        }
        if use_room_proxies {
            rooms.push(first..draws.len());
        }
    }

    if layouts == 0 {
        bail!("no room layout (RML) found for {resref}");
    }
    if draws.is_empty() {
        bail!("{resref} has no drawable meshes");
    }
    bind_probe_rooms(
        &mut loader.probes,
        rooms.into_iter().map(|range| draws[range].iter()),
    );
    let mut scene = loader.finish(draws);
    scene.terrain_lod = terrain_lod;
    scene.lighting = lighting_for(rm, Some(resref));
    bind_fade_masks(rm, &mut scene);
    Ok(scene)
}

/// Bind both area vision masks only in scenes that use them.
fn bind_fade_masks(rm: &ResMan, scene: &mut Scene) {
    if scene.lighting.fade_strength.is_none() {
        return;
    }
    let (Ok(saturation), Ok(distortion)) = (
        decode_texture(rm, "fadesaturatemask"),
        decode_texture(rm, "fadeeffectmask"),
    ) else {
        return;
    };
    let first = scene.textures.len();
    scene.textures.extend([saturation, distortion]);
    scene.fade_masks = Some([first, first + 1]);
}

/// An experimental load-time preset. Only substitute an unambiguous terrain model whose
/// authored low-layout instance has the same placement. Its own lightmaps travel with it.
fn low_terrain_layout(
    rm: &ResMan,
    room: &str,
    layout: &str,
    near: &mut RoomModels,
    loader: &mut Loader<'_>,
) {
    if layout != format!("{room}_0") {
        return;
    }
    let Some(low) = rm
        .get(&format!("{room}_1"), RML)
        .ok()
        .and_then(|b| RoomModels::parse(&b).ok())
    else {
        return;
    };
    if low.position != near.position || low.orientation != near.orientation {
        return;
    }
    for model in &mut near.models {
        let Some(base) = model.resref.strip_suffix("_0") else {
            continue;
        };
        let wanted = format!("{base}_1");
        let mut matches = low.models.iter().filter(|m| {
            m.resref.eq_ignore_ascii_case(&wanted)
                && m.position == model.position
                && m.orientation == model.orientation
                && m.scale == model.scale
        });
        let Some(other) = matches.next() else {
            continue;
        };
        if matches.next().is_some() {
            continue;
        }
        fn geometry_only(node: &ModelNode) -> bool {
            node.light.is_none()
                && node.emitter.is_none()
                && node.probe.is_none()
                && node.trail.is_none()
                && node.children.iter().all(geometry_only)
        }
        let terrain = |loader: &mut Loader<'_>, m: &render::model_dragonage::RoomModel| {
            loader
                .read_model(&m.resref, &m.lightmaps)
                .ok()
                .is_some_and(|data| {
                    !data.meshes.is_empty()
                        && data.roots.iter().all(geometry_only)
                        && data.meshes.iter().all(|mesh| {
                            let material = loader.material(&mesh.material_name);
                            !mesh.vertices.positions.is_empty()
                                && mesh.indices.len() >= 3
                                && material.terrain
                                && material
                                    .diffuse
                                    .as_ref()
                                    .is_some_and(|name| rm.has(base_name(name), DDS))
                        })
                })
        };
        let low_maps_exist = !other.lightmaps.is_empty()
            && other
                .lightmaps
                .values()
                .all(|lm| rm.has(base_name(&lm.texture), DDS));
        if low_maps_exist && terrain(loader, model) && terrain(loader, other) {
            *model = other.clone();
        }
    }
}

/// Resolve an ARE's AREA_ID through areadata.ColorCurves. Missing, invalid or absent assets leave the scene unchanged.
pub fn area_colour_curve(rm: &ResMan, area: &str) -> Option<std::sync::Arc<[[f32; 4]; 256]>> {
    let are_type = aurora::filetype::from_extension("are")?;
    let gda_type = aurora::filetype::from_extension("gda")?;
    let bytes = rm.get(area, are_type).ok()?;
    let are = aurora::gff3::Gff3::parse(&bytes).ok()?;
    let top = are.top();
    let vars = top.list("VarTable").ok()?;
    let id = vars.iter().find_map(|v| {
        let name = v.get_string("Name").ok().flatten()?;
        if name.eq_ignore_ascii_case("AREA_ID") && v.get_uint("Type").ok().flatten()? == 1 {
            v.get_sint("Value").ok().flatten()
        } else {
            None
        }
    })?;
    let table = aurora::gda::Table::from_gda(&rm.get("areadata", gda_type).ok()?).ok()?;
    let row = table.find_row("ID", &id.to_string())?;
    let name = row.string("ColorCurves");
    if name.is_empty() {
        return None;
    }
    let texture = decode_texture(rm, name).ok()?;
    if texture.width != 256 || texture.height != 1 {
        return None;
    }
    let pixels = texture.pixels();
    if pixels.len() < 256 * 4 {
        return None;
    }
    Some(std::sync::Arc::new(std::array::from_fn(|i| {
        [
            pixels[i * 4] as f32 / 255.0,
            pixels[i * 4 + 1] as f32 / 255.0,
            pixels[i * 4 + 2] as f32 / 255.0,
            1.0,
        ]
    })))
}

/// The light of a room scene. `environment` names the ARL whose sun and atmosphere light the
/// rooms, if any.
///
/// Knobs, read from the environment, override what is read from the ARL (see NOTES.md):
/// `ORIGINS_LM_SCALE` multiplies the lightmap RGB (default 1), `ORIGINS_LM_SUN` multiplies the sun
/// colour (default 1), and `ORIGINS_LM_AMBIENT` replaces the ambient irradiance (default: the
/// atmosphere's fog colour, see [`read_env_light`]).
pub fn lighting_for(rm: &ResMan, environment: Option<&str>) -> Lighting {
    let mut light = Lighting {
        lightmap_scale: knob("ORIGINS_LM_SCALE", 1.0),
        ..Lighting::default()
    };
    let sun_scale = knob("ORIGINS_LM_SUN", 1.0);
    let mut ambient = Vec3::ZERO;
    let mut fog = None;
    if let Some(environment) = environment {
        match read_env_light(rm, environment) {
            Ok(found) => {
                if let Some((to_sun, colour)) = found.sun {
                    light.sun_to = to_sun;
                    light.sun_color = colour * sun_scale;
                }
                ambient = found.ambient.unwrap_or(Vec3::ZERO);
                fog = found.fog;
                light.char_sun_color = found.char_sun.unwrap_or(Vec3::ZERO) * sun_scale;
                light.bloom = found.bloom;
                light.grade = found.grade;
                light.fade_strength = found.fade_strength;
                if let Some((inputs, to_sun)) = found.sky {
                    light.sky = crate::sky::SkyParams::new(&inputs, to_sun, 1.0);
                    light.sky_inputs = Some((inputs, to_sun));
                }
            }
            Err(e) => eprintln!("warning: light of {environment}: {e:#}"),
        }
        light.probe = read_probe(rm, environment);
        if std::env::var_os("ORIGINS_LIGHT_LOG").is_some() {
            eprintln!("light of {environment}: {light:?}");
        }
    }
    light.ambient = match knob_set("ORIGINS_LM_AMBIENT") {
        Some(grey) => Vec3::splat(grey),
        // The original adds authored ambient sources to c4 of the draw's light set (0x46b260).
        // The Cousland and Orzammar world light sets have no ambient sources and a zero c4.
        // Keep the probe and fog comparisons available through the existing debug overrides.
        None => match (
            light.probe,
            knob_set("ORIGINS_AMBIENT_PROBE"),
            knob_set("ORIGINS_AMBIENT_FOG"),
        ) {
            (Some(m), Some(_), _) => probe_irradiance(&m, Vec3::Z),
            (_, _, Some(_)) => ambient,
            _ => Vec3::ZERO,
        },
    };
    if let Some((intensity, cap)) = fog {
        // The fog the shaders apply (`static1.vsh/psh`, `water0`, `ch1.psh`): colour `AtmoFogColor`,
        // `T = exp(-(density d)^2)` with the density `AtmoFogIntensity` (the engine scales it by
        // `0.2 + 0.8 t` in `FUN_0055bfa0`, with `AtmoFogBlend` 22535 as the 0.2, and t = 1 here),
        // floor `1 - AtmoFogCap`.
        let (colour, density, cap) = fog_of(ambient, intensity, cap, knob("ORIGINS_FOG", 1.0));
        light.fog_color = fog_colour_knob().unwrap_or(colour);
        light.fog_density = density;
        light.fog_cap = cap;
    }
    light
}

/// The light probe of an area: the mean of its `<layout>_probe_<id>.mtx` files, each three
/// symmetric 4x4 matrices (red, green, blue) of the order-2 irradiance expansion (the divided-by-pi
/// form of Ramamoorthi and Hanrahan: `M33 = (0.886 L00 - 0.247 L20) / pi`, checked against the
/// `L{..}` lines the files carry). The ids are one to four base-36 characters; the files have no index
/// the port reads, so every id is tried. Which probe a position uses is not decoded (the room
/// records name none), so the probes are averaged. None if the layout has no probe.
fn read_probe(rm: &ResMan, layout: &str) -> Option<[Mat4; 3]> {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut sum = [Mat4::ZERO; 3];
    let mut count = 0u32;
    // Every id of one to four base-36 characters (the install has ids of one to six; the six
    // character ones are six files, and are left out).
    let mut id = Vec::with_capacity(4);
    let try_id = |id: &[u8], sum: &mut [Mat4; 3], count: &mut u32| {
        let name = format!("{layout}_probe_{}", String::from_utf8_lossy(id));
        if !rm.has(&name, MTX) {
            return;
        }
        if let Some(m) = rm.get(&name, MTX).ok().and_then(|b| parse_probe(&b)) {
            for (s, m) in sum.iter_mut().zip(m) {
                *s += m;
            }
            *count += 1;
        }
    };
    for a in DIGITS {
        id.clear();
        id.push(*a);
        try_id(&id, &mut sum, &mut count);
        for b in DIGITS {
            id.truncate(1);
            id.push(*b);
            try_id(&id, &mut sum, &mut count);
            for c in DIGITS {
                id.truncate(2);
                id.push(*c);
                try_id(&id, &mut sum, &mut count);
                for d in DIGITS {
                    id.truncate(3);
                    id.push(*d);
                    try_id(&id, &mut sum, &mut count);
                }
            }
        }
    }
    (count > 0).then(|| sum.map(|m| m * (1.0 / count as f32)))
}

/// The probe's irradiance for the unit normal `n`: `(n, 1)^T M (n, 1)` per channel.
pub fn probe_irradiance(probe: &[Mat4; 3], n: Vec3) -> Vec3 {
    let n4 = n.extend(1.0);
    Vec3::new(
        n4.dot(probe[0] * n4),
        n4.dot(probe[1] * n4),
        n4.dot(probe[2] * n4),
    )
}

/// The three 16-float matrices of a probe node as [`Mat4`]s. They are symmetric, so the order the
/// floats are read in does not matter.
fn probe_matrices(sh: &[[f32; 16]; 3]) -> [Mat4; 3] {
    sh.map(|m| Mat4::from_cols_array(&m))
}

/// The twelve rows of four numbers that open a probe `.mtx` (the rest is a comment block).
fn parse_probe(bytes: &[u8]) -> Option<[Mat4; 3]> {
    let text = String::from_utf8_lossy(bytes);
    let mut values = Vec::new();
    for line in text.lines().take(12) {
        let row: Vec<f32> = line
            .split_whitespace()
            .filter_map(|v| v.parse().ok())
            .collect();
        if row.len() != 4 {
            return None;
        }
        values.extend(row);
    }
    if values.len() != 48 {
        return None;
    }
    let mut out = [Mat4::ZERO; 3];
    for (i, m) in out.iter_mut().enumerate() {
        *m = Mat4::from_cols_slice(&values[i * 16..(i + 1) * 16]);
    }
    Some(out)
}

/// Whether the area's sun colours reach the lights. The engine (`FUN_004625d0`) copies the ARL's sun
/// direction and colours only for an area whose 3122 is set (mode 1); any other area (mode 2) gets
/// the zero colour for the sun and the character sun, whatever its 3152 and 3149 say (interiors carry
/// a placeholder colour there). `ORIGINS_SUN_ALL=1` ignores the mode (the pre-246 behaviour).
fn sun_in_use(enabled: Option<bool>, mode: Option<bool>) -> bool {
    enabled != Some(false) && (mode == Some(true) || std::env::var_os("ORIGINS_SUN_ALL").is_some())
}

/// The fog of an area as the shaders take it (`static1.vsh/psh`, `FUN_0055bfa0`): the colour
/// `AtmoFogColor`, the density `AtmoFogIntensity` in `T = exp(-(density d)^2)`, and the cap, which
/// leaves `1 - cap` as the floor of `T`. Returns `(colour, density, cap)`.
fn fog_of(colour: Vec3, intensity: f32, cap: f32, scale: f32) -> (Vec3, f32, f32) {
    (colour, intensity * scale, cap)
}

/// The share of a surface's own colour that survives the fog at distance `d`: the vertex stage's
/// `exp(-d^2 density^2)` (`static1.vsh`: `exp2(d^2 w 1.4427)` reciprocal, `w` = density squared),
/// not below the floor `1 - cap` (`static1.psh`: `max(T, c22.x)`). The viewer's shader does the same.
pub fn fog_transmittance(density: f32, cap: f32, d: f32) -> f32 {
    let x = density * d;
    (-x * x).exp().max(1.0 - cap)
}

/// `ORIGINS_FOG_COLOR` as `r,g,b`, if it is set and well formed.
fn fog_colour_knob() -> Option<Vec3> {
    let text = std::env::var("ORIGINS_FOG_COLOR").ok()?;
    let parts: Vec<f32> = text
        .split(',')
        .filter_map(|p| p.trim().parse().ok())
        .collect();
    match parts[..] {
        [r, g, b] => Some(Vec3::new(r, g, b)),
        _ => {
            eprintln!("warning: ORIGINS_FOG_COLOR={text:?} is not r,g,b, ignored");
            None
        }
    }
}

/// The light an ARL gives its rooms.
#[derive(Debug, Default, PartialEq)]
struct EnvLight {
    /// The unit direction towards the sun, and its colour with the colour multiplier applied.
    sun: Option<(Vec3, Vec3)>,
    /// The atmosphere's fog colour, which is the ambient the lightmaps were baked against.
    ambient: Option<Vec3>,
    /// The fog's density and cap (`AtmoFogIntensity`, `AtmoFogCap`).
    fog: Option<(f32, f32)>,
    /// The sun colour of dynamic objects.
    char_sun: Option<Vec3>,
    /// The sky object's fields and the direction to the sun (ARL field 3150, whatever the
    /// environment mode: the sky shows the sun of an area whose lights have none).
    sky: Option<(crate::sky::SkyInputs, Vec3)>,
    /// The `da_bloom` entry of the frame buffer effect list.
    bloom: Option<crate::bloom::BloomParams>,
    /// The `da_hsvmatrix` entry as a colour matrix.
    grade: Option<crate::gamma::ColourMatrix>,
    fade_strength: Option<f32>,
}

/// The light of ARL `environment`. A missing ARL gives no light.
///
/// The sun: the ARL stores the direction the light travels, so the direction to the sun is its
/// negation. `EnvAreaSunlightColor` is the colour the sun shines with; the shader multiplies it by
/// the cosine and by the lightmap alpha. No sun if `EnvAreaSunlightEnabled` is false.
///
/// The ambient: `AtmoData.AtmoFogColor`. In the village the lightmap RGB of a sunlit texel is
/// 0.16/0.19/0.16, the same colour, so the fog colour is the sky light the bake assumes.
fn read_env_light(rm: &ResMan, environment: &str) -> Result<EnvLight> {
    if !rm.has(environment, ARL) {
        return Ok(EnvLight::default());
    }
    let bytes = rm
        .get(environment, ARL)
        .with_context(|| format!("reading {environment}.arl"))?;
    let gff = Gff4::parse(bytes).with_context(|| format!("parsing {environment}.arl"))?;
    let top = gff.top_level();

    let mut light = EnvLight::default();
    if sun_in_use(top.get_bool(F_SUN_ENABLED)?, top.get_bool(F_ENV_MODE)?) {
        if let (Some(direction), Some(colour)) = (
            top.get_vector3(F_SUN_DIRECTION)?,
            top.get_vector4(F_SUN_COLOR)?,
        ) {
            let mult = top.get_vector4(F_SUN_COLOR_MULT)?.unwrap_or([1.0; 4]);
            let travel = Vec3::from(direction).normalize_or_zero();
            let colour = Vec3::new(
                colour[0] * mult[0],
                colour[1] * mult[1],
                colour[2] * mult[2],
            );
            light.sun = Some((-travel, colour));
            if let Some(c) = top.get_vector4(F_SUN_COLOR_CHAR)? {
                light.char_sun =
                    Some(Vec3::new(c[0], c[1], c[2]) * Vec3::new(mult[0], mult[1], mult[2]));
            }
        }
    }
    if let Some(atmo) = top.get_struct(F_ATMO_DATA)? {
        light.ambient = atmo.get_vector3(F_ATMO_FOG_COLOR)?.map(Vec3::from);
        if let (Some(intensity), Some(cap)) = (
            atmo.get_f32(F_ATMO_FOG_INTENSITY)?,
            atmo.get_f32(F_ATMO_FOG_CAP)?,
        ) {
            light.fog = Some((intensity, cap));
        }
    }
    let to_sun = top
        .get_vector3(F_SUN_DIRECTION)?
        .map_or(Vec3::Z, |d| -Vec3::from(d).normalize_or_zero());
    light.sky = read_sky_inputs(&top)?.map(|inputs| (inputs, to_sun));
    light.bloom = read_bloom(&top)?;
    light.grade = read_grade(&top)?;
    light.fade_strength = fbe_params(&top, "da_fade")?.map(|params| {
        params.iter().find(|(name, _)| name.eq_ignore_ascii_case("BlurStrength"))
            .map_or(-3.5, |(_, value)| *value)
    });
    Ok(light)
}

/// The numeric parameters of the entry `effect_name` of an ARL's frame buffer effect list. None for an area that lists
/// no such effect.
fn fbe_params(
    top: &aurora::gff4::Struct<'_>,
    effect_name: &str,
) -> Result<Option<Vec<(String, f32)>>> {
    for effect in top
        .get_struct_list(F_FBE_LIST)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
    {
        if !effect
            .get_string(F_FBE_NAME)?
            .is_some_and(|n| n.eq_ignore_ascii_case(effect_name))
        {
            continue;
        }
        let mut params = Vec::new();
        for param in effect
            .get_struct_list(F_FBE_PARAMS)?
            .unwrap_or_default()
            .into_iter()
            .flatten()
        {
            if let (Some(name), Some(value)) = (
                param.get_string(F_FBE_PARAM_NAME)?,
                param
                    .get_generic(F_FBE_PARAM_VALUE)?
                    .map(|g| g.get_f32(0))
                    .transpose()?
                    .flatten(),
            ) {
                params.push((name, value));
            }
        }
        return Ok(Some(params));
    }
    Ok(None)
}

/// The `da_bloom` entry of an ARL's frame buffer effect list, its parameters over the effect file's
/// defaults. None for an area that lists no bloom.
fn read_bloom(top: &aurora::gff4::Struct<'_>) -> Result<Option<crate::bloom::BloomParams>> {
    let Some(params) = fbe_params(top, "da_bloom")? else {
        return Ok(None);
    };
    let mut bloom = crate::bloom::BloomParams::default();
    for (name, value) in params {
        match name.as_str() {
            "Brightness" => bloom.brightness = value,
            "Contrast" => bloom.contrast = value,
            "GlowIntensity" => bloom.glow_intensity = value,
            "HBlurWidth" => bloom.h_blur_width = value,
            "VBlurWidth" => bloom.v_blur_width = value,
            _ => {}
        }
    }
    Ok(Some(bloom))
}

/// The `da_hsvmatrix` entry of an ARL's frame buffer effect list as a colour matrix (see `gamma::hsl_matrix`; the effect's
/// defaults are hue 0, saturation, brightness and contrast 1). None for an area with no entry, or one that is the identity.
fn read_grade(top: &aurora::gff4::Struct<'_>) -> Result<Option<crate::gamma::ColourMatrix>> {
    let Some(params) = fbe_params(top, "da_hsvmatrix")? else {
        return Ok(None);
    };
    let (mut hue, mut saturation, mut brightness, mut contrast) = (0.0, 1.0, 1.0, 1.0);
    for (name, value) in params {
        match name.as_str() {
            "Hue" => hue = value,
            "Saturation" => saturation = value,
            "Brightness" => brightness = value,
            "Contrast" => contrast = value,
            _ => {}
        }
    }
    let matrix = crate::gamma::hsl_matrix(hue, saturation, brightness, contrast);
    Ok((matrix != crate::gamma::IDENTITY).then_some(matrix))
}

/// The sky object's fields from an ARL's `AtmoData` and its sibling struct 22600, over the engine's
/// constructor defaults (`FUN_005d00b0` reads them, see `sky.rs`). None for an ARL with no `AtmoData`.
fn read_sky_inputs(top: &aurora::gff4::Struct<'_>) -> Result<Option<crate::sky::SkyInputs>> {
    let Some(atmo) = top.get_struct(F_ATMO_DATA)? else {
        return Ok(None);
    };
    let mut i = crate::sky::SkyInputs::default();
    let set = |field: aurora::Result<Option<f32>>, slot: &mut f32| -> Result<()> {
        if let Some(v) = field? {
            *slot = v;
        }
        Ok(())
    };
    if let Some(c) = atmo.get_vector3(F_ATMO_FOG_COLOR)? {
        i.fog_color = c;
    }
    set(atmo.get_f32(F_ATMO_FOG_INTENSITY), &mut i.fog_intensity)?;
    set(atmo.get_f32(F_ATMO_FOG_CAP), &mut i.fog_cap)?;
    set(atmo.get_f32(F_ATMO_HAZE_DEGREES), &mut i.haze_degrees)?;
    set(atmo.get_f32(F_ATMO_FOG_BLEND), &mut i.fog_blend)?;
    if let Some(c) = atmo.get_vector3(F_ATMO_SUN_COLOR)? {
        i.sun_color = c;
    }
    set(atmo.get_f32(F_ATMO_SUN_INTENSITY), &mut i.sun_intensity)?;
    set(atmo.get_f32(F_ATMO_TURBIDITY), &mut i.turbidity)?;
    set(atmo.get_f32(F_ATMO_P0F), &mut i.p0f)?;
    set(atmo.get_f32(F_ATMO_MIE_SCALE), &mut i.mie_scale)?;
    set(atmo.get_f32(F_ATMO_RAYLEIGH_SCALE), &mut i.rayleigh_scale)?;
    set(atmo.get_f32(F_ATMO_P12), &mut i.p12)?;
    set(atmo.get_f32(F_ATMO_P13), &mut i.p13)?;
    set(atmo.get_f32(F_ATMO_BODY_SIZE), &mut i.body_size)?;
    set(atmo.get_f32(F_ATMO_BODY_INTENSITY), &mut i.body_intensity)?;
    set(atmo.get_f32(F_ATMO_P20), &mut i.p20)?;
    set(atmo.get_f32(F_ATMO_P7), &mut i.p7)?;
    set(atmo.get_f32(F_ATMO_P8), &mut i.p8)?;
    if let Some(clouds) = top.get_struct(F_SKY_CLOUD_DATA)? {
        for (slot, label) in i.cloud.iter_mut().zip(F_SKY_CLOUD) {
            set(clouds.get_f32(label), slot)?;
        }
        set(clouds.get_f32(F_SKY_CLOUD_TILING_B), &mut i.cloud_tiling_b)?;
        if let Some(c) = clouds.get_vector3(F_SKY_CLOUD_TINT)? {
            i.cloud_tint = c;
        }
    }
    Ok(Some(i))
}

/// A knob from the environment, or `default` if it is unset. A value that is not a number is
/// reported and ignored.
fn knob(name: &str, default: f32) -> f32 {
    knob_set(name).unwrap_or(default)
}

/// A knob from the environment, if it is set to a number.
fn knob_set(name: &str) -> Option<f32> {
    let text = std::env::var(name).ok()?;
    match text.parse() {
        Ok(value) => Some(value),
        Err(_) => {
            eprintln!("warning: {name}={text:?} is not a number, ignored");
            None
        }
    }
}

/// The room file names of an area, or `resref` itself if it is not an area.
fn room_files(rm: &ResMan, resref: &str) -> Result<Vec<String>> {
    if !rm.has(resref, ARL) {
        return Ok(vec![resref.to_owned()]);
    }
    let bytes = rm
        .get(resref, ARL)
        .with_context(|| format!("reading {resref}.arl"))?;
    let gff = Gff4::parse(bytes).with_context(|| format!("parsing {resref}.arl"))?;
    let top = gff.top_level();

    let mut files = Vec::new();
    let rooms = top.get_struct_list(F_AREA_ROOM_LIST)?.unwrap_or_default();
    for room in rooms.into_iter().flatten() {
        if room.label() != LABEL_ROOM {
            continue;
        }
        let file = room.get_string(F_ROOM_FILE)?.unwrap_or_default();
        let file = file.trim_end_matches('\0');
        if !file.is_empty() {
            files.push(file.to_owned());
        }
    }
    Ok(files)
}

/// Removes a known resource extension, so a name given with one resolves like the bare name.
fn base_name(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext)) if KNOWN_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) => stem,
        _ => name,
    }
}

/// The MMH that draws the model `resref`: the name itself, else its LOD variant. The C++ takes
/// `<name>_0` (`DragonAgeModelLoader::load`). Where a family has no `<name>_0`, the lowest
/// digit that exists is the most detailed (`gaps/lod-census.md`: `_0` is the top variant in
/// 3053 of 3083 families, and `cn_eye_hlkb` has only `_2` and `_3`). `None` if the family is
/// not in the install.
pub fn model_variant(rm: &ResMan, resref: &str) -> Option<String> {
    if rm.has(resref, MMH) {
        return Some(resref.to_owned());
    }
    // ponytail: the lowest digit is taken as the most detailed. The census backs this for the
    // LOD families. The `_v` piece sets (`brc300d_v_<d>`) are not LOD families: there a higher
    // digit can have more triangles, so a bare `_v` name would take the wrong piece (not hit
    // in the census, which lists no bare `_v`).
    (0..=9)
        .map(|d| format!("{resref}_{d}"))
        .find(|name| rm.has(name, MMH))
}

/// The MMH to load for `resref` (see [`model_variant`]); the name itself if there is none.
fn resolve_model(rm: &ResMan, resref: &str) -> String {
    model_variant(rm, resref).unwrap_or_else(|| resref.to_owned())
}

/// Earlier name-based selection, retained for the historical install census.
#[cfg(test)]
fn suitable_relief(material: &Material, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let diffuse = material
        .diffuse
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    material.static_architecture
        && material.surface == Surface::Opaque
        && !material.cutout
        && material.normal_map.is_some()
        && (name == "dne_cave"
            || [
                "stone", "brick", "masonry", "rock", "cobble", "plank", "wood", "timber", "slate",
            ]
            .iter()
            .any(|word| name.contains(word) || diffuse.contains(word)))
}

/// Broad, upward-facing slabs are eligible even when their material has a non-descriptive name.
/// Require an authored normal map and a thin horizontal world-space mesh; small props and vertical
/// walls are excluded. This is only used by the opt-in derived-relief path.
#[cfg(test)]
fn suitable_floor_relief(material: &Material, vertices: &[Vertex], transform: Mat4) -> bool {
    if !material.static_architecture
        || material.surface != Surface::Opaque
        || material.cutout
        || material.normal_map.is_none()
        || vertices.is_empty()
    {
        return false;
    }
    let (mut lo, mut hi, mut upward) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN), 0usize);
    for v in vertices {
        let p = transform.transform_point3(Vec3::from(v.position));
        lo = lo.min(p);
        hi = hi.max(p);
        let n = transform
            .transform_vector3(Vec3::from(v.normal))
            .normalize_or_zero();
        upward += usize::from(n.z > 0.8);
    }
    let size = hi - lo;
    size.x >= 2.0 && size.y >= 2.0 && size.z <= 0.5 && upward * 4 >= vertices.len() * 3
}

/// Derived height is only safe on large, planar, repeating surfaces. Single-tile UVs
/// commonly contain prop atlases: shifting their coordinates can cross islands or labels.
/// This geometry check applies equally to static architecture and eligible props; it does
/// not infer material type from a resource name.
fn suitable_tiled_relief(material: &Material, vertices: &[Vertex], transform: Mat4) -> bool {
    if !(material.static_architecture || material.relief_prop)
        || material.surface != Surface::Opaque
        || material.cutout
        || material.normal_map.is_none()
        || vertices.len() < 3
    {
        return false;
    }
    let diffuse = material
        .diffuse
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    // Tiled soft furnishings and reflective metal are not shallow masonry, even
    // when they happen to be broad and planar. Their UVs do not establish depth.
    if [
        "rug", "carpet", "cloth", "fabric", "curtain", "metal", "iron", "steel", "marble",
        "portrait", "painting", "prp_prt_",
    ]
    .iter()
    .any(|s| diffuse.contains(s))
    {
        return false;
    }
    let (mut uv_lo, mut uv_hi) = (glam::Vec2::splat(f32::MAX), glam::Vec2::splat(f32::MIN));
    let mut normal = Vec3::ZERO;
    let mut count = 0;
    for v in vertices {
        let p = transform.transform_point3(Vec3::from(v.position));
        let uv = glam::Vec2::from(v.uv0);
        let n = transform
            .transform_vector3(Vec3::from(v.normal))
            .normalize_or_zero();
        if !p.is_finite() || !uv.is_finite() || n == Vec3::ZERO {
            return false;
        }
        uv_lo = uv_lo.min(uv);
        uv_hi = uv_hi.max(uv);
        normal += n;
        count += 1;
    }
    if normal.length() / (count as f32) < 0.9 {
        return false;
    }
    let n = normal.normalize();
    let t = n
        .cross(if n.z.abs() < 0.9 { Vec3::Z } else { Vec3::Y })
        .normalize_or_zero();
    let b = n.cross(t);
    let (mut plane_lo, mut plane_hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for v in vertices {
        let p = transform.transform_point3(Vec3::from(v.position));
        let projected = Vec3::new(p.dot(t), p.dot(b), p.dot(n));
        plane_lo = plane_lo.min(projected);
        plane_hi = plane_hi.max(projected);
    }
    let size = plane_hi - plane_lo;
    let uv = uv_hi - uv_lo;
    if std::env::var_os("ORIGINS_RELIEF_AUDIT").is_some() {
        eprintln!(
            "relief geometry diffuse {:?} size {size:?} uv {uv:?}",
            material.diffuse
        );
    }
    let corners = [
        (uv_lo.x, uv_lo.y),
        (uv_hi.x, uv_lo.y),
        (uv_hi.x, uv_hi.y),
        (uv_lo.x, uv_hi.y),
    ];
    let rectangular = uv.x >= 0.05
        && uv.y >= 0.05
        && corners.iter().all(|&(x, y)| {
            vertices
                .iter()
                .any(|v| (v.uv0[0] - x).abs() <= uv.x * 0.02 && (v.uv0[1] - y).abs() <= uv.y * 0.02)
        });
    size.x >= 1.0 && size.y >= 1.0 && size.z <= 0.5 && ((uv.x >= 1.1 && uv.y >= 1.1) || rectangular)
}

/// Candidate bottle materials need an authored specular mask to separate glossy glass from labels.
fn suitable_tinted_glass(material: &Material, name: &str, has_specular: bool) -> bool {
    material.surface == Surface::Opaque
        && !material.cutout
        && has_specular
        && name.to_ascii_lowercase().contains("bottle")
}

/// The shipped alchemy-vial models use one opaque mixed atlas for red bodies,
/// metal fittings and corks. Both Prop and Static variants share this texture pair.
fn suitable_vial_glass(material: &Material, has_specular: bool) -> bool {
    material.surface == Surface::Opaque
        && !material.cutout
        && has_specular
        && material
            .diffuse
            .as_deref()
            .is_some_and(|n| base_name(n).eq_ignore_ascii_case("p_alchemy_vials_01d"))
        && material
            .specular_map
            .as_deref()
            .is_some_and(|n| base_name(n).eq_ignore_ascii_case("p_alchemy_vials_01s"))
}

/// Split only triangles whose interior samples are red, glossy vial-body texels.
/// The shared atlas also holds metal, cork and other containers; those triangles retain
/// the ordinary opaque pipeline and its depth writes. If classification finds nothing,
/// keep the original draw opaque rather than making the entire mixed mesh transparent.
fn append_vial_draw(mut draw: Draw, textures: &[Texture], out: &mut Vec<Draw>) {
    if draw.surface != Surface::VialGlass {
        out.push(draw);
        return;
    }
    let Some(spec_index) = draw.specular else {
        draw.surface = Surface::Opaque;
        out.push(draw);
        return;
    };
    let diffuse = &textures[draw.diffuse];
    let specular = &textures[spec_index];
    let color = diffuse.pixels();
    let spec = specular.pixels();
    let sample = |tex: &Texture, pixels: &[u8], uv: glam::Vec2| -> [u8; 4] {
        let x = (uv.x.rem_euclid(1.0) * tex.width as f32).floor() as usize % tex.width as usize;
        let y = (uv.y.rem_euclid(1.0) * tex.height as f32).floor() as usize % tex.height as usize;
        let i = (y * tex.width as usize + x) * 4;
        pixels
            .get(i..i + 4)
            .and_then(|p| p.try_into().ok())
            .unwrap_or([0; 4])
    };
    let mut opaque = Vec::new();
    let mut glass = Vec::new();
    for triangle in draw.indices.chunks_exact(3) {
        let a = glam::Vec2::from(draw.vertices[triangle[0] as usize].uv0);
        let b = glam::Vec2::from(draw.vertices[triangle[1] as usize].uv0);
        let c = glam::Vec2::from(draw.vertices[triangle[2] as usize].uv0);
        // Four interior points avoid sampling exactly at an atlas border.
        let points = [
            (a + b + c) / 3.0,
            a * 0.6 + b * 0.2 + c * 0.2,
            b * 0.6 + a * 0.2 + c * 0.2,
            c * 0.6 + a * 0.2 + b * 0.2,
        ];
        let is_body = points.iter().all(|&uv| {
            let p = sample(diffuse, &color, uv);
            let q = sample(specular, &spec, uv);
            p[0] > p[1].max(p[2]).saturating_add(4) && q[1] > 25
        });
        if is_body {
            glass.extend_from_slice(triangle);
        } else {
            opaque.extend_from_slice(triangle);
        }
    }
    if std::env::var_os("ORIGINS_GLASS_AUDIT").is_some() {
        eprintln!(
            "vial split {}: {} glass / {} opaque triangles",
            draw.material,
            glass.len() / 3,
            opaque.len() / 3
        );
    }
    if !glass.is_empty() {
        let mut body = draw.clone();
        body.indices = glass;
        out.push(body);
    }
    if !opaque.is_empty() {
        draw.indices = opaque;
        draw.surface = Surface::Opaque;
        out.push(draw);
    }
}

/// An authored translucent pane keeps its blend state and alpha. Restrict the optional
/// highlight to Prop window/glass families with their own specular map; water, VFX,
/// cloth and opaque atlases keep their authored surface.
fn authored_glass_surface(material: &Material, name: &str, has_specular: bool) -> Surface {
    let label = name.to_ascii_lowercase();
    let pane = label
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part == "pane" || part == "panes");
    if (material.relief_prop || material.static_architecture)
        && has_specular
        && (label.contains("window") || label.contains("glass") || pane)
    {
        if let Surface::AuthoredAlpha {
            mode: mode @ (crate::scene::AlphaMode::Blend | crate::scene::AlphaMode::DepthBlend),
            reference,
            strict,
            two_sided,
            ..
        } = material.surface
        {
            return Surface::AuthoredAlpha {
                mode,
                reference,
                strict,
                two_sided,
                glass: true,
            };
        }
    }
    material.surface
}

/// Decode the lowest mip that still covers the requested sample grid.
fn relief_source_pixels(source: &Texture, w: usize, h: usize) -> (usize, usize, std::borrow::Cow<'_, [u8]>) {
    // Use the closest authored mip that still covers the solver grid. This filters
    // fine grain before integration and avoids expanding a large BC normal to RGBA.
    let mip = source.compressed.as_ref().and_then(|chain| {
        chain
            .mips
            .iter()
            .enumerate()
            .take(32)
            .map(|(level, data)| {
                (
                    (source.width >> level).max(1),
                    (source.height >> level).max(1),
                    data,
                )
            })
            .take_while(|(mw, mh, _)| *mw as usize >= w && *mh as usize >= h)
            .last()
            .map(|(mw, mh, data)| (mw, mh, chain.format, data))
    });
    match mip {
        Some((mw, mh, format, data)) => (
            mw as usize,
            mh as usize,
            std::borrow::Cow::Owned(render::dds::decode_block_mip(format, mw, mh, data)),
        ),
        None => (
            source.width as usize,
            source.height as usize,
            source.pixels(),
        ),
    }
}

/// Least-squares periodic integration of DXT5nm slopes. The periodic Poisson system is
/// solved by conjugate gradients; its zero-frequency component is deliberately discarded.
/// Limit the output to 128 texels per axis to bound the load-time work.
fn height_from_normal(source: &Texture, name: &str) -> Option<Texture> {
    let (w, h) = (
        source.width.min(128) as usize,
        source.height.min(128) as usize,
    );
    if w < 2 || h < 2 {
        return None;
    }
    let (sw, sh, pixels) = relief_source_pixels(source, w, h);
    if pixels.len() < sw * sh * 4 {
        return None;
    }
    let mut sx = vec![0.0f32; w * h];
    let mut sy = sx.clone();
    for y in 0..h {
        for x in 0..w {
            let i = ((y * sh / h) * sw + x * sw / w) * 4;
            let nx = pixels[i + 3] as f32 / 127.5 - 1.0;
            let ny = pixels[i + 1] as f32 / 127.5 - 1.0;
            let nz = (1.0 - nx * nx - ny * ny).max(0.04).sqrt();
            sx[y * w + x] = (-nx / nz).clamp(-2.0, 2.0);
            sy[y * w + x] = (-ny / nz).clamp(-2.0, 2.0);
        }
    }
    let mut b = vec![0.0; w * h];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            // Negative divergence, paired with the positive discrete Laplacian below.
            b[i] = sx[y * w + (x + w - 1) % w] - sx[i] + sy[((y + h - 1) % h) * w + x] - sy[i];
        }
    }
    let mut height = vec![0.0f32; w * h];
    let mut residual = b.clone();
    let mut direction = residual.clone();
    let mut rr: f32 = residual.iter().map(|v| v * v).sum();
    for _ in 0..200 {
        if rr < 1e-10 {
            break;
        }
        let mut ap = vec![0.0; w * h];
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                ap[i] = 4.0 * direction[i]
                    - direction[y * w + (x + 1) % w]
                    - direction[y * w + (x + w - 1) % w]
                    - direction[((y + 1) % h) * w + x]
                    - direction[((y + h - 1) % h) * w + x];
            }
        }
        let denom: f32 = direction.iter().zip(&ap).map(|(a, b)| a * b).sum();
        if denom <= 1e-20 {
            break;
        }
        let alpha = rr / denom;
        for i in 0..w * h {
            height[i] += alpha * direction[i];
            residual[i] -= alpha * ap[i];
        }
        let next: f32 = residual.iter().map(|v| v * v).sum();
        let beta = next / rr;
        for i in 0..w * h {
            direction[i] = residual[i] + beta * direction[i];
        }
        rr = next;
    }
    let max = height.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    if std::env::var_os("ORIGINS_RELIEF_AUDIT").is_some() {
        eprintln!("derived height {} signal {max:.6}", source.name);
    }
    // Do not normalize quantization noise in a flat or default normal into full relief.
    if max < 0.05 {
        return None;
    }
    let mut rgba = Vec::with_capacity(w * h * 4);
    for value in height {
        // Restrict the height range to keep the shader's displacement shallow.
        let v = if max > 1e-6 {
            0.5 + 0.15 * value / max
        } else {
            0.5
        };
        let byte = (v * 255.0).round() as u8;
        rgba.extend_from_slice(&[byte, byte, byte, 255]);
    }
    Some(Texture {
        name: name.to_owned(),
        width: w as u32,
        height: h as u32,
        rgba,
        compressed: None,
    })
}

/// Reconstruct depth one material at a time. The normal atlas stores each
/// periodic tile in the inner three quarters of its cell, surrounded by wrap
/// padding so filtering the resulting height palette crosses the tile seam.
fn terrain_height_from_normal(source: &Texture, name: &str) -> Option<Texture> {
    const CELL: usize = 64;
    const TILE: usize = CELL * 3 / 4;
    const PAD: usize = (CELL - TILE) / 2;
    const WIDTH: usize = CELL * 2;
    const HEIGHT: usize = CELL * 4;
    let (sw, sh, pixels) = relief_source_pixels(source, WIDTH, HEIGHT);
    if sw < 8 || sh < 16 || pixels.len() != sw * sh * 4 {
        return None;
    }

    let mut rgba = [128, 128, 128, 255].repeat(WIDTH * HEIGHT);
    let mut recovered = false;
    for row in 0..4 {
        for col in 0..2 {
            let (left, top) = (col * CELL, row * CELL);
            let mut normal = Vec::with_capacity(TILE * TILE * 4);
            for y in top + PAD..top + PAD + TILE {
                for x in left + PAD..left + PAD + TILE {
                    let sx = (2 * x + 1) * sw / (2 * WIDTH);
                    let sy = (2 * y + 1) * sh / (2 * HEIGHT);
                    let index = 4 * (sy * sw + sx);
                    normal.extend_from_slice(&pixels[index..index + 4]);
                }
            }
            let tile = Texture {
                name: source.name.clone(),
                width: TILE as u32,
                height: TILE as u32,
                rgba: normal,
                compressed: None,
            };
            let Some(height) = height_from_normal(&tile, name) else { continue };
            recovered = true;
            for y in 0..CELL {
                let sy = (y + TILE - PAD) % TILE;
                for x in 0..CELL {
                    let sx = (x + TILE - PAD) % TILE;
                    let src = 4 * (sy * TILE + sx);
                    let dst = 4 * ((top + y) * WIDTH + left + x);
                    rgba[dst..dst + 4].copy_from_slice(&height.rgba[src..src + 4]);
                }
            }
        }
    }
    recovered.then_some(Texture {
        name: name.to_owned(),
        width: WIDTH as u32,
        height: HEIGHT as u32,
        rgba,
        compressed: None,
    })
}

/// Face.mat identifies the face skin shader; other classes, including eyes and hair, are excluded.
fn face_surface(class: &str, surface: Surface, cutout: bool, wrinkles: bool) -> Surface {
    if !class.eq_ignore_ascii_case("face.mat") || surface != Surface::Opaque || cutout {
        return surface;
    }
    if wrinkles {
        Surface::SkinWrinkle
    } else {
        Surface::Skin
    }
}

/// The material properties the viewer uses.
#[derive(Debug, Clone, Default)]
struct Material {
    /// Diffuse texture name, after the fallback chain.
    diffuse: Option<String>,
    /// Whether the material has a lightmap slot (`mml_tLightmap`) filled in.
    lightmap_slot: bool,
    /// Whether the material has no texture slots at all. Such a material draws black.
    untextured: bool,
    /// Whether the material is of the `Black` render class (`Black.mat`). Those meshes are
    /// occluders and shadow proxies that the game never shows, so they are not drawn.
    occluder: bool,
    /// Whether the material is a water surface (`Water.mat`), which has no diffuse texture.
    water: bool,
    /// Whether the material is terrain (`terrain.mat`), whose lightmap is read at the first
    /// texture coordinates (`terrain1.psh`), not the second.
    terrain: bool,
    /// The palette atlas of a terrain piece (`palette`) and the tile repeat over the piece.
    palette: Option<String>,
    uv_scale: f32,
    /// The GPU blend of a terrain piece: the palette of normal maps (`normal`), the masks and the
    /// constants (`terrain1.psh`). None where the MAO lacks a mask or the palette.
    terrain_blend: Option<TerrainSlots>,
    /// A lava surface (`Lava.mat`): its brightness and tint (`mml_fLavaBrightness`, `mml_vLavaTint`).
    /// `lava0.psh` is emissive (no light enters it): the texture times tint times brightness.
    lava: Option<(f32, [f32; 3])>,
    /// Whether the material is a distortion mask (`DADistortionMask.mat` and the like). The game
    /// uses those to bend the frame, not to show anything, so they are not drawn.
    distortion: bool,
    /// VFX VolTex semantics sample a volume, regardless of the emitter flipbook field.
    volume: bool,
    /// This class also has a refraction pass (including the diffuse-plus-distortion class).
    distortion_mesh: bool,
    /// How the material is blended, from its render class and its semantic (`Blend`, `Addv`).
    surface: Surface,
    /// Whether the material is alpha-tested (a `Punch` semantic: `Punchthrough`, `LOD1Punch`).
    cutout: bool,
    /// The normal map of a water surface (`mat_tNormalMap`).
    normal: Option<String>,
    /// A `FlowingWater` river's foam layer (`mml_tDecal`) and water mask (`mml_tWaterMask`).
    flowing: Option<(String, String)>,
    /// The normal map of a character or prop (`mml_tNormalMap`), read by the lit branch of the shader.
    normal_map: Option<String>,
    /// The material's specular mask (`mml_tSpecularMask`), also used by lightmapped rooms.
    specular_map: Option<String>,
    /// Whether this is a static architecture material.
    static_architecture: bool,
    /// Prop materials may participate only when their mesh proves a large repeating surface.
    relief_prop: bool,
    /// An authored height map (`mml_tReliefMap`) and its `mml_fReliefAspect`.
    relief: Option<(String, f32)>,
    /// The emissive mask of a character or prop (`mml_tEmissiveMask`).
    emissive: Option<String>,
    /// The water constants of a water surface (see [`WaterParams`]).
    water_params: WaterParams,
    /// The eye constants of an eye material (see [`eye_constants`]), zero for other materials.
    eye: [f32; 4],
    /// `mml_vFalloffParams` of the material (see [`Draw::falloff`]).
    falloff: [f32; 4],
    /// `mml_fSpecularReflectionMult` of the material (see [`Draw::reflection`]).
    reflection_mult: f32,
}

/// The install's look-alike for a texture it lacks: the terrain-palette sources `ter_dirtrock_*` (43 areas) and
/// `ter_rock01_*` (2 areas) are in no archive, and the `dirtrocks` / `rock01` materials name them. The stone-dirt and
/// rock textures of the same d/n/s kinds stand in (GUESSED, pass 790); the relief map `_h` has none.
fn substitute_texture(name: &str) -> Option<&'static str> {
    Some(match name.to_ascii_lowercase().as_str() {
        "ter_dirtrock_d" => "tci_stonedirt_d",
        "ter_dirtrock_n" => "tci_stonedirt_n",
        "ter_dirtrock_s" => "tci_stonedirt_s",
        "ter_rock01_d" => "fci_rocks_d",
        "ter_rock01_n" => "fci_rocks_n",
        "ter_rock01_s" => "fci_rocks_s",
        _ => return None,
    })
}

/// Whether `name` is the relief map of a terrain palette entry (`ter_dirtrock_h`): the install has none of the `ter_*`.
fn is_terrain_relief(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("ter_") && name.ends_with("_h")
}

static MATERIAL_RELIEF: AtomicBool = AtomicBool::new(false);
static SKIN_SHADING: AtomicBool = AtomicBool::new(false);

pub fn set_skin_shading_enabled(enabled: bool) {
    SKIN_SHADING.store(enabled, Ordering::Relaxed);
}

pub(crate) fn skin_shading_enabled() -> bool {
    SKIN_SHADING.load(Ordering::Relaxed)
}

// ArmourSkinTint's diffuse alpha weight identifies skin in the mixed
// equipment atlases. Other tint semantics and the shared black placeholder
// do not have this meaning. The same semantic on the dog controls its coat.
fn equipment_skin_mask(data: &MaterialData) -> Option<&str> {
    if !data.material.eq_ignore_ascii_case("character.mat")
        || !data.default_semantic.to_ascii_lowercase().starts_with("armourskintint")
    {
        return None;
    }
    let mask = data.textures.get("mml_tTintMask")?;
    let prefix = mask.split_once('_')?.0;
    ["pm", "pf", "pn", "hm", "hf", "em", "ef", "dm", "df", "qm", "qf"]
        .iter()
        .any(|humanoid| prefix.eq_ignore_ascii_case(humanoid))
        .then_some(mask.as_str())
}

/// Enhance the regular materials' authored height maps for newly loaded scenes.
pub fn set_material_relief_enabled(enabled: bool) {
    MATERIAL_RELIEF.store(enabled, Ordering::Relaxed);
}

/// The names and constants of a terrain piece's palette blend, from its MAO.
#[derive(Debug, Clone)]
struct TerrainSlots {
    palette_normal: Option<String>,
    palette_height: Option<String>,
    relief_scales: [[f32; 4]; 2],
    mask_v: String,
    mask_a: String,
    mask_a2: String,
    params: TerrainParams,
}

/// The palette blend slots of a terrain MAO: `MaskV`, `MaskA` and `MaskA2`, the normal palette
/// (`normal`), `mml_mUVScaleValues` (eight tile repeats) and `mml_vSpecularColor` (eight colours).
fn terrain_slots(data: &MaterialData) -> Option<TerrainSlots> {
    let tex = |name: &str| data.textures.get(name).filter(|n| !n.is_empty()).cloned();
    let mut params: TerrainParams = [[0.0; 4]; 10];
    if let Some(rows) = data.vector_arrays.get("mml_mUVScaleValues") {
        for (dst, row) in params[0..2].iter_mut().zip(rows) {
            *dst = *row;
        }
    }
    if let Some(rows) = data.vector_arrays.get("mml_vSpecularColor") {
        for (dst, row) in params[2..10].iter_mut().zip(rows) {
            *dst = *row;
        }
    }
    let mut relief_scales = [[0.0; 4]; 2];
    if let Some(rows) = data.vector_arrays.get("mml_mReliefScale") {
        for (dst, row) in relief_scales.iter_mut().zip(rows) {
            *dst = row.map(|scale| if scale.is_finite() { scale.clamp(0.0, 0.025) } else { 0.0 });
        }
    }
    Some(TerrainSlots {
        palette_normal: tex("normal"),
        palette_height: tex("mml_tReliefMapPalette"),
        relief_scales,
        mask_v: tex("MaskV")?,
        mask_a: tex("MaskA")?,
        mask_a2: tex("MaskA2")?,
        params,
    })
}

/// The render classes whose meshes are distortion masks, not colour. `DistortionMaskDiffuse.mat` is not one: its pass 0 is
/// a plain prop draw of the diffuse (`Prop1.vsh`, `PropAlpha1.psh`) and only its pass 1 bends the frame, so it draws as
/// the prop it is and the distortion pass is missing (it was skipped whole until pass 770).
const DISTORTION_SHADERS: [&str; 2] = ["dadistortionmask.mat", "dadistortion.mat"];

/// The blend and alpha test of a material, from its semantic (`VFX.mat`'s `Blend` or `Addv`, a
/// `Punch` or `Punchthrough` for cut-outs). Additive wins over blended, and a cut-out is always
/// alpha-tested, so the canopy leaves that are both are cut-outs.
pub(super) fn blend_of(semantic: &str) -> (Surface, bool) {
    let semantic = semantic.to_ascii_lowercase();
    // `Alpha*` (AlphaNoTint, AlphaLerpedTint) is on the creature wings, hair and bodies of the
    // install's MAOs. Their diffuse alpha is 255 on nearly every texel, so they are cut out
    // rather than blended: a blended body is drawn without depth writes and reads as see-through.
    let cutout =
        semantic.contains("punch") || semantic.starts_with("alpha") || semantic == "eyelash";
    // The blend follows the semantic's render state, not its name: `Additive_DBA` and
    // `Additive_ContactSheet_DBA` (`VFX.mat`) use the additive state `DAEmtAddv2S2T_Filt1`, so they
    // are additive without `Addv` in their names.
    let surface = if cutout {
        Surface::Opaque
    } else if semantic.contains("addv") || semantic.starts_with("additive") {
        Surface::Additive
    } else if ["blend", "sorted", "chunky", "alpha"]
        .iter()
        .any(|word| semantic.contains(word))
    {
        Surface::Translucent
    } else {
        Surface::Opaque
    };
    (surface, cutout)
}

/// The shader of `BLK_Master` and the other black fill materials. Its render class is `Black`.
const OCCLUDER_SHADER: &str = "black.mat";
/// The shader of hair and beards (`HairAlpha.mat`, `MultipassHair`: pass 1 is an alpha-tested depth pass of the packed
/// texture's blue channel, pass 2 draws the hair where that depth holds, passes 3 and 4 blend the rest; `hair0_pass1.psh`
/// writes `alpha = packed.z * vertex alpha`). The renderer samples packed blue for coverage in
/// the core and fringe passes, and uses the authored packed texture and its mip chain directly.
const HAIR_SHADER: &str = "hairalpha.mat";
/// The shader of a water surface.
const WATER_SHADER: &str = "water.mat";
/// The class of the eye material (`Eye.mat`, `eye0.psh`).
const EYE_SHADER: &str = "eye.mat";
/// The shader of a sky dome (`Sky.mat`, `sky.psh`).
const SKY_SHADER: &str = "sky.mat";
/// The cloud layer of a sky dome (`Clouds.mat`, `clouds.psh`).
const CLOUDS_SHADER: &str = "clouds.mat";
/// The celestial body of a `Sky.mat` material that names none (the material's own default).
const DEFAULT_MOON: &str = "DefaultMoon";
/// The shader of terrain pieces.
const TERRAIN_SHADER: &str = "terrain.mat";
/// The shader of lava surfaces.
const LAVA_SHADER: &str = "lava.mat";
/// How many times a palette tile repeats over a terrain piece: the first value of the MAO's
/// `mml_mUVScaleValues` (8 in every terrain MAO of the install that was read).
const TERRAIN_UV_SCALE: f32 = 8.0;

/// The water constants of a MAO that has none, the village lake's (`lak100d_water_12`): three
/// layers of scroll and tiling, then the layer weights and the shader's fresnel, reflection,
/// specular and alpha exponents.
const WATER_FALLBACK: WaterParams = [
    [0.0, 0.05, 0.1, 0.0],
    [0.0433, -0.025, 0.1, 0.0],
    [-0.0433, -0.025, 0.1, 0.0],
    [0.05, 0.05, 0.05, 0.0],
    [1.0, 1.0, 50.0, 2.0],
    [0.0, 0.0, 1.0, 1.0],
    [0.0, 0.0, 1.0, 1.0],
    [0.0, 0.0, 1.0, 1.0],
];

/// The eye constants of an eye material: `mml_vEyeSpecularParameters` (the cornea's exponent and
/// intensity, then the iris's), as [`Draw::eye`]. Zero for other materials, and for an eye whose MAO
/// names none.
fn eye_constants(data: &MaterialData) -> [f32; 4] {
    if !data.material.eq_ignore_ascii_case(EYE_SHADER) {
        return [0.0; 4];
    }
    data.vectors
        .get("mml_vEyeSpecularParameters")
        .copied()
        .unwrap_or([0.0; 4])
}

/// The water constants of a material: `mat_vVSHWaterParams` (rows 0 to 2) and
/// `mat_vPSHWaterParams` (rows 3 and 4), as [`WaterParams`]. A missing array keeps the fallback.
fn water_params(data: &MaterialData) -> WaterParams {
    let mut params = WATER_FALLBACK;
    if let Some(layers) = data
        .vector_arrays
        .get("mat_vVSHWaterParams")
        .filter(|v| v.len() >= 3)
    {
        params[0..3].copy_from_slice(&layers[0..3]);
    }
    if let Some(shader) = data
        .vector_arrays
        .get("mat_vPSHWaterParams")
        .filter(|v| v.len() >= 2)
    {
        params[3..5].copy_from_slice(&shader[0..2]);
    }
    // A `FlowingWater` river: the two foam layers and the water mask's scroll and tiling.
    if let Some(foam) = data
        .vector_arrays
        .get("mml_vVSHWaterDiffuseParams")
        .filter(|v| v.len() >= 2)
    {
        params[5..7].copy_from_slice(&foam[0..2]);
    }
    if let Some(mask) = data.vectors.get("mml_vVSHWaterAlphaMaskParams") {
        params[7] = *mask;
    }
    params
}

/// Decodes resources into a scene, caching textures and materials by name.
struct Loader<'a> {
    rm: &'a ResMan,
    /// Starts with the magenta, white, black, water and grey fallbacks.
    textures: Vec<Texture>,
    /// Decoded texture index by name. `None` records a failed load.
    texture_ids: HashMap<String, Option<usize>>,
    texture_mips: HashMap<usize, Vec<Vec<u8>>>,
    cloth_sheen: HashMap<String, crate::cloth::Sheen>,
    equipment_skin_masks: HashMap<String, usize>,
    /// The volume textures read so far (see [`Loader::volume_texture`]).
    volume_ids: HashMap<String, Option<(usize, u32)>>,
    distortion_materials: HashMap<String, Option<(usize, crate::particles::ParticleBlend)>>,
    distortion_volumes: HashMap<String, Option<(usize, crate::particles::ParticleBlend, u32)>>,
    materials: HashMap<String, Material>,
    material_states: crate::material_alpha::MaterialStates,
    specular_enabled: bool,
    room_specular_enabled: bool,
    warned: HashSet<String>,
    /// Every warning printed, for [`BuiltScene::warnings`].
    warnings: Vec<String>,
    /// The point lights and particle emitters of the models added so far.
    points: Vec<PointLightSource>,
    point_flicker: Vec<crate::scene::LightFlickerParams>,
    /// The light probes of the models added so far (`NewLightProbe` nodes).
    probes: Vec<LightProbeSource>,
    emitters: Vec<EmitterSource>,
    distortion_meshes: Vec<crate::particles::ParticleBatch>,
    /// Decoded palette atlases of terrain, by name: RGBA texels and size. None: it did not load.
    palettes: HashMap<String, Option<(Vec<u8>, u32, u32)>>,
    terrain_relief_levels: HashMap<usize, [[f32; 4]; 4]>,
    material_relief_levels: HashMap<usize, Option<[f32; 2]>>,
}

impl<'a> Loader<'a> {
    fn new(rm: &'a ResMan) -> Self {
        let fallback = |name: &str, rgba: [u8; 4]| Texture {
            name: name.to_owned(),
            width: 1,
            height: 1,
            rgba: rgba.to_vec(),
            compressed: None,
        };
        Loader {
            rm,
            textures: vec![
                fallback("<missing>", [255, 0, 255, 255]),
                fallback("<white>", [255, 255, 255, 255]),
                fallback("<black>", [0, 0, 0, 255]),
                fallback("<water>", [40, 90, 130, 255]),
                fallback("<grey>", [128, 128, 128, 255]),
            ],
            texture_ids: HashMap::new(),
            texture_mips: HashMap::new(),
            cloth_sheen: HashMap::new(),
            equipment_skin_masks: HashMap::new(),
            volume_ids: HashMap::new(),
            distortion_materials: HashMap::new(),
            distortion_volumes: HashMap::new(),
            materials: HashMap::new(),
            material_states: Default::default(),
            specular_enabled: knob("ORIGINS_SPECULAR", 1.0) > 0.5,
            room_specular_enabled: knob("ORIGINS_ROOM_SPECULAR", 1.0) > 0.5,
            warned: HashSet::new(),
            warnings: Vec::new(),
            points: Vec::new(),
            point_flicker: Vec::new(),
            probes: Vec::new(),
            emitters: Vec::new(),
            distortion_meshes: Vec::new(),
            palettes: HashMap::new(),
            terrain_relief_levels: HashMap::new(),
            material_relief_levels: HashMap::new(),
        }
    }

    /// The lava texture `id` times the tint and the brightness, once per material (see
    /// [`Material::lava`]). The result is not lit: the draw has no lightmap (see `draw`).
    fn lava_texture(&mut self, name: &str, id: usize, brightness: f32, tint: [f32; 3]) -> usize {
        let key = format!("<lava>{name}");
        if let Some(Some(done)) = self.texture_ids.get(&key) {
            return *done;
        }
        let source = &self.textures[id];
        let mut rgba = source.pixels().into_owned();
        for p in rgba.chunks_mut(4) {
            for k in 0..3 {
                p[k] = (f32::from(p[k]) * tint[k] * brightness).clamp(0.0, 255.0) as u8;
            }
        }
        let texture = Texture {
            name: key.clone(),
            width: source.width,
            height: source.height,
            rgba,
            compressed: None,
        };
        let done = self.add_texture(texture);
        self.texture_ids.insert(key, Some(done));
        done
    }

    /// Cache the derived height alongside the decoded normal texture.
    fn derived_relief(&mut self, normal: usize) -> Option<usize> {
        let key = format!("<derived-relief>{normal}");
        if let Some(id) = self.texture_ids.get(&key) {
            return *id;
        }
        let texture = height_from_normal(&self.textures[normal], &key);
        let id = texture.map(|texture| self.add_texture(texture));
        self.texture_ids.insert(key, id);
        id
    }

    /// Recover each material's tiled height from its own normal map. A flat
    /// authored palette means there is no height information to preserve.
    fn derived_terrain_relief(&mut self, normal: usize) -> Option<usize> {
        let key = format!("<terrain-relief>{normal}");
        if let Some(id) = self.texture_ids.get(&key) {
            return *id;
        }
        let id = terrain_height_from_normal(&self.textures[normal], &key)
            .map(|texture| self.add_texture(texture));
        self.texture_ids.insert(key, id);
        id
    }

    fn terrain_relief(&mut self, terrain: &TerrainSlots, normal: Option<usize>) -> Option<usize> {
        let authored = terrain.palette_height.as_deref().and_then(|name| self.texture(name));
        if let Some(id) = authored {
            let levels = self.terrain_relief_levels.entry(id)
                .or_insert_with(|| crate::terrain::relief_levels(&self.textures[id]));
            if levels[2..].iter().flatten().any(|&inverse| inverse > 0.0) {
                return Some(id);
            }
        }
        normal.and_then(|normal| self.derived_terrain_relief(normal))
    }

    /// The baked diffuse of a terrain piece (see [`crate::terrain`]) in place of its low map
    /// `low`, or `low` where the piece has no palette or `ORIGINS_TERRAIN_BAKE=0`.
    fn baked_terrain(
        &mut self,
        name: &str,
        material: &Material,
        low: Option<usize>,
    ) -> Option<usize> {
        let low = low?;
        let Some(palette_name) = material.palette.as_deref() else {
            if std::env::var_os("ORIGINS_LIGHT_LOG").is_some() {
                eprintln!("terrain {name}: no palette slot");
            }
            return Some(low);
        };
        if std::env::var("ORIGINS_TERRAIN_BAKE").is_ok_and(|v| v == "0") {
            return Some(low);
        }
        let key = format!("<terrain>{name}");
        if let Some(id) = self.texture_ids.get(&key) {
            return id.or(Some(low));
        }
        let palette_name = base_name(palette_name).to_owned();
        if !self.palettes.contains_key(&palette_name) {
            let loaded = decode_texture(self.rm, &palette_name)
                .ok()
                .map(|t| (t.pixels().into_owned(), t.width, t.height));
            self.palettes.insert(palette_name.clone(), loaded);
        }
        let baked = self.palettes[&palette_name]
            .as_ref()
            .and_then(|(palette, pw, ph)| {
                let low_tex = &self.textures[low];
                let pixels = low_tex.pixels();
                crate::terrain::bake(
                    &key,
                    &pixels,
                    (low_tex.width, low_tex.height),
                    palette,
                    (*pw, *ph),
                    material.uv_scale,
                )
            });
        if std::env::var_os("ORIGINS_LIGHT_LOG").is_some() {
            eprintln!(
                "terrain bake {name}: palette {palette_name} baked {}",
                baked.is_some()
            );
        }
        let id = baked.map(|t| self.add_texture(t));
        self.texture_ids.insert(key, id);
        id.or(Some(low))
    }

    fn finish(self, draws: Vec<Draw>) -> Scene {
        let mut scene = Scene::new(self.textures, draws);
        scene.texture_mips = self.texture_mips;
        scene.cloth_sheen = self.cloth_sheen;
        scene.equipment_skin_masks = self.equipment_skin_masks;
        scene.points = self.points;
        scene.point_flicker = self.point_flicker;
        scene.probes = self.probes;
        scene.emitters = self.emitters;
        scene.distortion_meshes = self.distortion_meshes;
        scene
    }

    /// Print a warning the first time `msg` is seen.
    fn warn_once(&mut self, msg: String) {
        if self.warned.insert(msg.clone()) {
            eprintln!("warning: {msg}");
            self.warnings.push(msg);
        }
    }

    /// Add a texture that is not read from the install, and return its index.
    fn add_texture(&mut self, texture: Texture) -> usize {
        self.textures.push(texture);
        self.textures.len() - 1
    }

    /// Decode the textures `names` (base names) that are not decoded yet, in parallel.
    fn prefetch_textures(&mut self, names: Vec<String>) {
        let rm = self.rm;
        let todo: Vec<String> = names
            .into_iter()
            .filter(|name| !self.texture_ids.contains_key(name))
            .collect();
        let decoded = par_map(&todo, |name| decode_texture(rm, name));
        for (name, result) in todo.into_iter().zip(decoded) {
            let id = match result {
                Ok(texture) => {
                    log_texture(&texture);
                    Some(self.add_texture(texture))
                }
                // The one-by-one path warns, and takes a look-alike for a name the install lacks
                Err(_) => self.texture(&name),
            };
            self.texture_ids.insert(name, id);
        }
    }

    /// Hair samples its packed and noise textures directly, including their DDS mipmaps.
    /// Block textures already retain their chains. Store complete uncompressed chains too.
    fn hair_texture(&mut self, name: &str) -> Option<usize> {
        let id = self.texture(name)?;
        let texture = &self.textures[id];
        if texture.compressed.is_none() && !self.texture_mips.contains_key(&id) {
            if let Ok(bytes) = self.rm.get(base_name(name), DDS) {
                if let Ok(image) = dds::parse(&bytes) {
                    let expected =
                        (u32::BITS - image.width.max(image.height).leading_zeros()) as usize;
                    if !image.is_cubemap
                        && image.layers == 1
                        && image.mip_count == expected
                        && expected > 1
                    {
                        self.texture_mips
                            .insert(id, (1..expected).map(|i| image.to_rgba8(i)).collect());
                    }
                }
            }
        }
        Some(id)
    }

    /// Index of a decoded DDS texture, or `None` if it is missing or cannot be decoded.
    fn texture(&mut self, name: &str) -> Option<usize> {
        let name = base_name(name);
        if name.is_empty() {
            return None;
        }
        if let Some(id) = self.texture_ids.get(name) {
            return *id;
        }

        let id = match decode_texture(self.rm, name) {
            Ok(texture) => {
                log_texture(&texture);
                self.textures.push(texture);
                Some(self.textures.len() - 1)
            }
            Err(e) => match substitute_texture(name) {
                // The install lacks the name (area-census.md: in no archive or loose file); a look-alike
                // stands in. Pass 790, GUESSED: the original's own fallback is not read.
                Some(other) if decode_texture(self.rm, other).is_ok() => {
                    self.warn_once(format!("texture {name}: not in the install, using {other}"));
                    self.texture(other)
                }
                // The relief map of a terrain palette entry the install lacks (`ter_dirtrock_h`, 43 areas): the
                // material just has no relief, nothing to say (pass 792, GUESSED: how the original skips it is not read)
                None if is_terrain_relief(name) => None,
                _ => {
                    self.warn_once(format!("texture {name}: {e:#}"));
                    None
                }
            },
        };
        self.texture_ids.insert(name.to_owned(), id);
        id
    }

    /// A volume texture as a stack of its slices, and how many slices there are (1 for a plain
    /// texture). Cached under its own key, apart from the plain texture of the same name.
    fn volume_texture(&mut self, name: &str) -> Option<(usize, u32)> {
        let name = base_name(name);
        if name.is_empty() {
            return None;
        }
        let key = format!("{name}#volume");
        if let Some(found) = self.volume_ids.get(&key) {
            return *found;
        }
        let found = match decode_volume(self.rm, name) {
            Ok((texture, slices)) => {
                self.textures.push(texture);
                Some((self.textures.len() - 1, slices))
            }
            Err(e) => {
                self.warn_once(format!("volume texture {name}: {e:#}"));
                None
            }
        };
        self.volume_ids.insert(key, found);
        found
    }

    /// The material called `name`. A missing or broken material is empty, which draws its diffuse fallback.
    fn material(&mut self, name: &str) -> Material {
        if let Some(material) = self.materials.get(name) {
            return material.clone();
        }

        let loaded = self
            .rm
            .get(base_name(name), MAO)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| MaterialData::parse(&bytes).map_err(anyhow::Error::from));
        let material = match loaded {
            Ok(data) => {
                let class = data.material.to_ascii_lowercase();
                let (mut surface, cutout) = self
                    .material_states
                    .resolve(self.rm, &class, &data.default_semantic)
                    .unwrap_or_else(|| {
                        if class == EYE_SHADER
                            && data.default_semantic.eq_ignore_ascii_case("eyelash")
                        {
                            (Surface::Eyelash, true)
                        } else {
                            blend_of(&data.default_semantic)
                        }
                    });
                let hair_default = class == HAIR_SHADER
                    && (data.default_semantic.is_empty()
                        || data.default_semantic.eq_ignore_ascii_case("default"));
                let hair_lod = class == HAIR_SHADER
                    && (data.default_semantic.eq_ignore_ascii_case("lod2")
                        || data.default_semantic.eq_ignore_ascii_case("lod3"));
                let cutout = cutout || hair_default;
                if hair_default {
                    surface = Surface::Hair;
                } else if hair_lod {
                    surface = Surface::HairLod;
                }
                let water = class == WATER_SHADER;
                let terrain = class == TERRAIN_SHADER;
                if water {
                    surface = Surface::Water;
                }
                if class == SKY_SHADER {
                    surface = Surface::SkyShader;
                }
                surface = face_surface(
                    &class,
                    surface,
                    cutout,
                    knob("ORIGINS_FACE_WRINKLES", 0.0) > 0.5,
                );
                let clouds = class == CLOUDS_SHADER;
                if clouds {
                    surface = Surface::Clouds;
                }
                // The sky shader samples one texture, the celestial body (`smpCelestialBody`), which
                // defaults to the moon (`Sky.mat`). The cloud shader samples three: the two cloud
                // layers and a noise (`smpSkyTextureA`, `smpSkyTextureB`, `smpPerlinNoise`), which
                // the draw carries in its diffuse, normal and specular slots.
                let named = |slot: &str| data.textures.get(slot).filter(|n| !n.is_empty()).cloned();
                let diffuse = if matches!(surface, Surface::Hair | Surface::HairLod) {
                    Some(
                        named("mml_tPackedTexture").unwrap_or_else(|| "Default_Missing".to_owned()),
                    )
                } else if surface == Surface::SkyShader {
                    named("CelestialBody").or_else(|| Some(DEFAULT_MOON.to_owned()))
                } else if clouds {
                    named("SkyTextureA")
                } else {
                    diffuse_slot(&data)
                };
                let textile = if crate::cloth::enabled() && crate::cloth::compatible(surface) {
                    diffuse
                        .as_deref()
                        .and_then(|texture| crate::cloth::classify(&class, name, texture))
                } else {
                    None
                };
                if let Some(textile) = textile {
                    let mask = if textile.needs_skin_mask() {
                        named("mml_tTintMask").and_then(|name| self.texture(&name))
                    } else {
                        None
                    };
                    if let Some(sheen) = textile.sheen(mask) {
                        self.cloth_sheen.insert(name.to_owned(), sheen);
                    }
                }
                if skin_shading_enabled() && crate::cloth::compatible(surface) {
                    if let Some(mask) = equipment_skin_mask(&data).and_then(|name| self.texture(name)) {
                        self.equipment_skin_masks.insert(name.to_owned(), mask);
                    }
                }
                Material {
                    diffuse,
                    lightmap_slot: data
                        .textures
                        .get("mml_tLightmap")
                        .is_some_and(|t| !t.is_empty()),
                    untextured: data.textures.is_empty(),
                    occluder: class == OCCLUDER_SHADER,
                    water,
                    terrain,
                    palette: data
                        .textures
                        .get("palette")
                        .filter(|n| !n.is_empty())
                        .cloned(),
                    terrain_blend: if terrain { terrain_slots(&data) } else { None },
                    uv_scale: data
                        .vector_arrays
                        .get("mml_mUVScaleValues")
                        .and_then(|rows| rows.first())
                        .map_or(TERRAIN_UV_SCALE, |row| row[0])
                        .max(1.0),
                    distortion: DISTORTION_SHADERS.contains(&class.as_str()),
                    volume: data
                        .default_semantic
                        .to_ascii_lowercase()
                        .starts_with("voltex"),
                    distortion_mesh: DISTORTION_SHADERS.contains(&class.as_str())
                        || class == "distortionmaskdiffuse.mat",
                    surface,
                    cutout,
                    normal: data
                        .textures
                        .get("mat_tNormalMap")
                        .filter(|n| !n.is_empty())
                        .cloned(),
                    flowing: (water && data.default_semantic == "FlowingWater").then(|| {
                        let tex = |slot: &str| data.textures.get(slot).cloned().unwrap_or_default();
                        (tex("mml_tDecal"), tex("mml_tWaterMask"))
                    }),
                    normal_map: if matches!(surface, Surface::Hair | Surface::HairLod) {
                        Some(
                            named("mml_tTintNoise").unwrap_or_else(|| "Default_Missing".to_owned()),
                        )
                    } else if clouds {
                        named("SkyTextureB")
                    } else {
                        named("mml_tNormalMap")
                    },
                    specular_map: if matches!(surface, Surface::Hair | Surface::HairLod) {
                        Some(
                            named("mml_tPackedTexture")
                                .unwrap_or_else(|| "Default_Missing".to_owned()),
                        )
                    } else if clouds {
                        named("PerlinNoise")
                    } else {
                        named("mml_tSpecularMask").or_else(|| {
                            (class == "static.mat").then(|| "Default_SpecularMask".to_owned())
                        })
                    },
                    emissive: named("mml_tEmissiveMask"),
                    static_architecture: class == "static.mat",
                    relief_prop: class == "prop.mat",
                    relief: data
                        .textures
                        .get("mml_tReliefMap")
                        .filter(|n| !n.is_empty())
                        .map(|n| {
                            let aspect = data.floats.get("mml_fReliefAspect");
                            (n.clone(), aspect.copied().unwrap_or(1.0))
                        }),
                    water_params: {
                        let mut params = water_params(&data);
                        // Hair does not use the water rows. Share this uniform slot for the
                        // hair vertex shader's mml_fOpacityMultiplier (MAT default 1).
                        if matches!(surface, Surface::Hair | Surface::HairLod) {
                            params[0] = data
                                .vectors
                                .get("mml_vHairParameters")
                                .copied()
                                .unwrap_or([1.0, 200.0, 30.0, 10.0]);
                            for (dst, src) in [(1, 3), (2, 5), (3, 7), (4, 2), (5, 4), (6, 6)] {
                                params[dst] = data
                                    .vector_arrays
                                    .get("mml_vTintMaskColours")
                                    .and_then(|v| v.get(src))
                                    .copied()
                                    .unwrap_or([1.0; 4]);
                            }
                            params[7][3] = data
                                .floats
                                .get("mml_fOpacityMultiplier")
                                .copied()
                                .unwrap_or(1.0);
                        }
                        params
                    },
                    eye: eye_constants(&data),
                    falloff: if class == "static.mat" {
                        data.vectors
                            .get("mml_vFalloffParams")
                            .copied()
                            .unwrap_or([0.0, 0.0, 1.5, 1.5])
                    } else {
                        crate::scene::falloff_params(&data.vectors)
                    },
                    reflection_mult: crate::scene::reflection_mult(&data.floats),
                    lava: (class == LAVA_SHADER).then(|| {
                        let tint = data
                            .vectors
                            .get("mml_vLavaTint")
                            .map_or([1.0; 3], |t| [t[0], t[1], t[2]]);
                        (
                            data.floats
                                .get("mml_fLavaBrightness")
                                .copied()
                                .unwrap_or(1.0),
                            tint,
                        )
                    }),
                }
            }
            Err(e) => {
                self.warn_once(format!("material {name}: {e:#}"));
                Material::default()
            }
        };
        self.materials.insert(name.to_owned(), material.clone());
        material
    }

    /// Read a model's MMH and MSH, with its lightmaps applied to the meshes that have an entry.
    fn read_model(&mut self, resref: &str, lightmaps: &Lightmaps) -> Result<ModelData> {
        let (name, mmh) = read_hierarchy(self.rm, resref)?;
        self.read_hierarchy_model(&name, &mmh, lightmaps)
    }

    fn read_hierarchy_model(&mut self, name: &str, mmh: &Mmh, lightmaps: &Lightmaps) -> Result<ModelData> {
        let (model, warning) = read_model_data(self.rm, name, mmh, lightmaps)?;
        if let Some(warning) = warning {
            self.warn_once(warning);
        }
        Ok(model)
    }

    /// Append the drawable meshes of `model`, placed with `base` as the model transform. `bones`
    /// is the bone count of the model's skeleton, if it has one. A mesh with bone indices is
    /// skinned to the palette, and its node transform is not applied: its vertices are already
    /// in the model's bind-pose space.
    fn add_model(
        &mut self,
        model: &ModelData,
        base: Mat4,
        lightmaps: &Lightmaps,
        skin: Option<Skin>,
        ambient: bool,
        draws: &mut Vec<Draw>,
    ) {
        for (index, placed) in placed_meshes(&model.roots, base) {
            let Some(mesh) = model.meshes.get(index) else {
                continue;
            };
            let (transform, skin) = match skin {
                Some(skin) if !mesh.vertices.bone_indices.is_empty() => (base, Some(skin)),
                _ => (placed, None),
            };
            self.add_distortion_mesh(mesh, transform);
            if let Some(draw) = self.draw(mesh, transform, lightmaps, skin) {
                append_vial_draw(draw, &self.textures, draws);
            }
        }
        self.add_sources(model, base, ambient);
    }

    /// Keep the refraction triangles separately from colour draws. This uses the bind pose;
    /// moving or skinned placed meshes still need their animated transforms carried into the pass.
    fn add_distortion_mesh(&mut self, mesh: &MeshData, transform: Mat4) {
        if !self.material(&mesh.material_name).distortion_mesh {
            return;
        }
        let key = format!(":{}", mesh.material_name.to_ascii_lowercase());
        let material = if let Some(cached) = self.distortion_materials.get(&key) {
            *cached
        } else {
            let loaded = distortion_material(self.rm, &mesh.material_name)
                .ok()
                .flatten()
                .map(|(texture, blend)| (self.add_texture(texture), blend));
            self.distortion_materials.insert(key, loaded);
            loaded
        };
        let Some((texture, blend @ crate::particles::ParticleBlend::Distortion(_))) = material
        else {
            return;
        };
        let vertices = valid_triangles(&mesh.indices, mesh.vertices.positions.len())
            .into_iter()
            .map(|index| {
                let index = index as usize;
                crate::particles::ParticleVertex {
                    position: transform
                        .transform_point3(Vec3::from(mesh.vertices.positions[index]))
                        .to_array(),
                    uv: mesh.vertices.uv0.get(index).copied().unwrap_or_default(),
                    color: [1.0; 4],
                }
            })
            .collect::<Vec<_>>();
        if !vertices.is_empty() {
            self.distortion_meshes
                .push(crate::particles::ParticleBatch {
                    texture,
                    blend,
                    vertices,
                });
        }
    }

    /// The cube map `name` of a probe (`brc999d_probe_8o.dds`), as RGBA8 faces and levels. None if
    /// it does not read or is not a square cube of six faces.
    fn probe_cube(&mut self, name: &str) -> Option<ProbeCube> {
        let base = name.strip_suffix(".dds").unwrap_or(name);
        let bytes = self.rm.get(base, DDS).ok()?;
        let image = dds::parse(&bytes).ok()?;
        if !image.is_cubemap || image.layers != 6 || image.width != image.height {
            self.warn_once(format!("probe cube {name}: not a square cube map"));
            return None;
        }
        let faces = (0..6)
            .map(|face| {
                (0..image.mip_count)
                    .map(|mip| image.to_rgba8_layer(face, mip))
                    .collect()
            })
            .collect();
        Some(ProbeCube {
            name: base.to_owned(),
            size: image.width,
            faces,
        })
    }

    /// Record the point lights and particle emitters of `model` placed at `base`.
    fn add_sources(&mut self, model: &ModelData, base: Mat4, ambient: bool) {
        for (world, node) in placed_nodes(&model.roots, base) {
            if let Some(probe) = &node.probe {
                let position = world.transform_point3(Vec3::ZERO);
                if std::env::var_os("ORIGINS_LIGHT_LOG").is_some() {
                    eprintln!("probe {} at {position:?} cube {}", node.name, probe.cube);
                }
                let cube = self.probe_cube(&probe.cube);
                self.probes.push(LightProbeSource {
                    position,
                    sh: probe_matrices(&probe.sh),
                    cube,
                    room: None,
                });
            }
            if let Some(light) = &node.light {
                if std::env::var_os("ORIGINS_LIGHT_LOG").is_some() {
                    eprintln!(
                        "pointlight {} {:?} a {} r {} domain {} static {} var {} period {} {} gid {} restricted {} prio {}",
                        node.name,
                        light.color,
                        light.color_alpha,
                        light.radius,
                        light.affect_domain,
                        light.is_static,
                        light.intensity_variation,
                        light.intensity_period,
                        light.intensity_period_delta,
                        light.group_id,
                        light.restricted,
                        light.priority
                    );
                }
                self.points.push(PointLightSource {
                    position: world.transform_point3(Vec3::ZERO),
                    color: Vec3::from(light.color),
                    radius: light.radius * knob("ORIGINS_LIGHT_RADIUS", 1.0),
                    characters_only: light.affect_domain == 1,
                    is_static: light.is_static,
                    owner: 0,
                    priority: light.priority,
                });
                self.point_flicker.push(light.into());
            }
            if let Some(emitter) = &node.emitter {
                let material = self.material(&emitter.material);
                if std::env::var_os("ORIGINS_LIGHT_LOG").is_some() {
                    eprintln!(
                        "emitter {} node {} model {} rows {} cols {} fps {} rnd {} type {} life {} rate {}",
                        emitter.material,
                        node.name,
                        model.name,
                        emitter.flipbook_rows,
                        emitter.flipbook_columns,
                        emitter.flipbook_fps,
                        emitter.flipbook_random_start,
                        emitter.flipbook_type,
                        emitter.life,
                        emitter.birth_rate
                    );
                    eprintln!(
                        "  age map {:?} speed {} spread {:?} movement {:?} scale_range {} scale_mult {:?} color_mult {:?} orient {} inherit {}",
                        emitter.age_map,
                        emitter.initial_speed,
                        emitter.spawn_spread,
                        emitter.movement_spread,
                        emitter.scale_range,
                        emitter.scale_multiplier,
                        emitter.color_multiplier,
                        emitter.orientation,
                        emitter.inheritance
                    );
                }
                if std::env::var("ORIGINS_SKIP_EMITTER")
                    .is_ok_and(|v| emitter.material.contains(&v))
                {
                    continue;
                }
                let mut emitter = emitter.clone();
                // A volume texture (flipbook type 2) is stepped through its slices over a particle's
                // life: the stack of slices is a one-column sheet of that many rows.
                let volume = ((emitter.flipbook_type == 2 || material.volume)
                    && !material.distortion)
                    .then(|| {
                        material
                            .diffuse
                            .as_deref()
                            .and_then(|name| self.volume_texture(name))
                    })
                    .flatten();
                let distortion_material = if material.distortion && emitter.flipbook_type == 2 {
                    let key = format!("{}:{}", emitter.material_library, emitter.material);
                    let loaded = if let Some(cached) = self.distortion_volumes.get(&key) {
                        *cached
                    } else {
                        let loaded = particle_material_for_emitter(
                            self.rm,
                            &emitter.material,
                            &emitter.material_library,
                            true,
                        )
                        .ok()
                        .flatten()
                        .map(|(texture, blend, slices)| (self.add_texture(texture), blend, slices));
                        self.distortion_volumes.insert(key, loaded);
                        loaded
                    };
                    loaded.map(|(id, blend, slices)| {
                        emitter.flipbook_rows = slices;
                        emitter.flipbook_columns = 1;
                        (id, blend)
                    })
                } else if material.distortion {
                    let key = format!("{}:{}", emitter.material_library, emitter.material);
                    if let Some(cached) = self.distortion_materials.get(&key) {
                        *cached
                    } else {
                        let loaded = particle_material_in(
                            self.rm,
                            &emitter.material,
                            &emitter.material_library,
                        )
                        .ok()
                        .flatten()
                        .map(|(texture, blend)| (self.add_texture(texture), blend));
                        self.distortion_materials.insert(key, loaded);
                        loaded
                    }
                } else {
                    None
                };
                if material.distortion && distortion_material.is_none() {
                    continue;
                }
                let blend = distortion_material
                    .map(|(_, blend)| blend)
                    .unwrap_or_else(|| {
                        if material.surface.is_additive() {
                            crate::particles::ParticleBlend::Additive
                        } else {
                            crate::particles::ParticleBlend::Alpha
                        }
                    });
                let texture = if let Some((id, _)) = distortion_material {
                    id
                } else if let Some((id, slices)) = volume {
                    emitter.flipbook_rows = slices;
                    emitter.flipbook_columns = 1;
                    emitter.flipbook_type = 2;
                    id
                } else {
                    material
                        .diffuse
                        .as_deref()
                        .and_then(|name| self.texture(name))
                        .unwrap_or(WHITE_TEXTURE)
                };
                configure_emitter_uv(self.rm, &mut emitter);
                let wind_response = if ambient && crate::wind::enabled()
                    && matches!(blend, crate::particles::ParticleBlend::Alpha | crate::particles::ParticleBlend::Additive)
                {
                    crate::wind::response(&emitter, &model.name, &node.name,
                        material.diffuse.as_deref().unwrap_or_default())
                } else {
                    0.0
                };
                self.emitters.push(EmitterSource {
                    transform: world,
                    wind_response,
                    emitter,
                    texture,
                    blend,
                });
            }
        }
    }

    /// Append the meshes of a rigid model (see [`rigid_of`]). Each mesh is taken to the model's
    /// bind pose (its node's world transform), then skinned to its node's bone, so the node's
    /// animation moves it. The draw is placed by `base`, as a skinned draw is.
    fn add_rigid(
        &mut self,
        model: &ModelData,
        meshes: &[(usize, usize, Mat4)],
        base: Mat4,
        lightmaps: &Lightmaps,
        skin: Skin,
        draws: &mut Vec<Draw>,
    ) {
        for &(index, bone, world) in meshes {
            let Some(mesh) = model.meshes.get(index) else {
                continue;
            };
            self.add_distortion_mesh(mesh, base * world);
            let Some(mut draw) = self.draw(mesh, base, lightmaps, None) else {
                continue;
            };
            for v in &mut draw.vertices {
                v.position = world.transform_point3(Vec3::from(v.position)).into();
                v.normal = world
                    .transform_vector3(Vec3::from(v.normal))
                    .normalize_or_zero()
                    .into();
            }
            let joint = (skin.base + bone) as u32;
            draw.influences = Some(vec![
                Influence {
                    joints: [joint, 0, 0, 0],
                    weights: [1.0, 0.0, 0.0, 0.0],
                };
                draw.vertices.len()
            ]);
            append_vial_draw(draw, &self.textures, draws);
        }
    }

    fn draw(
        &mut self,
        mesh: &MeshData,
        transform: Mat4,
        lightmaps: &Lightmaps,
        skin: Option<Skin>,
    ) -> Option<Draw> {
        let indices = valid_triangles(&mesh.indices, mesh.vertices.positions.len());
        if indices.is_empty() {
            return None;
        }
        let material = self.material(&mesh.material_name);
        if material.occluder || material.distortion {
            return None;
        }

        let influences = skin.and_then(|skin| {
            let (mut influences, invalid) = influences_of(&mesh.vertices, &mesh.bones, skin.bones);
            if invalid > 0 {
                self.warn_once(format!(
                    "mesh {}: {invalid} bone references outside the {} bones",
                    mesh.material_name, skin.bones
                ));
            }
            // The influences must match the vertices one to one, or the mesh is not skinned.
            if influences.len() != mesh.vertices.positions.len() {
                return None;
            }
            for influence in &mut influences {
                for joint in &mut influence.joints {
                    *joint += skin.base as u32;
                }
            }
            Some(influences)
        });

        // A water surface has no diffuse; its normal map takes the diffuse slot (the shader reads
        // it there for `Surface::Water`), and the water colour is the fallback.
        let diffuse_found = if material.water {
            material
                .normal
                .as_deref()
                .and_then(|name| self.texture(name))
        } else if matches!(material.surface, Surface::Hair | Surface::HairLod) {
            material
                .diffuse
                .as_deref()
                .and_then(|name| self.hair_texture(name))
        } else {
            material
                .diffuse
                .as_deref()
                .and_then(|name| self.texture(name))
        };
        let diffuse_fallback = if material.water {
            WATER_TEXTURE
        } else if material.untextured {
            BLACK_TEXTURE
        } else {
            // A diffuse that is not in the install draws grey, once per material name in the
            // log; magenta only when asked for (ORIGINS_MAGENTA_MISSING=1, a debugging marker)
            let magenta = std::env::var_os("ORIGINS_MAGENTA_MISSING").is_some_and(|v| v != "0");
            if diffuse_found.is_none() {
                self.warn_once(format!(
                    "material {} (mesh {}): no diffuse texture, drawing {}",
                    mesh.material_name,
                    mesh.group_name,
                    if magenta { "magenta" } else { "grey" }
                ));
            }
            if magenta {
                MISSING_TEXTURE
            } else {
                GREY_TEXTURE
            }
        };

        let diffuse_found = match (material.lava, diffuse_found) {
            (Some((brightness, tint)), Some(id)) => {
                Some(self.lava_texture(&mesh.material_name, id, brightness, tint))
            }
            _ => diffuse_found,
        };
        // A terrain piece is blended on the GPU from the palette atlas and the three masks
        // (`terrain1.psh`). `ORIGINS_TERRAIN_BAKE=1` draws the old CPU bake of the low map, and `0`
        // the low map itself.
        let mode = std::env::var("ORIGINS_TERRAIN_BAKE").unwrap_or_default();
        let mut terrain_blend = None;
        let mut palette_normal = None;
        let mut diffuse_found = diffuse_found;
        if material.terrain && mode.is_empty() {
            if let (Some(slots), Some(palette)) = (&material.terrain_blend, &material.palette) {
                let palette = self.texture(palette);
                let v = self.texture(&slots.mask_v);
                let a = self.texture(&slots.mask_a);
                let a2 = self.texture(&slots.mask_a2);
                if let (Some(palette), Some(mask_v), Some(mask_a), Some(mask_a2)) =
                    (palette, v, a, a2)
                {
                    diffuse_found = Some(palette);
                    palette_normal = slots
                        .palette_normal
                        .as_deref()
                        .and_then(|name| self.texture(name));
                    terrain_blend = Some(TerrainBlend {
                        mask_v,
                        mask_a,
                        mask_a2,
                        params: slots.params,
                    });
                }
            }
        }
        let diffuse_found = if material.terrain && terrain_blend.is_none() && mode != "0" {
            self.baked_terrain(&mesh.material_name, &material, diffuse_found)
        } else {
            diffuse_found
        };

        // The lightmap multiplies the diffuse only if the diffuse loaded, as in the C++.
        let mut lightmap = None;
        if diffuse_found.is_some() && material.lightmap_slot {
            if let Some(entry) = lightmaps.get(&mesh.id) {
                lightmap = self.texture(&entry.texture);
            }
        }

        let mut vertices = vertices_of(&mesh.vertices);
        if material.water {
            // Water does not use a tangent-space normal. Carry the colour in this
            // slot instead, without expanding the vertex layout for every mesh.
            let colors = water_vertex_colors(&mesh.vertices);
            for (vertex, color) in vertices.iter_mut().zip(colors) {
                vertex.tangent = color;
            }
        }
        if material.terrain && lightmap.is_some() {
            if let Some(entry) = lightmaps.get(&mesh.id) {
                for v in &mut vertices {
                    v.uv1 = [
                        v.uv0[0] * entry.scale[0] + entry.offset[0],
                        v.uv0[1] * entry.scale[1] + entry.offset[1],
                    ];
                }
            }
        }

        // The normal map is read by the lit branch and by the lightmapped one (the room shader,
        // `static1.psh`, samples `smpNormalMap` too). A terrain has its own palette of maps, and a
        // water surface its normal map in the diffuse slot.
        let normal = if terrain_blend.is_some() {
            palette_normal
        } else if let Some((decal, _)) = material.flowing.as_ref() {
            // A river's foam layer rides in the normal slot (`waterflowing0`: `smpDecal`).
            self.texture(decal)
        } else if matches!(material.surface, Surface::Hair | Surface::HairLod) {
            material
                .normal_map
                .as_deref()
                .and_then(|name| self.hair_texture(name))
        } else if !material.water && !material.terrain && knob("ORIGINS_NORMAL_MAP", 1.0) > 0.5 {
            material
                .normal_map
                .as_deref()
                .and_then(|name| self.texture(name))
        } else {
            None
        };
        // Static room shaders read the same named mask as the lit branch. Terrain has its
        // own palette specular colours; water uses this slot for its flowing-water mask.
        let terrain_relief = material.terrain_blend.as_ref().filter(|slots| {
            terrain_blend.is_some() && crate::terrain::relief_enabled()
                && slots.relief_scales.iter().flatten().any(|&scale| scale > 0.0)
        });
        let specular = if let Some(terrain) = terrain_relief {
            // terrain.mat uses palette constants for specular, freeing this texture binding.
            self.terrain_relief(terrain, palette_normal)
        } else if let Some((_, mask)) = material.flowing.as_ref() {
            // and its water mask in the specular slot (`smpWaterMask`).
            self.texture(mask)
        } else if matches!(material.surface, Surface::Hair | Surface::HairLod)
            || (!material.terrain
                && !material.water
                && self.specular_enabled
                && (lightmap.is_none() || self.room_specular_enabled))
        {
            material
                .specular_map
                .as_deref()
                .and_then(|name| self.texture(name))
                .or_else(|| {
                    if material.static_architecture && crate::gpu::material_reflections() {
                        self.texture("Default_SpecularMask")
                    } else {
                        None
                    }
                })
        } else {
            None
        };
        // Harness: `ORIGINS_TERRAIN_LOG=1` prints each terrain piece's vertex count and box (pass 324: the camp's
        // 128 m pieces have 8 to 10 thousand vertices, 0.7 to 1.2 m apart near the hero).
        if material.terrain && std::env::var_os("ORIGINS_TERRAIN_LOG").is_some() {
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for v in &vertices {
                let p = transform.transform_point3(Vec3::from(v.position));
                lo = lo.min(p);
                hi = hi.max(p);
            }
            eprintln!(
                "terrain {}: {} vertices {} triangles, box {lo:?} .. {hi:?}",
                mesh.material_name,
                vertices.len(),
                indices.len() / 3
            );
        }
        let mut authored_relief = material
            .relief
            .as_ref()
            .filter(|_| !material.water && !material.terrain && knob("ORIGINS_RELIEF", 1.0) > 0.5)
            .and_then(|(name, aspect)| Some((self.texture(name)?, *aspect)));
        let enhanced_relief = MATERIAL_RELIEF.load(Ordering::Relaxed);
        let material_levels = if enhanced_relief
            && !matches!(material.surface, Surface::Hair | Surface::HairLod)
        {
            authored_relief.and_then(|(id, _)| {
                let levels = *self.material_relief_levels
                    .entry(id)
                    .or_insert_with(|| crate::terrain::material_relief_levels(&self.textures[id]));
                if levels.is_none() {
                    authored_relief = None;
                }
                levels
            })
        } else {
            None
        };
        let derived_relief = if material.relief.is_none()
            && authored_relief.is_none()
            && knob("ORIGINS_DERIVED_RELIEF", 0.0) > 0.5
            && knob("ORIGINS_RELIEF", 1.0) > 0.5
            && suitable_tiled_relief(&material, &vertices, transform)
        {
            normal
                .and_then(|id| self.derived_relief(id))
                // A sentinel marks a generated height map; the shader keeps it shallow.
                .map(|id| (id, 1024.0))
        } else {
            None
        };
        if std::env::var_os("ORIGINS_RELIEF_AUDIT").is_some() && derived_relief.is_some() {
            eprintln!(
                "derived relief draw {} normal {:?}",
                mesh.material_name, material.normal_map
            );
        }
        // Regular materials carry the height range and the relief mode in unused water rows.
        let mut water_params = material.water_params;
        if let (Some(terrain), Some(height)) = (terrain_relief, specular) {
            let levels = self.terrain_relief_levels.entry(height)
                .or_insert_with(|| crate::terrain::relief_levels(&self.textures[height]));
            water_params[0..2].copy_from_slice(&terrain.relief_scales);
            water_params[2..6].copy_from_slice(levels);
            water_params[7][0] = 1.0;
            water_params[7][1] = if enhanced_relief { 1.0 } else { 0.0 };
        }
        if let Some([low, inverse]) = material_levels {
            water_params[6] = [low, inverse, -1.0, 0.0];
        }
        if derived_relief.is_some() || material_levels.is_some() {
            // Keep the ray inside the draw's UV rectangle.
            let (mut lo, mut hi) = (glam::Vec2::splat(f32::MAX), glam::Vec2::splat(f32::MIN));
            for v in &vertices {
                let uv = glam::Vec2::from(v.uv0);
                lo = lo.min(uv);
                hi = hi.max(uv);
            }
            water_params[7] = [lo.x, lo.y, hi.x, hi.y];
        }
        Some(Draw {
            transform,
            vertices,
            indices,
            diffuse: diffuse_found.unwrap_or(diffuse_fallback),
            lightmap,
            normal,
            specular,
            emissive: material
                .emissive
                .as_deref()
                .filter(|_| !material.water && !material.terrain && lightmap.is_none())
                .and_then(|name| self.texture(name)),
            relief: authored_relief.or(derived_relief),
            lit: lightmap.is_none()
                && !mesh.vertices.normals.is_empty()
                && !material.water
                && material.lava.is_none(),
            material: mesh.material_name.clone(),
            influences,
            cutout: material.cutout,
            fade: false,
            keep_near: false,
            plant_wind: [0.0; 4],
            terrain: material.terrain,
            terrain_blend,
            surface: if knob("ORIGINS_TINTED_GLASS", 0.0) > 0.5
                && suitable_tinted_glass(&material, &mesh.material_name, specular.is_some())
            {
                Surface::TintedGlass
            } else if knob("ORIGINS_TINTED_GLASS", 0.0) > 0.5
                && suitable_vial_glass(&material, specular.is_some())
            {
                Surface::VialGlass
            } else if knob("ORIGINS_TINTED_GLASS", 0.0) > 0.5 {
                authored_glass_surface(&material, &mesh.material_name, specular.is_some())
            } else {
                material.surface
            },
            water: water_params,
            eye: material.eye,
            falloff: material.falloff,
            reflection: [
                if matches!(material.surface, Surface::Hair | Surface::HairLod)
                    && !self.specular_enabled
                {
                    0.0
                } else {
                    1.0
                },
                material.reflection_mult,
            ],
            cast_shadow: mesh.shadow.cast_runtime,
            receive_shadow: mesh.shadow.receive_runtime,
        })
    }

    /// Append the models of a room. Each model is placed by the room transform, then its own.
    fn add_room(&mut self, rml: &RoomModels, draws: &mut Vec<Draw>) {
        let room = Mat4::from_rotation_translation(quat(rml.orientation), Vec3::from(rml.position));

        for model in &rml.models {
            let data = match self.read_model(&model.resref, &model.lightmaps) {
                Ok(data) => data,
                Err(e) => {
                    self.warn_once(format!("room model {}: {e:#}", model.resref));
                    continue;
                }
            };
            // A zero scale would collapse the model. The C++ default for a missing scale is also 0.
            let scale = if model.scale == 0.0 { 1.0 } else { model.scale };
            let base = room
                * node_local(model.position, model.orientation)
                * Mat4::from_scale(Vec3::splat(scale));
            self.add_model(&data, base, &model.lightmaps, None, true, draws);
        }
    }
}

/// A model without bones, posed by the node transforms of an animation (a door swinging on its
/// hinge). Every node is a bone, so the animation poses it as a skin does: bone `b` is the node
/// with index `b`, in depth-first order. See [`Loader::add_rigid`].
struct Rigid {
    skeleton: Skeleton,
    /// Each mesh drawn: its index in the model, its bone, and the bind-pose world transform of
    /// its node.
    meshes: Vec<(usize, usize, Mat4)>,
}

/// The rigid skeleton of `model`, if `clip` animates at least one of its nodes (by name, as a
/// skeleton's tracks are matched). None otherwise, so a model with no animated node is drawn
/// unposed.
fn rigid_of(model: &ModelData, clip: &AnimData) -> Option<Rigid> {
    fn visit(
        node: &ModelNode,
        parent: Option<usize>,
        parent_world: Mat4,
        nodes: &mut Vec<SkeletonNode>,
        worlds: &mut Vec<Mat4>,
        meshes: &mut Vec<(usize, usize, Mat4)>,
    ) {
        let index = nodes.len();
        let world = parent_world * node_local(node.position, node.rotation);
        nodes.push(SkeletonNode {
            name: node.name.clone(),
            parent,
            bone: Some(index),
            crust_part: node.crust_part,
            bind: Transform {
                translation: node.position,
                rotation: node.rotation,
                scale: [1.0; 3],
            },
        });
        worlds.push(world);
        if let Some(mesh) = node.mesh {
            meshes.push((mesh, index, world));
        }
        for child in &node.children {
            visit(child, Some(index), world, nodes, worlds, meshes);
        }
    }

    let mut nodes = Vec::new();
    let mut worlds = Vec::new();
    let mut meshes = Vec::new();
    for root in &model.roots {
        visit(
            root,
            None,
            Mat4::IDENTITY,
            &mut nodes,
            &mut worlds,
            &mut meshes,
        );
    }
    if meshes.is_empty() || !nodes.iter().any(|n| clip.track(&n.name).is_some()) {
        return None;
    }
    let bone_nodes = (0..nodes.len()).collect();
    let inverse_bind = worlds.iter().map(|w| w.inverse().to_cols_array()).collect();
    Some(Rigid {
        skeleton: Skeleton {
            animation_scale: [1.0; 3],
            nodes,
            bone_nodes,
            inverse_bind,
        },
        meshes,
    })
}

/// The particle texture of a material, for an emitter that is not placed in a scene (an effect's):
/// its texture and blend. Distortion materials pack the warp and modifier maps for the
/// distortion pass; a missing warp map returns None.
pub fn particle_material(
    rm: &ResMan,
    name: &str,
) -> Result<Option<(Texture, crate::particles::ParticleBlend)>> {
    particle_material_in(rm, name, "")
}

/// As [`particle_material`], for an emitter that names its material library (`NodeEmitMaterialLibrary`, `.mal`): a
/// material with no `.mao` of its own is the library's inline definition (`02_Explode` of `vfx_spell_exp.mal`).
pub fn particle_material_in(
    rm: &ResMan,
    name: &str,
    library: &str,
) -> Result<Option<(Texture, crate::particles::ParticleBlend)>> {
    Ok(particle_material_impl(rm, name, library, false, false)?.map(|(t, b, _)| (t, b)))
}

/// Resolve an emitter material, stacking volume slices when requested.
pub fn particle_material_for_emitter(
    rm: &ResMan,
    name: &str,
    library: &str,
    volume: bool,
) -> Result<Option<(Texture, crate::particles::ParticleBlend, u32)>> {
    particle_material_impl(rm, name, library, false, volume)
}

/// Read the distortion pass of a placed mesh, including dual-pass diffuse materials.
pub fn distortion_material(
    rm: &ResMan,
    name: &str,
) -> Result<Option<(Texture, crate::particles::ParticleBlend)>> {
    Ok(particle_material_impl(rm, name, "", true, false)?.map(|(t, b, _)| (t, b)))
}

fn particle_material_impl(
    rm: &ResMan,
    name: &str,
    library: &str,
    include_diffuse: bool,
    volume: bool,
) -> Result<Option<(Texture, crate::particles::ParticleBlend, u32)>> {
    let data = match rm.get(base_name(name), MAO) {
        Ok(bytes) => MaterialData::parse(&bytes)?,
        Err(e) => {
            let mal = aurora::filetype::from_extension("mal")
                .zip((!library.is_empty()).then(|| library.split('.').next().unwrap_or(library)))
                .and_then(|(mal, lib)| rm.get(lib, mal).ok())
                .and_then(|bytes| MaterialData::from_library(&bytes, name));
            mal.ok_or(e)?
        }
    };
    let class = data.material.to_ascii_lowercase();
    let volume = volume
        || data
            .default_semantic
            .to_ascii_lowercase()
            .starts_with("voltex");
    let distortion = DISTORTION_SHADERS.contains(&class.as_str())
        || (include_diffuse && class == "distortionmaskdiffuse.mat");
    if include_diffuse && !distortion {
        return Ok(None);
    }
    let (surface, _) = crate::material_alpha::MaterialStates::default()
        .resolve(rm, &data.material, &data.default_semantic)
        .unwrap_or_else(|| blend_of(&data.default_semantic));
    if distortion {
        let Some(warp) = data
            .textures
            .get("mml_tDistortion")
            .filter(|n| !n.is_empty())
        else {
            return Ok(None);
        };
        let decode = |name: &str| {
            if volume {
                decode_volume(rm, base_name(name))
            } else {
                decode_texture(rm, base_name(name)).map(|t| (t, 1))
            }
        };
        let Ok((warp, slices)) = decode(warp) else {
            return Ok(None);
        };
        let modifiers = data
            .textures
            .get("mml_tDistortionModifiers")
            .filter(|n| !n.is_empty())
            .and_then(|n| decode(n).ok());
        let texture = pack_distortion_texture_sliced(
            &format!(
                "{library}:{name}:{}",
                if volume { "volume" } else { "flat" }
            ),
            &warp,
            slices,
            modifiers.as_ref().map(|(t, count)| (t, *count)),
        );
        let get = |key, default| data.floats.get(key).copied().unwrap_or(default);
        let invert = get("mml_fdistortion_invert", 1.0);
        let params = crate::particles::DistortionParams {
            magnitude: get("mml_fdistortion_magnitude", 5.0) * (1.0 - 2.0 * invert),
            fade_distance: get("mml_fdistortion_fade_distance", 50.0),
            fade_multiplier: get("mml_fdistortion_fade_multiplier", 0.0),
        };
        return Ok(Some((
            texture,
            crate::particles::ParticleBlend::Distortion(params),
            slices,
        )));
    }
    let diffuse = diffuse_slot(&data).ok_or_else(|| anyhow!("material {name} has no diffuse"))?;
    let (texture, slices) = if volume {
        decode_volume(rm, base_name(&diffuse))?
    } else {
        (decode_texture(rm, base_name(&diffuse))?, 1)
    };
    Ok(Some((
        texture,
        if surface.is_additive() {
            crate::particles::ParticleBlend::Additive
        } else {
            crate::particles::ParticleBlend::Alpha
        },
        slices,
    )))
}

/// Pack the two authored maps into one texture for the distortion pass.
#[cfg(test)]
fn pack_distortion_texture(name: &str, warp: &Texture, modifiers: Option<&Texture>) -> Texture {
    pack_distortion_texture_sliced(name, warp, 1, modifiers.map(|m| (m, 1)))
}

fn pack_distortion_texture_sliced(
    name: &str,
    warp: &Texture,
    slices: u32,
    modifiers: Option<(&Texture, u32)>,
) -> Texture {
    let source = warp.pixels();
    let mask = modifiers
        .and_then(|(m, count)| {
            image::RgbaImage::from_raw(m.width, m.height, m.pixels().into_owned())
                .map(|image| (image, count))
        })
        .map(|(m, count)| {
            if count == 1 && slices > 1 {
                let tile = image::imageops::resize(
                    &m,
                    warp.width,
                    warp.height / slices,
                    image::imageops::FilterType::Triangle,
                );
                let mut stacked = image::RgbaImage::new(warp.width, warp.height);
                for slice in 0..slices {
                    image::imageops::replace(
                        &mut stacked,
                        &tile,
                        0,
                        i64::from(slice * tile.height()),
                    );
                }
                stacked
            } else {
                image::imageops::resize(
                    &m,
                    warp.width,
                    warp.height,
                    image::imageops::FilterType::Triangle,
                )
            }
        });
    let mut rgba = Vec::with_capacity(source.len());
    for (i, pixel) in source.chunks_exact(4).enumerate() {
        let alpha = mask.as_ref().map_or(255, |m| m.as_raw()[i * 4 + 3]);
        rgba.extend_from_slice(&[pixel[3], pixel[1], 0, alpha]);
    }
    Texture {
        name: format!("<distortion:{name}>"),
        width: warp.width,
        height: warp.height,
        rgba,
        compressed: None,
    }
}

/// Select the UV addressing used by the emitter material's shader. Plain VFX shaders sample
/// the whole texture even when the emitter retains old contact-sheet dimensions.
pub fn configure_emitter_uv(rm: &ResMan, emitter: &mut render::model_dragonage::Emitter) {
    if emitter.flipbook_type == 2 {
        return; // Volume textures use the stacked slice coordinates.
    }
    let name = base_name(&emitter.material);
    let data = rm.get(name, MAO).ok()
        .and_then(|bytes| MaterialData::parse(&bytes).ok())
        .or_else(|| {
            let ty = aurora::filetype::from_extension("mal")?;
            let bytes = rm.get(base_name(&emitter.material_library), ty).ok()?;
            MaterialData::from_library(&bytes, name)
        });
    if let Some(data) = data {
        if data.material.eq_ignore_ascii_case("vfx.mat")
            && particle_semantic_uses_sheet(&data.default_semantic) == Some(false) {
            emitter.flipbook_rows = 1;
            emitter.flipbook_columns = 1;
        }
    }
}

fn particle_semantic_uses_sheet(semantic: &str) -> Option<bool> {
    let semantic = semantic.to_ascii_lowercase();
    if semantic.contains("contactsheet") || semantic.contains("voltex")
        || matches!(semantic.as_str(), "blend_atm" | "alternatedecalblend" | "alternatedecaladdv")
    {
        return Some(true);
    }
    match semantic.as_str() {
        "opaque" | "addv" | "blend" | "blend_dba" | "additive_dba" | "sorted" | "wireframe"
        | "chunky" | "chunkyblend" | "chunkyaddv" | "chunkyscroll" | "chunkyscrollblend"
        | "chunkyscrolladdv" => Some(false),
        _ => None, // Keep the authored settings when the shader is unknown.
    }
}

/// Whether the material of an emitter lays a splat decal (`ContactSheetBlendSplat`, the blood pools'
/// `l_po_deca_f`) instead of facing the camera.
pub fn is_splat_material(rm: &ResMan, name: &str) -> bool {
    rm.get(base_name(name), MAO)
        .ok()
        .and_then(|bytes| MaterialData::parse(&bytes).ok())
        .is_some_and(|data| data.default_semantic == "ContactSheetBlendSplat")
}

/// The diffuse slot of a material, using the C++ fallback order. A material with a custom shader
/// names its colour texture another way, so after those come the sky's `SkyBackground`, and then
/// the first slot that is not a normal, relief, specular, mask or lightmap texture.
fn diffuse_slot(data: &MaterialData) -> Option<String> {
    let standard = ["mml_tDiffuse", "mml_tPackedTexture", "LowLodMap"]
        .iter()
        .filter_map(|slot| data.textures.get(*slot))
        .find(|name| !name.is_empty());
    if let Some(name) = standard {
        return Some(name.clone());
    }
    if let Some(name) = data
        .textures
        .get("SkyBackground")
        .filter(|name| !name.is_empty())
    {
        return Some(name.clone());
    }
    const NOT_COLOUR: [&str; 6] = ["normal", "relief", "spec", "mask", "lightmap", "height"];
    data.textures
        .iter()
        .find(|(slot, name)| {
            let slot = slot.to_ascii_lowercase();
            !name.is_empty() && !NOT_COLOUR.iter().any(|word| slot.contains(word))
        })
        .map(|(_, name)| name.clone())
}

/// Log a decoded texture's size and blocks to stderr, with `ORIGINS_TEX_LOG` set (a debugging aid).
fn log_texture(texture: &Texture) {
    if std::env::var_os("ORIGINS_TEX_LOG").is_some() {
        let blocks = texture
            .compressed
            .as_ref()
            .map(|c| (c.format, c.mips.len()));
        eprintln!(
            "tex {}: {}x{} {blocks:?}",
            texture.name, texture.width, texture.height
        );
    }
}

/// Decode the DDS texture `name`, mip level 0.
pub fn decode_texture(rm: &ResMan, name: &str) -> Result<Texture> {
    let bytes = rm.get(name, DDS)?;
    decode_dds_bytes(name, &bytes)
}

/// Decode DDS `bytes` (a texture named `name`), mip level 0. For a texture that is not a resource, such as a
/// save's `screen.dds` read from its file.
pub fn decode_dds_bytes(name: &str, bytes: &[u8]) -> Result<Texture> {
    let image = dds::parse(bytes).map_err(|e| anyhow!("{e}"))?;
    Ok(texture_of(name, image))
}

/// Decode a volume texture (or any DDS) with its slices stacked into one tall image, and how many
/// there are (see [`dds::parse_slices`]).
fn decode_volume(rm: &ResMan, name: &str) -> Result<(Texture, u32)> {
    let bytes = rm.get(name, DDS)?;
    let (image, slices) = dds::parse_slices(&bytes).map_err(|e| anyhow!("{e}"))?;
    Ok((texture_of(&format!("<volume>{name}"), image), slices))
}

fn texture_of(name: &str, image: dds::Image) -> Texture {
    // A BC1 or BC3 texture is kept as its blocks, which the GPU takes as they are. The file's
    // mip levels are kept as they are, and the rest of the chain is made on upload. Anything
    // else is RGBA8, and its mips are made on upload too.
    let (width, height) = (image.width, image.height);
    let blocks = matches!(image.format, dds::PixelFormat::Bc1 | dds::PixelFormat::Bc3)
        && !image.is_cubemap
        && image.layers == 1;
    if blocks {
        let format = image.format;
        let mips = image.mipmaps.into_iter().map(|m| m.data).collect();
        return Texture {
            name: name.to_owned(),
            width,
            height,
            rgba: Vec::new(),
            compressed: Some(Compressed { format, mips }),
        };
    }
    Texture {
        name: name.to_owned(),
        width,
        height,
        rgba: image.to_rgba8(0),
        compressed: None,
    }
}

/// The triangles of `indices` whose vertices all exist, as a flat index list.
/// A trailing partial triangle is dropped.
fn valid_triangles(indices: &[u16], vertex_count: usize) -> Vec<u16> {
    let (triangles, _partial) = indices.as_chunks::<3>();
    triangles
        .iter()
        .filter(|tri| tri.iter().all(|&i| usize::from(i) < vertex_count))
        .flat_map(|tri| tri.iter().copied())
        .collect()
}

/// The skin influences of each vertex, from its decoded bone indices and weights, for a palette
/// of `bone_count` bones. Each index is local to the mesh and goes through `table` (the mesh's
/// bone table) to a skin bone. An empty table means the index is the skin bone already. A
/// missing weight list means full weight on the first index. An index outside the table or the
/// palette, or one that is not a whole number, gets no weight, and the rest are renormalized.
/// Returns the influences and the number of references that were dropped. A vertex with no
/// weight left is bound to bone 0.
fn influences_of(vertices: &Vertices, table: &[u32], bone_count: usize) -> (Vec<Influence>, usize) {
    // The local index of a vertex selects its skin bone through the mesh's table. With no table
    // the index is the skin bone.
    let skin_bone = |local: usize| match table.get(local) {
        Some(&bone) => Some(bone as usize),
        None if table.is_empty() => Some(local),
        None => None,
    };
    let mut dropped = 0;
    let influences = vertices
        .bone_indices
        .iter()
        .enumerate()
        .map(|(i, indices)| {
            let weights = vertices
                .bone_weights
                .get(i)
                .copied()
                .unwrap_or([1.0, 0.0, 0.0, 0.0]);
            let mut influence = Influence::default();
            for k in 0..4 {
                let local = indices[k];
                let bone = if local.fract() == 0.0 && local >= 0.0 {
                    skin_bone(local as usize).filter(|&b| b < bone_count)
                } else {
                    None
                };
                match bone {
                    Some(bone) => {
                        influence.joints[k] = bone as u32;
                        influence.weights[k] = weights[k];
                    }
                    None if weights[k] > 0.0 => dropped += 1,
                    None => {}
                }
            }
            let sum: f32 = influence.weights.iter().sum();
            if sum > 0.0 {
                for w in &mut influence.weights {
                    *w /= sum;
                }
            } else {
                influence.weights = [1.0, 0.0, 0.0, 0.0];
            }
            influence
        })
        .collect();
    (influences, dropped)
}

/// GPU vertices from the decoded attributes. Missing attributes are zero.
/// The tangent of vertex `i`, with its handedness in w: the sign that makes the mesh's own binormal
/// equal to `cross(normal, tangent) * w` (the shader's binormal). The stored binormal is what the
/// normal maps were baked against, so a mirrored UV island takes its own sign. Without a binormal
/// stream the stored tangent is used as it is.
fn tangent_of(v: &Vertices, i: usize) -> [f32; 4] {
    let t = v.tangents.get(i).copied().unwrap_or_default();
    let (Some(b), Some(n)) = (v.binormals.get(i), v.normals.get(i)) else {
        return t;
    };
    let cross = Vec3::from(*n).cross(Vec3::new(t[0], t[1], t[2]));
    let sign = if cross.dot(Vec3::new(b[0], b[1], b[2])) < 0.0 {
        -1.0
    } else {
        1.0
    };
    [t[0], t[1], t[2], sign]
}

/// Relative authored RGB variation and validated alpha for water meshes. The absolute
/// in-scatter scale is unknown, so RGB is normalized to the mesh mean; invalid streams
/// keep the previous neutral factor. The retail lake meshes contain out-of-range alpha.
fn water_vertex_colors(v: &Vertices) -> Vec<[f32; 4]> {
    use render::model_dragonage::VertexFormat;
    let count = v.positions.len();
    let recognized = matches!(
        v.color_format,
        Some(
            VertexFormat::Float32x4
                | VertexFormat::Float16x4
                | VertexFormat::Color
                | VertexFormat::Uint8x4N
        )
    );
    if !recognized || v.colors.len() != count || count == 0 {
        return vec![[1.0; 4]; count];
    }
    let valid_rgb = v.colors.iter().all(|c| {
        c[..3]
            .iter()
            .all(|x| x.is_finite() && (0.0..=1.0).contains(x))
    });
    let valid_alpha = v
        .colors
        .iter()
        .all(|c| c[3].is_finite() && (0.0..=1.0).contains(&c[3]));
    let mut mean = [0.0; 3];
    if valid_rgb {
        for color in &v.colors {
            for i in 0..3 {
                mean[i] += color[i] / count as f32;
            }
        }
    }
    v.colors
        .iter()
        .map(|c| {
            let mut out = [1.0; 4];
            for i in 0..3 {
                if valid_rgb && mean[i] > 1e-4 {
                    out[i] = c[i] / mean[i];
                }
            }
            if valid_alpha {
                out[3] = c[3];
            }
            out
        })
        .collect()
}

fn vertices_of(v: &Vertices) -> Vec<Vertex> {
    v.positions
        .iter()
        .enumerate()
        .map(|(i, &position)| Vertex {
            position,
            normal: v.normals.get(i).copied().unwrap_or_default(),
            uv0: v.uv0.get(i).copied().unwrap_or_default(),
            uv1: v.uv1.get(i).copied().unwrap_or_default(),
            tangent: tangent_of(v, i),
        })
        .collect()
}

/// Where a skinned model's bones are in the scene palette.
#[derive(Debug, Clone, Copy)]
pub struct Skin {
    /// Bones in the model's skeleton.
    pub bones: usize,
    /// Index of the model's first bone in the scene palette.
    pub base: usize,
}

/// A model to place in a scene.
#[derive(Debug, Clone)]
struct Placement {
    resref: String,
    animation_scale: [f32; 3],
    /// Model-to-world transform.
    transform: Mat4,
    lightmaps: Lightmaps,
    /// The animation the model's skeleton is posed with, if any.
    clip: Option<Arc<AnimData>>,
    /// Background models (a skydome) are drawn but do not count towards the bounds.
    background: bool,
    ambient: bool,
}

/// Where a placed model landed in a built scene.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    /// Its draws: a range of `scene.draws`. Empty if the model did not load.
    pub draws: Range<usize>,
    /// Its pose: an index of `scene.poses`, if it is posed by an animation.
    pub pose: Option<usize>,
}

/// A scene from [`SceneBuilder::build`].
pub struct BuiltScene {
    pub scene: Scene,
    /// Indices into `scene.draws` of the background models. Their transforms are for the caller
    /// to set each frame, as a skydome follows the camera.
    pub backgrounds: Vec<usize>,
    /// Models and textures that did not load, one line each.
    pub warnings: Vec<String>,
    /// Per placement, in the order [`SceneBuilder::model`] returned them.
    pub placed: Vec<Placed>,
    /// Indices into `scene.draws` of the marker boxes, in the order [`SceneBuilder::marker`] was
    /// called.
    pub markers: Vec<usize>,
}

/// Collects the models of an area or a room, then loads them into a [`Scene`].
///
/// Loading is in phases: the models are read in parallel, their materials are read, the
/// textures they name are decoded in parallel (each name once), and the draws are assembled.
pub struct SceneBuilder<'a> {
    rm: &'a ResMan,
    placements: Vec<Placement>,
    terrain_pairs: Vec<(usize, usize)>,
    room_placements: Vec<std::ops::Range<usize>>,
    /// Marker boxes: centre and half-size.
    markers: Vec<(Vec3, f32)>,
    /// Tree instances: index into `tree_names`, and world transform. See [`crate::trees`].
    trees: Vec<trees::PlacedTree>,
    /// The tree models of the environment's ARL, which the tree instances index.
    tree_names: Vec<String>,
    lighting: Lighting,
}

impl<'a> SceneBuilder<'a> {
    pub fn new(rm: &'a ResMan) -> Self {
        SceneBuilder {
            rm,
            placements: Vec::new(),
            terrain_pairs: Vec::new(),
            room_placements: Vec::new(),
            markers: Vec::new(),
            trees: Vec::new(),
            tree_names: Vec::new(),
            lighting: lighting_for(rm, None),
        }
    }

    /// Light the scene with the sun of `environment`, an ARL resref. Without this call the
    /// lightmapped surfaces get only their baked light. The environment's ARL also gives the tree
    /// models that the rooms' tree instances refer to.
    pub fn environment(&mut self, environment: &str) {
        self.lighting = lighting_for(self.rm, Some(environment));
        self.tree_names = self
            .rm
            .get(environment, ARL)
            .ok()
            .and_then(|arl| speedtree::parse_tree_names(&arl).ok())
            .unwrap_or_default();
    }

    /// Place model `resref` at `transform`. With `clip`, a model with a skeleton is posed by
    /// that animation; otherwise it keeps its bind pose. Returns the placement's index, as in
    /// [`BuiltScene::placed`].
    pub fn model(&mut self, resref: &str, transform: Mat4, clip: Option<Arc<AnimData>>) -> usize {
        self.model_with_animation_scale(resref, transform, clip, [1.0; 3])
    }

    /// Place a creature model whose appearance scales the displacement of its animation tracks.
    pub fn model_with_animation_scale(
        &mut self,
        resref: &str,
        transform: Mat4,
        clip: Option<Arc<AnimData>>,
        animation_scale: [f32; 3],
    ) -> usize {
        self.placements.push(Placement {
            resref: resref.to_owned(),
            animation_scale,
            transform,
            lightmaps: Lightmaps::new(),
            clip,
            background: false,
            ambient: false,
        });
        self.placements.len() - 1
    }

    /// Place a decorative or architectural instance from the area file.
    pub fn ambient_model(&mut self, resref: &str, transform: Mat4, clip: Option<Arc<AnimData>>) -> usize {
        let index = self.model(resref, transform, clip);
        self.placements[index].ambient = true;
        index
    }

    /// Place a background model, such as a skydome. It is drawn, but not counted in the bounds.
    pub fn background(&mut self, resref: &str, transform: Mat4) {
        self.placements.push(Placement {
            animation_scale: [1.0; 3],
            resref: resref.to_owned(),
            transform,
            lightmaps: Lightmaps::new(),
            clip: None,
            background: true,
            ambient: false,
        });
    }

    /// How many models are placed so far: the handle the next one gets.
    pub fn placement_count(&self) -> usize {
        self.placements.len()
    }

    /// Place the base and near layouts of room `room`, or the distant layout if only that one exists.
    /// Returns the number of layouts loaded.
    pub fn room(&mut self, room: &str) -> Result<usize> {
        self.room_with_layouts(room, room_layouts(self.rm, room))
    }

    /// Place the room's selected primary layouts. The room name also identifies its alternate
    /// terrain layout when terrain LOD is enabled.
    pub fn room_with_layouts(&mut self, room: &str, resolved: Vec<String>) -> Result<usize> {
        let first = self.placements.len();
        let mut layouts = 0;
        let mut lod_loader = Loader::new(self.rm);
        for layout in resolved {
            let bytes = self
                .rm
                .get(&layout, RML)
                .with_context(|| format!("reading {layout}.rml"))?;
            let mut rml =
                RoomModels::parse(&bytes).with_context(|| format!("parsing {layout}.rml"))?;
            let distance_lod = std::env::var("ORIGINS_TERRAIN_LOD").as_deref() == Ok("1");
            let mut low = rml.clone();
            if distance_lod || std::env::var("ORIGINS_TERRAIN_LOW").as_deref() == Ok("1") {
                low_terrain_layout(self.rm, room, &layout, &mut low, &mut lod_loader);
            }
            if !distance_lod {
                rml = low.clone();
            }
            layouts += 1;

            let room_transform =
                Mat4::from_rotation_translation(quat(rml.orientation), Vec3::from(rml.position));
            for tree in speedtree::parse_tree_instances(&bytes)
                .with_context(|| format!("trees of {layout}.rml"))?
            {
                let transform = room_transform
                    * node_local(tree.position, tree.orientation)
                    * Mat4::from_scale(Vec3::splat(tree.scale));
                self.trees.push(trees::PlacedTree {
                    tree: tree.tree,
                    transform,
                    draw_distance: tree.draw_distance,
                    wind_exposed: true,
                });
            }
            for (model, low_model) in rml
                .models
                .into_iter()
                .zip(low.models)
                .filter(|(m, _)| !m.resref.is_empty())
            {
                if std::env::var_os("ORIGINS_LIGHT_LOG").is_some() && model.resref.starts_with("fx")
                {
                    eprintln!(
                        "room model {} layout {layout} scale {} pos {:?} rot {:?}",
                        model.resref, model.scale, model.position, model.orientation
                    );
                }
                // A zero scale would collapse the model. The C++ default for a missing scale is also 0.
                let scale = if model.scale == 0.0 { 1.0 } else { model.scale };
                let transform = room_transform
                    * node_local(model.position, model.orientation)
                    * Mat4::from_scale(Vec3::splat(scale));
                let near_index = self.placements.len();
                let different = distance_lod && model.resref != low_model.resref;
                self.placements.push(Placement {
                    animation_scale: [1.0; 3],
                    resref: model.resref,
                    transform,
                    lightmaps: model.lightmaps,
                    clip: None,
                    background: false,
                    ambient: true,
                });
                if different {
                    let low_index = self.placements.len();
                    self.placements.push(Placement {
                        animation_scale: [1.0; 3],
                        resref: low_model.resref,
                        transform,
                        lightmaps: low_model.lightmaps,
                        clip: None,
                        background: false,
                        ambient: true,
                    });
                    self.terrain_pairs.push((near_index, low_index));
                }
            }
        }
        if first < self.placements.len() {
            self.room_placements.push(first..self.placements.len());
        }
        Ok(layouts)
    }

    /// Add a small box at `position`, to mark a point such as a waypoint.
    pub fn marker(&mut self, position: Vec3, half_size: f32) {
        self.markers.push((position, half_size));
    }

    /// Load everything placed so far. Models that fail to load are left out and reported.
    pub fn build(self) -> Result<BuiltScene> {
        self.build_with_wind(None, &mut |_| false)
    }

    /// Prepare the same area with optional wind. Shelter is tested once at the source of
    /// each ambient emitter and tree, before its vertices are grouped into draws.
    pub fn build_with_wind(
        self,
        wind: Option<crate::wind::Wind>,
        sheltered: &mut dyn FnMut(Vec3) -> bool,
    ) -> Result<BuiltScene> {
        let SceneBuilder {
            rm,
            placements,
            terrain_pairs,
            room_placements,
            markers,
            mut trees,
            tree_names,
            lighting,
        } = self;
        let mut loader = Loader::new(rm);

        // Phase 1: read the models and their skeletons, in parallel.
        let read = par_map(&placements, |p| read_placed(rm, p));
        let mut models: Vec<Option<(ModelData, Option<Skeleton>)>> = Vec::with_capacity(read.len());
        for (placement, (result, skeleton)) in placements.iter().zip(read) {
            match result {
                Ok((model, warning)) => {
                    if let Some(warning) = warning {
                        loader.warn_once(warning);
                    }
                    models.push(Some((model, skeleton)));
                }
                // A model the install lacks (`CN_UEM_BASa`, no `cn_uem*` anywhere in it) is not drawn and not
                // reported: the placement stays empty (pass 792, GUESSED: the original's log is not read)
                Err(_) if !rm.has(&resolve_model(rm, &placement.resref), MMH) => models.push(None),
                Err(e) => {
                    loader.warn_once(format!("model {}: {e:#}", placement.resref));
                    models.push(None);
                }
            }
        }

        // Phase 2: the materials, then the textures they name, decoded in parallel.
        let mut names = BTreeSet::new();
        for (placement, model) in placements.iter().zip(&models) {
            let Some((model, _)) = model else {
                continue;
            };
            for mesh in &model.meshes {
                let material = loader.material(&mesh.material_name);
                if let Some(diffuse) = material.diffuse {
                    names.insert(base_name(&diffuse).to_owned());
                }
                if material.lightmap_slot {
                    if let Some(entry) = placement.lightmaps.get(&mesh.id) {
                        names.insert(base_name(&entry.texture).to_owned());
                    }
                }
            }
        }
        loader.prefetch_textures(names.into_iter().collect());

        // Phase 3: the draws. Skinned models take the next slots of the palette.
        let mut draws = Vec::new();
        let mut palette = Vec::new();
        let mut poses = Vec::new();
        // Models that play the same clip share one animation, so each NPC does not copy the
        // skeleton and clip.
        let mut animations = HashMap::new();
        let mut backgrounds = Vec::new();
        let mut placed = vec![
            Placed {
                draws: 0..0,
                pose: None,
            };
            placements.len()
        ];
        for (index, (placement, model)) in placements.iter().zip(models).enumerate() {
            let Some((model, skeleton)) = model else {
                continue;
            };
            let first = draws.len();
            let poses_before = poses.len();
            // A model with no bones that its clip moves (a door on its hinge) is posed by a skeleton
            // of its nodes instead.
            let (skeleton, rigid) = match (skeleton, &placement.clip) {
                (None, Some(clip)) => match rigid_of(&model, clip) {
                    Some(rigid) => (Some(rigid.skeleton), Some(rigid.meshes)),
                    None => (None, None),
                },
                (skeleton, _) => (skeleton, None),
            };
            let skin = skeleton.map(|mut skeleton| {
                skeleton.animation_scale = placement.animation_scale;
                let bones = skeleton.bone_count();
                let base = palette.len();
                palette.resize(base + bones, Mat4::IDENTITY);
                if let Some(clip) = &placement.clip {
                    let key = (
                        placement.resref.clone(),
                        Arc::as_ptr(clip) as usize,
                        placement.animation_scale.map(f32::to_bits),
                    );
                    let animation = animations
                        .entry(key)
                        .or_insert_with(|| Arc::new(Animation::new(skeleton, (**clip).clone())));
                    poses.push(Pose {
                        base,
                        animation: animation.clone(),
                        radius: 0.0,
                    });
                }
                Skin { bones, base }
            });
            match (&rigid, skin) {
                (Some(meshes), Some(skin)) => {
                    loader.add_rigid(
                        &model,
                        meshes,
                        placement.transform,
                        &placement.lightmaps,
                        skin,
                        &mut draws,
                    );
                    // Rigid animation changes how meshes are submitted, not whether the model's
                    // other nodes exist. Keep its lights and emitters in the scene as well.
                    loader.add_sources(&model, placement.transform, placement.ambient);
                }
                _ => loader.add_model(
                    &model,
                    placement.transform,
                    &placement.lightmaps,
                    skin,
                    placement.ambient,
                    &mut draws,
                ),
            }
            if placement.ambient && placement.clip.is_none()
                && wind.is_some_and(|wind| wind != crate::wind::Wind::CALM)
            {
                crate::wind::prepare_authored_plants(
                    &mut draws[first..], sheltered,
                );
            }
            if poses.len() > poses_before {
                let radius = skinned_radius(&draws[first..]);
                if let Some(pose) = poses.last_mut() {
                    pose.radius = radius;
                }
            }
            if placement.background {
                backgrounds.extend(first..draws.len());
                // A background is the sky: opaque, and not fogged.
                for draw in &mut draws[first..] {
                    if matches!(
                        draw.surface,
                        Surface::Opaque | Surface::Skin | Surface::Wrinkle | Surface::SkinWrinkle
                    ) {
                        draw.surface = Surface::Sky;
                    }
                }
            }
            placed[index] = Placed {
                draws: first..draws.len(),
                pose: (poses.len() > poses_before).then_some(poses_before),
            };
        }

        // Marker boxes share one texture.
        let mut marker_draws = Vec::new();
        if !markers.is_empty() {
            let texture = loader.add_texture(Texture {
                name: "<marker>".into(),
                width: 1,
                height: 1,
                rgba: vec![255, 200, 40, 255],
                compressed: None,
            });
            for (center, half) in markers {
                marker_draws.push(draws.len());
                draws.push(marker_draw(texture, center, half));
            }
        }

        let mut wind_leaves = None;
        if let Some(wind) = wind {
            let mut exposed = |position| wind != crate::wind::Wind::CALM && !sheltered(position);
            for tree in &mut trees {
                tree.wind_exposed = exposed(tree.transform.w_axis.truncate());
            }
            for source in &mut loader.emitters {
                if source.wind_response != 0.0 && !exposed(source.transform.w_axis.truncate()) {
                    source.wind_response = 0.0;
                }
            }
            let sources = trees::wind_leaf_sources(rm, &trees, &tree_names);
            if std::env::var_os("ORIGINS_WIND_LOG").is_some() {
                let sources_in_air = loader.emitters.iter().filter(|s| s.wind_response > 0.0);
                eprintln!(
                    "wind: {}/{} trees exposed, {} leaf sources, {} ambient emitters",
                    trees.iter().filter(|tree| tree.wind_exposed).count(), trees.len(),
                    sources.len(), sources_in_air.clone().count()
                );
                for source in sources_in_air {
                    eprintln!("wind emitter: {} at {:?} response {:.2}",
                        source.emitter.material, source.transform.w_axis.truncate(), source.wind_response);
                }
            }
            if !sources.is_empty() {
                wind_leaves = Some(crate::wind::Leaves {
                    texture: loader.add_texture(crate::wind::leaf_texture(false)),
                    sources,
                    insects: Vec::new(),
                });
            }
        }

        // Tree draw ranges follow the camera after upload.
        let mut tree_lod = HashMap::new();
        if !trees.is_empty() {
            let (tree_draws, unknown) =
                trees::tree_draws(rm, &trees, &tree_names, &mut |t| loader.add_texture(t));
            if unknown > 0 {
                loader.warn_once(format!("{unknown} tree instances name no tree model"));
            }
            for (draw, lod) in tree_draws {
                if let Some(lod) = lod {
                    tree_lod.insert(draws.len(), lod);
                }
                draws.push(draw);
            }
        }

        if draws.is_empty() {
            bail!(
                "no drawable meshes among {} placed models",
                placements.len()
            );
        }
        let is_background: Vec<bool> = (0..draws.len()).map(|i| backgrounds.contains(&i)).collect();
        let bounds = bounds_of(
            draws
                .iter()
                .zip(&is_background)
                .filter(|(_, background)| !**background)
                .map(|(draw, _)| draw),
        );
        let warnings = std::mem::take(&mut loader.warnings);
        bind_probe_rooms(
            &mut loader.probes,
            room_placements
                .into_iter()
                .map(|range| placed[range].iter().flat_map(|p| &draws[p.draws.clone()])),
        );
        let mut scene = loader.finish(draws);
        scene.tree_lod = tree_lod;
        scene.wind = wind;
        scene.wind_leaves = wind_leaves;
        if crate::wetness::enabled() {
            scene.ambient_rain = placements
                .iter()
                .filter(|p| p.ambient)
                .map(|p| crate::wetness::rain_rate(&p.resref))
                .fold(0.0, f32::max);
        }
        scene.terrain_lod = terrain_pairs
            .into_iter()
            .filter_map(|(high, low)| {
                let high = placed[high].draws.clone();
                let low = placed[low].draws.clone();
                if high.is_empty() || low.is_empty() {
                    return None;
                }
                let bounds = bounds_of(scene.draws[high.clone()].iter());
                Some((high, low, bounds))
            })
            .collect();
        scene.bounds = bounds;
        scene.lighting = lighting;
        bind_fade_masks(rm, &mut scene);
        scene.palette = palette;
        scene.poses = poses;
        Ok(BuiltScene {
            scene,
            backgrounds,
            warnings,
            placed,
            markers: marker_draws,
        })
    }
}

fn bind_probe_rooms<'a, I>(probes: &mut [LightProbeSource], layouts: impl Iterator<Item = I>)
where
    I: Iterator<Item = &'a Draw> + Clone,
{
    if !crate::gpu::material_reflections() || !probes.iter().any(|p| p.cube.is_some()) {
        return;
    }
    let rooms: Vec<_> = layouts.filter_map(reflection_room).collect();
    for probe in probes.iter_mut().filter(|p| p.cube.is_some()) {
        probe.room = room_at_probe(&rooms, probe.position);
    }
}

/// Use the baked opaque geometry of each RML room as a reflection proxy. Outdoor terrain,
/// sky and effects do not bound a room. Walk the placed vertices once, during area load.
fn reflection_room<'a>(draws: impl Iterator<Item = &'a Draw> + Clone) -> Option<Aabb> {
    if draws.clone().any(|draw| draw.terrain) {
        return None;
    }
    let mut walls = false;
    let mut ceiling = false;
    let mut bounds = Aabb::EMPTY;
    for draw in draws.filter(|d| d.lightmap.is_some() && !d.cutout && d.surface == Surface::Opaque)
    {
        for vertex in &draw.vertices {
            bounds.include(draw.transform.transform_point3(vertex.position.into()));
            if !walls || !ceiling {
                let direction = draw
                    .transform
                    .transform_vector3(vertex.normal.into())
                    .normalize_or_zero();
                walls |= direction.z.abs() < 0.25 && direction.length_squared() > 0.5;
                ceiling |= direction.z < -0.75;
            }
        }
    }
    let size = bounds.max - bounds.min;
    (walls && ceiling && size.min_element() >= 1.0 && size.max_element() <= 100.0).then_some(bounds)
}

fn room_at_probe(rooms: &[Aabb], position: Vec3) -> Option<Aabb> {
    rooms
        .iter()
        .copied()
        .filter(|room| position.cmpge(room.min).all() && position.cmple(room.max).all())
        .min_by(|a, b| {
            let extent = |room: &Aabb| {
                let size = room.max - room.min;
                size.x * size.y * size.z
            };
            extent(a).total_cmp(&extent(b))
        })
}

/// Read a placed model and its skeleton. The warning, if any, is a missing MSH.
fn read_placed(
    rm: &ResMan,
    placement: &Placement,
) -> (Result<(ModelData, Option<String>)>, Option<Skeleton>) {
    let (name, mmh) = match read_hierarchy(rm, &placement.resref) {
        Ok(parsed) => parsed,
        Err(error) => return (Err(error), None),
    };
    let model = read_model_data(rm, &name, &mmh, &placement.lightmaps);
    // A skeleton that does not parse leaves the model unskinned.
    let skeleton = hierarchy_skeleton(&name, &mmh).ok().flatten();
    (model, skeleton)
}

fn read_hierarchy(rm: &ResMan, resref: &str) -> Result<(String, Mmh)> {
    let name = resolve_model(rm, resref);
    let bytes = rm.get(&name, MMH).with_context(|| format!("reading {name}.mmh"))?;
    let mmh = Mmh::parse(bytes).with_context(|| format!("parsing {name}.mmh"))?;
    Ok((name, mmh))
}

/// Read the MSH named by the hierarchy, with its per-placement lightmap UVs.
fn read_model_data(
    rm: &ResMan,
    name: &str,
    mmh: &Mmh,
    lightmaps: &Lightmaps,
) -> Result<(ModelData, Option<String>)> {
    let msh_ref = mmh.msh_name().with_context(|| format!("parsing {name}.mmh"))?;
    let mut warning = None;
    let msh = if msh_ref.is_empty() {
        None
    } else {
        let msh_base = base_name(&msh_ref).to_owned();
        let msh = rm.get(&msh_base, MSH).ok();
        if msh.is_none() {
            warning = Some(format!("model {name}: no MSH {msh_base}"));
        }
        msh
    };

    let model = ModelData::from_mmh(mmh, msh.as_deref(), lightmaps)
        .with_context(|| format!("parsing model {name}"))?;
    Ok((model, warning))
}

/// A box of half-size `half` centred on `center`, lit, with the marker texture.
/// A radius about the origin of a skinned model that holds its skinned draws in any pose: the
/// farthest bind-pose vertex, padded for the bones an animation moves beyond it.
fn skinned_radius(draws: &[Draw]) -> f32 {
    let farthest = draws
        .iter()
        .filter(|d| d.influences.is_some())
        .flat_map(|d| d.vertices.iter())
        .map(|v| Vec3::from(v.position).length())
        .fold(0.0f32, f32::max);
    farthest * 1.5 + 0.5
}

fn marker_draw(texture: usize, center: Vec3, half: f32) -> Draw {
    let mut vertices = Vec::new();
    let mut indices: Vec<u16> = Vec::new();
    for axis in 0..3 {
        for sign in [-1.0f32, 1.0] {
            let mut normal = [0.0f32; 3];
            normal[axis] = sign;
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            let corner = |a: f32, b: f32| {
                let mut p = [0.0f32; 3];
                p[axis] = sign * half;
                p[u] = a * half;
                p[v] = b * half;
                p
            };
            let quad = [
                corner(-1.0, -1.0),
                corner(1.0, -1.0),
                corner(1.0, 1.0),
                corner(-1.0, 1.0),
            ];
            let start = vertices.len() as u16;
            vertices.extend(quad.iter().map(|&position| Vertex {
                position,
                normal,
                tangent: [0.0; 4],
                ..Vertex::default()
            }));
            // Counter-clockwise seen from outside is the front face.
            let (p0, p1, p2) = (
                Vec3::from(quad[0]),
                Vec3::from(quad[1]),
                Vec3::from(quad[2]),
            );
            let flipped = (p1 - p0).cross(p2 - p0).dot(Vec3::from(normal)) < 0.0;
            let order: [u16; 6] = if flipped {
                [0, 2, 1, 0, 3, 2]
            } else {
                [0, 1, 2, 0, 2, 3]
            };
            indices.extend(order.iter().map(|&i| start + i));
        }
    }
    Draw {
        transform: Mat4::from_translation(center),
        vertices,
        indices,
        diffuse: texture,
        lightmap: None,
        lit: true,
        material: "<marker>".into(),
        influences: None,
        cutout: false,
        fade: false,
        keep_near: false,
        plant_wind: [0.0; 4],
        terrain: false,
        terrain_blend: None,
        surface: Surface::Opaque,
        water: WaterParams::default(),
        eye: [0.0; 4],
        falloff: crate::scene::DEFAULT_FALLOFF,
        reflection: crate::scene::DEFAULT_REFLECTION,
        // A diagnostic marker must never contribute to scene lighting.
        cast_shadow: false,
        receive_shadow: true,
        normal: None,
        specular: None,
        relief: None,
        emissive: None,
    }
}

/// `f` over `items` on up to one thread per core, with the results in input order.
pub fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let chunk = items.len().div_ceil(threads.max(1)).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(chunk)
            .map(|part| scope.spawn(|| part.iter().map(&f).collect::<Vec<R>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("a loader thread panicked"))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn vfx_shader_semantics_select_the_correct_uv_mode() {
        use super::particle_semantic_uses_sheet as uses_sheet;
        for name in ["Addv", "Blend", "ChunkyScrollAddv", "Blend_DBA"] {
            assert_eq!(uses_sheet(name), Some(false), "{name}");
        }
        for name in ["ContactSheetAddv", "Blend_Atm", "AlternateDecalAddv", "ChunkyContactSheetBlend", "ChunkyVolTexAddv"] {
            assert_eq!(uses_sheet(name), Some(true), "{name}");
        }
        assert_eq!(uses_sheet("UnknownShader"), None);
    }
    #[test]
    #[ignore = "needs DAO_PATH"]
    fn shipped_sword_distortion_keeps_its_maps_and_parameters() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&dir).unwrap();
        let (packed, blend) = super::particle_material(&rm, "fx_dis_noise01")
            .unwrap()
            .unwrap();
        let crate::particles::ParticleBlend::Distortion(params) = blend else {
            panic!("distortion material");
        };
        assert_eq!(params.magnitude, 10.0);
        assert!((params.fade_distance - 19.62).abs() < 0.001);
        assert_eq!(params.fade_multiplier, 0.0);
        let warp = super::decode_texture(&rm, "fx_d_noise01").unwrap();
        let mask = super::decode_texture(&rm, "fx_d_sphere_m").unwrap();
        assert_eq!(
            packed.rgba,
            super::pack_distortion_texture("test", &warp, Some(&mask)).rgba
        );
        assert!(packed.rgba.chunks_exact(4).any(|p| p[3] < 255));
    }

    #[test]
    #[ignore = "needs DAO_PATH; writes asset-family texture audit"]
    fn dump_surface_family_textures() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&dir).unwrap();
        for name in [
            "p_alchemy_vials_01d",
            "p_alchemy_vials_01s",
            "p_turkish_lamp_01d",
            "p_turkish_lamp_01s",
            "tci_windowbroken_d",
            "prp_tci_wind_lgd",
            "prp_tci_wind_lge",
            "fci_crwindow2_d",
            "fci_crwindow2_h",
        ] {
            let texture = super::decode_texture(&rm, name).unwrap();
            let rgba = texture.pixels();
            image::save_buffer(
                format!("target/surface-{name}.png"),
                &rgba,
                texture.width,
                texture.height,
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH; palace screen ray audit"]
    fn palace_screen_ray_audit() {
        let rm = aurora::dao::index_dao(&std::path::PathBuf::from(
            std::env::var_os("DAO_PATH").unwrap(),
        ))
        .unwrap();
        let scene = super::load_room_scene(&rm, "orz303d").unwrap();
        let camera = crate::camera::Camera {
            eye: glam::vec3(-57.092453, 40.986137, 2.187471),
            yaw: 80.961412_f32.to_radians(),
            pitch: (-5.000133_f32).to_radians(),
            roll: 0.0,
            fov_y: 59.999954_f32.to_radians(),
            near: 0.15,
            far: 4000.0,
            projection: crate::camera::Projection::Perspective,
        };
        std::fs::create_dir_all("target").unwrap();
        for name in ["dni_master_d", "dni_master_n"] {
            let tex = scene.textures.iter().find(|t| t.name.eq_ignore_ascii_case(name)).unwrap();
            image::save_buffer(format!("target/{name}-audit.png"), &tex.pixels(), tex.width, tex.height, image::ColorType::Rgba8).unwrap();
        }
        let forward = camera.forward();
        let right = forward.cross(glam::Vec3::Z).normalize();
        let up = right.cross(forward).normalize();
        for (x, y) in [
            (1280., 1350.),
            (1450., 1250.),
            (1600., 1100.),
            (1650., 600.),
            (850., 1250.),
        ] {
            let ray = (forward
                + right * ((x / 2560. * 2. - 1.) * (16. / 9.) * (camera.fov_y / 2.).tan())
                + up * ((1. - y / 1440. * 2.) * (camera.fov_y / 2.).tan()))
            .normalize();
            let mut hits = Vec::new();
            for draw in &scene.draws {
                for tri in draw.indices.chunks_exact(3) {
                    let p = |i: u16| {
                        draw.transform
                            .transform_point3(glam::Vec3::from(draw.vertices[i as usize].position))
                    };
                    let (a, b, c) = (p(tri[0]), p(tri[1]), p(tri[2]));
                    let (e1, e2) = (b - a, c - a);
                    let h = ray.cross(e2);
                    let det = e1.dot(h);
                    if det.abs() < 1e-8 {
                        continue;
                    }
                    let inv = 1. / det;
                    let s = camera.eye - a;
                    let u = inv * s.dot(h);
                    if !(0. ..=1.).contains(&u) {
                        continue;
                    }
                    let q = s.cross(e1);
                    let v = inv * ray.dot(q);
                    if v < 0. || u + v > 1. {
                        continue;
                    }
                    let t = inv * e2.dot(q);
                    if t <= 0. {
                        continue;
                    }
                    let uv = glam::Vec2::from(draw.vertices[tri[0] as usize].uv0) * (1.0 - u - v)
                        + glam::Vec2::from(draw.vertices[tri[1] as usize].uv0) * u
                        + glam::Vec2::from(draw.vertices[tri[2] as usize].uv0) * v;
                    hits.push((t, draw, uv));
                }
            }
            hits.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (t, d, uv) in hits.iter().take(3) {
                println!("pixel {x},{y} distance {t:.3} uv {uv:?} material {} diffuse {} normal {:?} relief {:?} lightmap {:?} surface {:?}",d.material,scene.textures[d.diffuse].name,d.normal.map(|i| &scene.textures[i].name),d.relief.map(|(i,a)| (&scene.textures[i].name,a)),d.lightmap.map(|i| &scene.textures[i].name),d.surface);
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn surface_family_room_placements() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
        for (name, ty) in names.into_iter().collect::<std::collections::BTreeSet<_>>() {
            if ty != super::RML {
                continue;
            }
            let Ok(bytes) = rm.get(&name, ty) else {
                continue;
            };
            let Ok(room) = render::model_dragonage::RoomModels::parse(&bytes) else {
                continue;
            };
            for model in room.models {
                let model_name = model.resref.to_ascii_lowercase();
                if [
                    "alchemy_vial",
                    "windowbroken",
                    "tcistwindow",
                    "bottlewine",
                    "turklamp",
                ]
                .iter()
                .any(|s| model_name.contains(s))
                {
                    println!(
                        "room={name} model={} position={:?}",
                        model.resref, model.position
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn inspect_surface_family_models() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&dir).unwrap();
        for model in [
            "prp_alchemy_vials_0",
            "prp_alchemy_vials01_0",
            "prp_tciwindowbrokendark_0",
            "prp_bottlewine_01_0",
        ] {
            match super::load_model_scene(&rm, model) {
                Ok(scene) => {
                    for draw in &scene.draws {
                        println!(
                            "{model}: material={} surface={:?} diffuse={} specular={:?}",
                            draw.material,
                            draw.surface,
                            scene.textures[draw.diffuse].name,
                            draw.specular.map(|i| scene.textures[i].name.clone())
                        );
                    }
                }
                Err(error) => println!("{model}: {error:#}"),
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn find_authored_pane_models() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let mut loader = super::Loader::new(&rm);
        for (name, ty) in names.into_iter().collect::<std::collections::BTreeSet<_>>() {
            if ty != super::MMH {
                continue;
            }
            let Ok(model) = loader.read_model(&name, &super::Lightmaps::new()) else {
                continue;
            };
            for mesh in model.meshes {
                let n = mesh.material_name.to_ascii_lowercase();
                if n.contains("tciwindowbroken") {
                    println!("model={name} material={n}");
                }
            }
        }
    }

    #[test]
    fn distortion_maps_pack_warp_and_modifier_channels() {
        let texture = |name: &str, rgba: Vec<u8>| super::Texture {
            name: name.into(),
            width: 2,
            height: 1,
            rgba,
            compressed: None,
        };
        let warp = texture("warp", vec![1, 2, 3, 4, 5, 6, 7, 8]);
        let modifier = texture("modifier", vec![9, 10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(
            super::pack_distortion_texture("x", &warp, Some(&modifier)).rgba,
            vec![4, 2, 0, 12, 8, 6, 0, 16]
        );
        assert_eq!(
            super::pack_distortion_texture("x", &warp, None).rgba,
            vec![4, 2, 0, 255, 8, 6, 0, 255]
        );
    }
    #[test]
    #[ignore = "needs DAO_PATH and a graphics adapter; writes paired showcase renders"]
    fn showcase_shipped_cave_relief() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let rm = aurora::dao::index_dao(&dir).unwrap();
        let mut scene = super::load_model_scene(&rm, "dne_cave01_0").unwrap();
        let draw = scene
            .draws
            .iter()
            .position(|d| d.material.eq_ignore_ascii_case("dne_cave"))
            .unwrap();
        let normal = scene.draws[draw].normal.unwrap();
        let height = super::height_from_normal(&scene.textures[normal], "derived").unwrap();
        let height_id = scene.textures.len();
        scene.textures.push(height);
        // Present the shipped material on a simple comparison plane at an oblique angle.
        let vertex = |y, z, u, v| super::Vertex {
            position: [0.0, y, z],
            normal: [-1.0, 0.0, 0.0],
            uv0: [u, v],
            tangent: [0.0, -1.0, 0.0, 1.0],
            ..Default::default()
        };
        scene.draws[draw].vertices = vec![
            vertex(1.5, -1.2, 0.0, 0.0),
            vertex(-1.5, -1.2, 2.0, 0.0),
            vertex(-1.5, 1.2, 2.0, 1.5),
            vertex(1.5, 1.2, 0.0, 1.5),
        ];
        scene.draws[draw].indices = vec![0, 1, 2, 0, 2, 3];
        scene.draws[draw].transform = glam::Mat4::IDENTITY;
        scene.draws[draw].lightmap = None;
        scene.draws[draw].lit = true;
        let camera = crate::camera::Camera::orbit(glam::Vec3::ZERO, 25.0, 0.0, 2.2, 3.0);
        let gpu = crate::gpu::headless().expect("graphics adapter");
        let renderer = crate::gpu::Renderer::new(&gpu, crate::gpu::OFFSCREEN_FORMAT);
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../showcase");
        std::fs::create_dir_all(&out).unwrap();
        for (file, relief) in [
            ("stone-relief-off.png", None),
            ("stone-relief-on.png", Some((height_id, 1.0))),
        ] {
            scene.draws[draw].relief = relief;
            let uploaded = renderer.upload(&gpu, &scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 2560, 1920)
                .unwrap()
                .save(out.join(file))
                .unwrap();
        }
    }

    #[test]
    fn face_surface_classification_does_not_depend_on_scatter() {
        use super::{face_surface as select, Surface};
        assert_eq!(
            select("Face.mat", Surface::Opaque, false, false),
            Surface::Skin
        );
        assert_eq!(
            select("face.mat", Surface::Opaque, false, true),
            Surface::SkinWrinkle
        );
        assert_eq!(
            select("Face.mat", Surface::Opaque, true, true),
            Surface::Opaque
        );
        assert_eq!(
            select("Face.mat", Surface::Translucent, false, true),
            Surface::Translucent
        );
        for class in ["Eye.mat", "HairAlpha.mat", "Character.mat", "Armour.mat"] {
            assert_eq!(select(class, Surface::Opaque, false, true), Surface::Opaque);
        }
    }

    #[test]
    fn only_humanoid_equipment_skin_tint_maps_supply_skin_coverage() {
        let material = |class: &str, semantic: &str, map: &str| MaterialData {
            material: class.into(),
            default_semantic: semantic.into(),
            textures: [("mml_tTintMask".into(), map.into())].into(),
            ..Default::default()
        };
        assert_eq!(
            super::equipment_skin_mask(&material("Character.mat", "ArmourSkinTintL2", "pf_cth_coma_0tL2.dds")),
            Some("pf_cth_coma_0tL2.dds")
        );
        for (class, semantic, mask) in [
            ("Character.mat", "ArmourSkinTint", "c_dog_tata.dds"),
            ("Character.mat", "ArmourSkinTint", "dpl_black32.dds"),
            ("Character.mat", "LerpedTint", "df_arm_nuda_0t.dds"),
            ("Weapon.mat", "ArmourSkinTint", "pf_cth_coma_0t.dds"),
        ] {
            assert_eq!(super::equipment_skin_mask(&material(class, semantic, mask)), None);
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn derived_relief_on_shipped_normal() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let rm = aurora::dao::index_dao(&dir).unwrap();
        let mut loader = super::Loader::new(&rm);
        let material = loader.material("dne_cave");
        assert!(super::suitable_relief(&material, "dne_cave"));
        assert!(material.relief.is_none());
        let id = loader
            .texture(material.normal_map.as_deref().unwrap())
            .unwrap();
        let height = loader.derived_relief(id).unwrap();
        let pixels = &loader.textures[height].rgba;
        let min = pixels.chunks_exact(4).map(|p| p[0]).min().unwrap();
        let max = pixels.chunks_exact(4).map(|p| p[0]).max().unwrap();
        assert!(max > min, "the normal map produces a non-flat height");
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn survey_relief_candidates() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let mut loader = Loader::new(&rm);
        let mut eligible = 0;
        let mut generated = 0;
        let mut unique = BTreeSet::new();
        for (name, ty) in names.into_iter().collect::<BTreeSet<_>>() {
            if ty != MAO {
                continue;
            }
            let m = loader.material(&name);
            if m.relief.is_some() || !suitable_relief(&m, &name) {
                continue;
            }
            eligible += 1;
            if let Some(height) = m
                .normal_map
                .as_deref()
                .and_then(|n| loader.texture(n))
                .and_then(|normal| loader.derived_relief(normal))
            {
                unique.insert(height);
                generated += 1;
            } else {
                eprintln!("no derived height for {name}");
            }
        }
        println!(
            "relief materials {generated}/{eligible}, {} unique height textures",
            unique.len()
        );
        assert!(generated > 0);
    }

    #[test]
    fn periodic_normal_slopes_recover_a_height_wave() {
        let n = 32usize;
        let mut rgba = Vec::new();
        for _y in 0..n {
            for x in 0..n {
                let height = |i: usize| (std::f32::consts::TAU * i as f32 / n as f32).sin();
                let slope = 0.5 * (height((x + 1) % n) - height(x));
                let nx = -slope / (1.0 + slope * slope).sqrt();
                rgba.extend_from_slice(&[128, 128, 128, ((nx + 1.0) * 127.5).round() as u8]);
            }
        }
        let normal = super::Texture {
            name: "wave".into(),
            width: n as u32,
            height: n as u32,
            rgba,
            compressed: None,
        };
        let height = super::height_from_normal(&normal, "height").unwrap();
        assert!(height.rgba[8 * 4] > height.rgba[24 * 4] + 30);
        assert!((height.rgba[0] as i32 - height.rgba[(n - 1) * 4] as i32).abs() < 12);
    }

    #[test]
    fn derived_relief_restricts_materials() {
        let mut material = super::Material {
            static_architecture: true,
            normal_map: Some("normal".into()),
            diffuse: Some("wall_stone".into()),
            ..Default::default()
        };
        assert!(super::suitable_relief(&material, "wall"));
        material.cutout = true;
        assert!(!super::suitable_relief(&material, "wall"));
        material.cutout = false;
        material.static_architecture = false;
        assert!(!super::suitable_relief(&material, "wall"));
    }

    #[test]
    fn derived_floor_relief_requires_a_large_upward_slab() {
        let material = super::Material {
            static_architecture: true,
            normal_map: Some("n".into()),
            ..Default::default()
        };
        let vertices: Vec<super::Vertex> = [
            [0.0, 0.0, 0.0],
            [4.0, 0.0, 0.0],
            [4.0, 4.0, 0.0],
            [0.0, 4.0, 0.0],
        ]
        .into_iter()
        .map(|position| super::Vertex {
            position,
            normal: [0.0, 0.0, 1.0],
            ..Default::default()
        })
        .collect();
        assert!(super::suitable_floor_relief(
            &material,
            &vertices,
            glam::Mat4::IDENTITY
        ));
        assert!(!super::suitable_floor_relief(
            &material,
            &vertices,
            glam::Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2)
        ));
        assert!(!super::suitable_floor_relief(
            &material,
            &vertices,
            glam::Mat4::from_scale(glam::Vec3::splat(0.1))
        ));
    }

    #[test]
    fn derived_relief_requires_repeating_planar_opaque_geometry() {
        let mut material = super::Material {
            relief_prop: true,
            normal_map: Some("n".into()),
            ..Default::default()
        };
        let vertices: Vec<super::Vertex> = [
            ([0., 0., 0.], [0., 0.]),
            ([4., 0., 0.], [2., 0.]),
            ([4., 4., 0.], [2., 2.]),
            ([0., 4., 0.], [0., 2.]),
        ]
        .into_iter()
        .map(|(position, uv0)| super::Vertex {
            position,
            uv0,
            normal: [0., 0., 1.],
            ..Default::default()
        })
        .collect();
        assert!(super::suitable_tiled_relief(
            &material,
            &vertices,
            glam::Mat4::IDENTITY
        ));
        let atlas: Vec<_> = vertices
            .iter()
            .map(|v| {
                let mut v = *v;
                v.uv0 = [v.uv0[0] * 0.5, v.uv0[1] * 0.5];
                v
            })
            .collect();
        assert!(super::suitable_tiled_relief(
            &material,
            &atlas,
            glam::Mat4::IDENTITY
        ));
        let mut irregular = atlas.clone();
        irregular[2].uv0 = [0.8, 0.8];
        assert!(!super::suitable_tiled_relief(
            &material,
            &irregular,
            glam::Mat4::IDENTITY
        ));
        material.diffuse = Some("prp_rug03_d".into());
        assert!(!super::suitable_tiled_relief(
            &material,
            &vertices,
            glam::Mat4::IDENTITY
        ));
        material.diffuse = None;
        material.cutout = true;
        assert!(!super::suitable_tiled_relief(
            &material,
            &vertices,
            glam::Mat4::IDENTITY
        ));
        material.cutout = false;
        material.relief_prop = false;
        assert!(!super::suitable_tiled_relief(
            &material,
            &vertices,
            glam::Mat4::IDENTITY
        ));
    }

    #[test]
    fn a_flat_normal_does_not_generate_relief() {
        let texture = super::Texture {
            name: "flat".into(),
            width: 4,
            height: 4,
            rgba: [128, 128, 255, 128].repeat(16),
            compressed: None,
        };
        assert!(super::height_from_normal(&texture, "flat").is_none());
    }

    #[test]
    fn terrain_relief_reconstruction_keeps_each_tile_periodic() {
        let (width, height) = (128, 256);
        let mut normal = super::Texture {
            name: "normal".into(),
            width,
            height,
            rgba: [128, 128, 128, 128].repeat((width * height) as usize),
            compressed: None,
        };
        assert!(super::terrain_height_from_normal(&normal, "flat").is_none());
        for y in 8..56 {
            for x in 8..56 {
                let phase = (x - 8) as f32 * std::f32::consts::TAU / 48.0;
                normal.rgba[(y * width as usize + x) * 4 + 3] =
                    (128.0 + 35.0 * phase.sin()) as u8;
            }
        }
        let relief = super::terrain_height_from_normal(&normal, "relief").unwrap();
        let levels = crate::terrain::relief_levels(&relief);
        assert!(levels[2][0] > 0.0);
        assert_eq!(levels[2][1], 0.0);
        let at = |x: usize, y: usize| relief.rgba[(y * width as usize + x) * 4];
        for y in 0..64 {
            assert_eq!(at(7, y), at(55, y));
            assert_eq!(at(56, y), at(8, y));
            assert_eq!(at(80, y), 128);
        }
    }

    #[test]
    fn authored_glass_keeps_alpha_state_and_excludes_other_families() {
        let alpha = Surface::AuthoredAlpha {
            mode: crate::scene::AlphaMode::DepthBlend,
            reference: 20,
            strict: true,
            two_sided: false,
            glass: false,
        };
        let material = Material {
            relief_prop: true,
            surface: alpha,
            ..Default::default()
        };
        let glass = authored_glass_surface(&material, "prp_tciwindowbrokenlit", true);
        assert_eq!(
            glass,
            Surface::AuthoredAlpha {
                mode: crate::scene::AlphaMode::DepthBlend,
                reference: 20,
                strict: true,
                two_sided: false,
                glass: true
            }
        );
        assert_eq!(authored_glass_surface(&material, "cloth", true), alpha);
        assert_eq!(authored_glass_surface(&material, "panel", true), alpha);
        assert_eq!(authored_glass_surface(&material, "window", false), alpha);
        let static_pane = Material {
            relief_prop: false,
            static_architecture: true,
            ..material.clone()
        };
        assert_eq!(
            authored_glass_surface(&static_pane, "stone_window", true),
            glass
        );
        let non_prop = Material {
            relief_prop: false,
            static_architecture: false,
            ..material.clone()
        };
        assert_eq!(authored_glass_surface(&non_prop, "glass", true), alpha);
        let opaque = Material {
            surface: Surface::Opaque,
            ..material
        };
        assert_eq!(
            authored_glass_surface(&opaque, "window", true),
            Surface::Opaque
        );
    }

    #[test]
    fn vial_glass_requires_the_shared_maps_and_opaque_material() {
        let mut material = Material {
            diffuse: Some("p_alchemy_vials_01d.dds".into()),
            specular_map: Some("p_alchemy_vials_01s.dds".into()),
            ..Default::default()
        };
        assert!(suitable_vial_glass(&material, true));
        assert!(!suitable_vial_glass(&material, false));
        material.cutout = true;
        assert!(!suitable_vial_glass(&material, true));
        material.cutout = false;
        material.diffuse = Some("other".into());
        assert!(!suitable_vial_glass(&material, true));
    }

    #[test]
    #[ignore = "needs DAO_PATH; run alone because it changes an environment variable"]
    fn installed_vial_body_is_separate_from_opaque_parts() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&dir).unwrap();
        std::env::set_var("ORIGINS_TINTED_GLASS", "0");
        let off = super::load_model_scene(&rm, "prp_alchemy_vials01_0").unwrap();
        std::env::set_var("ORIGINS_TINTED_GLASS", "1");
        let on = super::load_model_scene(&rm, "prp_alchemy_vials01_0").unwrap();
        std::env::remove_var("ORIGINS_TINTED_GLASS");
        let count = |scene: &Scene| scene.draws.iter().map(|d| d.indices.len()).sum::<usize>();
        assert_eq!(count(&off), count(&on));
        assert!(on
            .draws
            .iter()
            .any(|d| d.surface == Surface::VialGlass && !d.indices.is_empty()));
        assert!(on
            .draws
            .iter()
            .any(|d| d.surface == Surface::Opaque && !d.indices.is_empty()));
    }

    #[test]
    fn tinted_glass_requires_a_specular_bottle_material() {
        let mut material = super::Material::default();
        assert!(super::suitable_tinted_glass(
            &material,
            "BottleWine_01",
            true
        ));
        assert!(!super::suitable_tinted_glass(
            &material,
            "BottleWine_01",
            false
        ));
        assert!(!super::suitable_tinted_glass(&material, "CeramicMug", true));
        material.cutout = true;
        assert!(!super::suitable_tinted_glass(
            &material,
            "BottleWine_01",
            true
        ));
    }

    use super::*;

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn shipped_smoke_volume_keeps_slices_and_a_distinct_texture_name() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let (volume, slices) = decode_volume(&rm, "fx_smoke_vol").unwrap();
        let flat = decode_texture(&rm, "fx_smoke_vol").unwrap();
        assert!(slices > 1);
        assert_eq!(volume.width, flat.width);
        assert_eq!(volume.height, flat.height * slices);
        assert_ne!(volume.name, flat.name);
        let material = names
            .into_iter()
            .filter(|(_, ty)| *ty == MAO)
            .find_map(|(name, _)| {
                let data = rm
                    .get(&name, MAO)
                    .ok()
                    .and_then(|bytes| MaterialData::parse(&bytes).ok())?;
                diffuse_slot(&data)
                    .filter(|texture| base_name(texture).eq_ignore_ascii_case("fx_smoke_vol"))?;
                Some(name)
            })
            .expect("a shipped material references the smoke volume");
        let (stacked, _, count) = particle_material_for_emitter(&rm, &material, "", true)
            .unwrap()
            .unwrap();
        assert_eq!(count, slices);
        assert_eq!(stacked.height, volume.height);
        assert_eq!(stacked.name, volume.name);
        // The shipped Winter's Grasp smoke uses VolTexBlend even though its emitter
        // declares flipbook type 1; the material still requires the volume.
        let (by_semantic, _, count) =
            particle_material_for_emitter(&rm, "fx_smoke_vol_blend", "", false)
                .unwrap()
                .unwrap();
        assert_eq!(count, slices);
        assert_eq!(by_semantic.height, volume.height);
    }

    #[test]
    fn a_flat_distortion_modifier_repeats_on_each_volume_slice() {
        let texture = |name: &str, height, rgba| Texture {
            name: name.into(),
            width: 1,
            height,
            rgba,
            compressed: None,
        };
        let warp = texture("warp", 2, vec![0, 1, 2, 3, 4, 5, 6, 7]);
        let mask = texture("mask", 1, vec![0, 0, 0, 91]);
        let packed = pack_distortion_texture_sliced("volume", &warp, 2, Some((&mask, 1)));
        assert_eq!(packed.rgba, [3, 1, 0, 91, 7, 5, 0, 91]);
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn placed_distortion_meshes_keep_their_authored_geometry_and_colour_pass() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&dir).unwrap();
        let mut loader = Loader::new(&rm);
        let mut found = [false; 2];
        for name in ["prp_walldiv01_0", "hro_brknwll_snow_0"] {
            let model = loader.read_model(name, &Lightmaps::new()).unwrap();
            for (index, transform) in placed_meshes(&model.roots, Mat4::IDENTITY) {
                let Some(mesh) = model.meshes.get(index) else {
                    continue;
                };
                let material = loader.material(&mesh.material_name);
                if !material.distortion_mesh {
                    continue;
                }
                let class = usize::from(!material.distortion);
                if found[class] {
                    continue;
                }
                let before = loader.distortion_meshes.len();
                let placement = Mat4::from_translation(Vec3::new(3.0, 4.0, 5.0)) * transform;
                loader.add_distortion_mesh(mesh, placement);
                let Some(batch) = loader.distortion_meshes.get(before) else {
                    continue;
                };
                assert!(matches!(
                    batch.blend,
                    crate::particles::ParticleBlend::Distortion(_)
                ));
                let indices = valid_triangles(&mesh.indices, mesh.vertices.positions.len());
                assert_eq!(batch.vertices.len(), indices.len());
                let first = indices[0] as usize;
                assert_eq!(
                    batch.vertices[0].position,
                    placement
                        .transform_point3(Vec3::from(mesh.vertices.positions[first]))
                        .to_array()
                );
                assert_eq!(
                    batch.vertices[0].uv,
                    mesh.vertices.uv0.get(first).copied().unwrap_or_default()
                );
                let colour = loader.draw(mesh, placement, &Lightmaps::new(), None);
                assert_eq!(
                    colour.is_some(),
                    class == 1,
                    "{name} / {}",
                    mesh.material_name
                );
                eprintln!(
                    "{name}: {} ({})",
                    mesh.material_name,
                    if class == 0 {
                        "mask"
                    } else {
                        "diffuse and mask"
                    }
                );
                found[class] = true;
            }
        }
        assert_eq!(found, [true, true]);
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn placed_castle_lights_keep_their_flicker_parameters() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&dir).unwrap();
        let direct = load_room_scene(&rm, "lak201d").unwrap();
        assert_eq!(direct.points.len(), direct.point_flicker.len());
        assert!(direct
            .point_flicker
            .iter()
            .any(|p| p.amplitude > 0.3 && p.period > 0.0));
        let mut builder = SceneBuilder::new(&rm);
        for room in room_files(&rm, "lak201d").unwrap() {
            builder.room(&room).unwrap();
        }
        let built = builder.build().unwrap().scene;
        assert_eq!(built.point_flicker, direct.point_flicker);
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn placed_environment_sources_survive_scene_building() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&dir).unwrap();
        for area in ["den020d", "brc203d"] {
            let direct = load_room_scene(&rm, area).unwrap();
            let mut builder = SceneBuilder::new(&rm);
            for room in room_files(&rm, area).unwrap() {
                builder.room(&room).unwrap();
            }
            let built = builder.build().unwrap().scene;
            assert!(!direct.points.is_empty(), "{area} must contain lights");
            assert!(!direct.emitters.is_empty(), "{area} must contain emitters");
            assert_eq!(built.points.len(), direct.points.len(), "{area} lights");
            assert_eq!(
                built.emitters.len(),
                direct.emitters.len(),
                "{area} emitters"
            );
            for (a, b) in built.emitters.iter().zip(&direct.emitters) {
                assert_eq!(a.transform, b.transform, "{area} emitter placement");
                assert_eq!(
                    built.textures[a.texture].name,
                    direct.textures[b.texture].name
                );
            }
            eprintln!(
                "{area}: {} lights, {} emitters",
                built.points.len(),
                built.emitters.len()
            );
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH and ORIGINS_TERRAIN_LOD=1"]
    fn distance_terrain_lod_keeps_both_authored_camp_draws() {
        assert_eq!(std::env::var("ORIGINS_TERRAIN_LOD").as_deref(), Ok("1"));
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&dir).unwrap();
        let mut builder = SceneBuilder::new(&rm);
        builder.room("brc999d_0_0").unwrap();
        let built = builder.build().unwrap();
        assert_eq!(built.scene.terrain_lod.len(), 1);
        let (high, low, _) = &built.scene.terrain_lod[0];
        let triangles = |range: Range<usize>| {
            built.scene.draws[range]
                .iter()
                .map(|d| d.indices.len() / 3)
                .sum::<usize>()
        };
        assert_eq!(
            (triangles(high.clone()), triangles(low.clone())),
            (14825, 7411)
        );
        assert!(built
            .scene
            .textures
            .iter()
            .any(|t| t.name.contains("brc999d_0_0_100")));
        let direct = load_room_scene(&rm, "brc999d_0_0").unwrap();
        assert_eq!(direct.terrain_lod.len(), 1);
    }

    #[test]
    #[ignore = "needs DAO_PATH and ORIGINS_TERRAIN_LOW=1"]
    fn low_terrain_preset_uses_the_authored_camp_pair() {
        assert_eq!(std::env::var("ORIGINS_TERRAIN_LOW").as_deref(), Ok("1"));
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&dir).unwrap();
        let bytes = rm.get("brc999d_0_0_0", RML).unwrap();
        let mut near = RoomModels::parse(&bytes).unwrap();
        let original = near.models.clone();
        let mut loader = Loader::new(&rm);
        low_terrain_layout(&rm, "brc999d_0_0", "brc999d_0_0_0", &mut near, &mut loader);
        let changed: Vec<_> = original
            .iter()
            .zip(&near.models)
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].0.resref, "brc999d_9_0");
        assert_eq!(changed[0].1.resref, "brc999d_9_1");
        let mut mismatched = RoomModels::parse(&bytes).unwrap();
        mismatched
            .models
            .iter_mut()
            .find(|m| m.resref == "brc999d_9_0")
            .unwrap()
            .position[0] += 1.0;
        let expected = mismatched.models.clone();
        low_terrain_layout(
            &rm,
            "brc999d_0_0",
            "brc999d_0_0_0",
            &mut mismatched,
            &mut loader,
        );
        assert_eq!(mismatched.models, expected);
        assert!(changed[0]
            .1
            .lightmaps
            .values()
            .any(|lm| lm.texture.contains("100")));
        let high = loader
            .read_model(&changed[0].0.resref, &changed[0].0.lightmaps)
            .unwrap();
        let low = loader
            .read_model(&changed[0].1.resref, &changed[0].1.lightmaps)
            .unwrap();
        if std::env::var_os("ORIGINS_TERRAIN_WIREFRAME").is_some() {
            export_terrain_wireframes(&high, &low);
        }
        let triangles = |model: &ModelData| {
            model
                .meshes
                .iter()
                .map(|m| m.indices.len() / 3)
                .sum::<usize>()
        };
        assert!(triangles(&low) < triangles(&high));
        let mut builder = SceneBuilder::new(&rm);
        builder.room("brc999d_0_0").unwrap();
        let built = builder.build().unwrap();
        assert!(built
            .scene
            .textures
            .iter()
            .any(|t| t.name.contains("brc999d_0_0_100")));
        assert!(built
            .scene
            .draws
            .iter()
            .any(|d| d.terrain && d.indices.len() / 3 == triangles(&low)));
        eprintln!(
            "camp terrain triangles: {} -> {}",
            triangles(&high),
            triangles(&low)
        );
    }

    /// Project the actual installed terrain indices from above, with identical bounds for the two LODs.
    fn export_terrain_wireframes(high: &ModelData, low: &ModelData) {
        use image::{Rgb, RgbImage};
        const SIDE: i32 = 2560;
        let points = high.meshes.iter().flat_map(|m| m.vertices.positions.iter());
        let (mut min, mut max) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
        for p in points {
            for i in 0..2 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
        let centre = [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5];
        let width = (max[0] - min[0]).max(max[1] - min[1]);
        fn draw_line(img: &mut RgbImage, a: (i32, i32), b: (i32, i32)) {
            let (mut x, mut y) = a;
            let dx = (b.0 - x).abs();
            let sx = if x < b.0 { 1 } else { -1 };
            let dy = -(b.1 - y).abs();
            let sy = if y < b.1 { 1 } else { -1 };
            let mut error = dx + dy;
            loop {
                if x >= 0 && y >= 0 && x < SIDE && y < SIDE {
                    img.put_pixel(x as u32, y as u32, Rgb([112, 205, 223]));
                }
                if (x, y) == b {
                    break;
                }
                let e = 2 * error;
                if e >= dy {
                    error += dy;
                    x += sx;
                }
                if e <= dx {
                    error += dx;
                    y += sy;
                }
            }
        }
        for (name, model) in [("high", high), ("low", low)] {
            for (suffix, extent) in [("full", width * 1.05), ("detail", width * 0.22)] {
                let mut img = RgbImage::from_pixel(SIDE as u32, SIDE as u32, Rgb([16, 27, 39]));
                let project = |p: &[f32; 3]| -> (i32, i32) {
                    (
                        ((p[0] - centre[0]) / extent * SIDE as f32 + SIDE as f32 * 0.5) as i32,
                        (SIDE as f32 * 0.5 - (p[1] - centre[1]) / extent * SIDE as f32) as i32,
                    )
                };
                for mesh in &model.meshes {
                    for tri in mesh.indices.chunks_exact(3) {
                        let p = [tri[0], tri[1], tri[2]]
                            .map(|i| project(&mesh.vertices.positions[i as usize]));
                        if (0..3).all(|i| p[i].0 < 0)
                            || (0..3).all(|i| p[i].0 >= SIDE)
                            || (0..3).all(|i| p[i].1 < 0)
                            || (0..3).all(|i| p[i].1 >= SIDE)
                        {
                            continue;
                        }
                        for i in 0..3 {
                            draw_line(&mut img, p[i], p[(i + 1) % 3]);
                        }
                    }
                }
                let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../showcase")
                    .join(format!("terrain-mesh-{name}-{suffix}.png"));
                img.save(out).unwrap();
            }
        }
    }
    use aurora::filetype;

    #[test]
    fn missing_terrain_palette_sources_get_a_lookalike() {
        assert_eq!(
            substitute_texture("TER_DirtRock_D"),
            Some("tci_stonedirt_d")
        );
        assert_eq!(substitute_texture("ter_rock01_s"), Some("fci_rocks_s"));
        assert_eq!(substitute_texture("ter_dirtrock_h"), None);
        assert!(is_terrain_relief("TER_DirtRock_H") && !is_terrain_relief("ter_dirtrock_d"));
        assert_eq!(substitute_texture("tci_stonedirt_d"), None);
    }

    /// The eye constants come from an eye material only: `pn_eye_nrma.mao` (`Eye.mat`) carries the
    /// cornea and iris values, and another material with the same field takes none.
    #[test]
    fn only_an_eye_material_takes_the_eye_constants() {
        let eye = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<MaterialObject Name="PN_EYE_NRMa"><Material Name="Eye.mat"></Material>
<Texture Name="mml_tDiffuse" ResName="pn_eye_nrma_0d.dds"></Texture>
<Vector4f Name="mml_vEyeSpecularParameters" value="500.00 0.60 1.00 0.00"></Vector4f>
</MaterialObject>"#;
        let data = MaterialData::parse(eye.as_bytes()).unwrap();
        assert_eq!(eye_constants(&data), [500.0, 0.6, 1.0, 0.0]);
        let face = eye.replace("Eye.mat", "Face.mat");
        let data = MaterialData::parse(face.as_bytes()).unwrap();
        assert_eq!(eye_constants(&data), [0.0; 4]);
    }

    /// The engine hands the sun to the lights only for an area whose environment mode (3122) is set
    /// (`FUN_004625d0`): the interiors of the census (den501d, lak201d, orz901d) carry a placeholder
    /// colour with it unset, and the engine uses zero.
    #[test]
    fn the_sun_reaches_the_lights_only_in_environment_mode_one() {
        assert!(sun_in_use(None, Some(true)));
        assert!(sun_in_use(Some(true), Some(true)));
        assert!(!sun_in_use(Some(false), Some(true)));
        assert!(!sun_in_use(None, Some(false)));
        assert!(!sun_in_use(None, None));
    }

    /// Fog of the camp's day area (brc000d): colour (0.83, 0.7, 0.33), density 0.01, cap 0.6. At 10 m
    /// the fog is not seen, at 100 m `exp(-1)` is below the floor 0.4, so the floor holds.
    #[test]
    fn the_fog_keeps_exp_of_minus_the_squared_distance_times_density_down_to_one_minus_cap() {
        let (colour, density, cap) = fog_of(Vec3::new(0.83, 0.7, 0.33), 0.01, 0.6, 1.0);
        assert_eq!(colour, Vec3::new(0.83, 0.7, 0.33));
        assert!((fog_transmittance(density, cap, 10.0) - (-0.01f32).exp()).abs() < 1e-6);
        assert!((fog_transmittance(density, cap, 50.0) - (-0.25f32).exp()).abs() < 1e-6);
        assert!((fog_transmittance(density, cap, 100.0) - 0.4).abs() < 1e-6);
        assert!((fog_transmittance(density, cap, 1000.0) - 0.4).abs() < 1e-6);
        // A cap of 1 lets the fog take everything.
        assert!(fog_transmittance(density, 1.0, 1000.0) < 1e-6);
    }

    /// A terrain MAO's blend slots: the masks, the normal palette, the eight tile repeats (the
    /// matrix's first two rows) and the eight specular colours.
    #[test]
    fn a_terrain_mao_gives_its_blend_slots() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<MaterialObject Name="t_10_0">
<Texture Name="palette" ResName="t__pal.dds"></Texture>
<Texture Name="normal" ResName="t__nrm.dds"></Texture>
<Texture Name="mml_tReliefMapPalette" ResName="t__hgt.dds"></Texture>
<Matrix4x4f Name="mml_mReliefScale" value="0.005 0.006 0 0 0 0 0 0 0 0 0 0 0 0 0 0"></Matrix4x4f>
<Matrix4x4f Name="mml_mUVScaleValues" value="48 24 24 24 24 48 48 48 0 0 0 0 0 0 0 0"></Matrix4x4f>
<Vector4fArray Name="mml_vSpecularColor" value="0 0 0 0.01 0.25 0.25 0.25 0.05 0 0 0 0.01 0 0 0 0.01 0.25 0.25 0.25 0.05 0.25 0.25 0.25 0.05 0 0 0 0.01 0 0 0 0.01 " Size="8"></Vector4fArray>
<Texture Name="MaskV" ResName="t_10_0_v.dds"></Texture>
<Texture Name="MaskA" ResName="t_10_0_a.dds"></Texture>
<Texture Name="MaskA2" ResName="t_10_0_a2.dds"></Texture>
<Material Name="terrain.mat"></Material>
</MaterialObject>"#;
        let data = MaterialData::parse(xml.as_bytes()).unwrap();
        let slots = terrain_slots(&data).unwrap();
        assert_eq!(slots.mask_v, "t_10_0_v.dds");
        assert_eq!(slots.mask_a2, "t_10_0_a2.dds");
        assert_eq!(slots.palette_normal.as_deref(), Some("t__nrm.dds"));
        assert_eq!(slots.palette_height.as_deref(), Some("t__hgt.dds"));
        assert_eq!(slots.relief_scales[0], [0.005, 0.006, 0.0, 0.0]);
        assert_eq!(slots.params[0], [48.0, 24.0, 24.0, 24.0]);
        assert_eq!(slots.params[1], [24.0, 48.0, 48.0, 48.0]);
        assert_eq!(slots.params[3], [0.25, 0.25, 0.25, 0.05]);
        // A MAO without a mask has no blend.
        let mut bare = data;
        bare.textures.remove("MaskA");
        assert!(terrain_slots(&bare).is_none());
    }

    /// A probe file's matrices are read row by row, and the irradiance of the market probe for an
    /// upward normal is what the file's `L{..}` lines give (M33 = (0.886 L00 - 0.247 L20) / pi).
    #[test]
    fn a_probe_file_gives_its_irradiance() {
        let text = "0.00411016 0.01221977 0.01841192 -0.00699284 \r\n\
0.01221977 -0.00411016 0.01217824 -0.00159961 \r\n\
0.01841192 0.01217824 0.03040153 0.00162114 \r\n\
-0.00699284 -0.00159961 0.00162114 0.20576595 \r\n\
0.00222541 0.00752045 0.01272201 -0.00580931 \r\n\
0.00752045 -0.00222541 0.00811885 -0.00220904 \r\n\
0.01272201 0.00811885 0.02786632 0.00532491 \r\n\
-0.00580931 -0.00220904 0.00532491 0.17676410 \r\n\
0.00066760 0.00264790 0.00627649 -0.00426365 \r\n\
0.00264790 -0.00066760 0.00295947 -0.00297178 \r\n\
0.00627649 0.00295947 0.02656253 0.01390637 \r\n\
-0.00426365 -0.00297178 0.01390637 0.12047048 \r\n\r\n// debugging data\r\nL{00} 0.76534474 0.65954018 0.45844391\r\n";
        let probe = parse_probe(text.as_bytes()).unwrap();
        let up = probe_irradiance(&probe, Vec3::Z);
        assert!((up.x - 0.2390).abs() < 1e-3, "{up}");
        assert!((up.z - 0.1750).abs() < 2e-3, "{up}");
        // Not a probe: too few rows.
        assert!(parse_probe(b"1 2 3 4\r\n").is_none());
    }

    /// A `FlowingWater` MAO (the install's `wat_river00mat`) gives the river's foam layers and mask
    /// rows after the three normal layers and the pixel shader's two rows.
    #[test]
    fn water_colours_keep_variation_and_reject_invalid_alpha_or_format() {
        use render::model_dragonage::VertexFormat;
        let mut v = Vertices {
            positions: vec![[0.0; 3]; 2],
            colors: vec![[0.2, 0.4, 0.5, -3.0], [0.4, 0.4, 0.5, 2.0]],
            color_format: Some(VertexFormat::Float16x4),
            ..Vertices::default()
        };
        let colors = water_vertex_colors(&v);
        assert!((colors[0][0] - 2.0 / 3.0).abs() < 1e-5);
        assert!((colors[1][0] - 4.0 / 3.0).abs() < 1e-5);
        assert_eq!(colors[0][3], 1.0);
        v.colors[0][3] = 0.25;
        v.colors[1][3] = 0.75;
        assert_eq!(water_vertex_colors(&v)[0][3], 0.25);
        v.color_format = Some(VertexFormat::Uint8x4);
        assert_eq!(water_vertex_colors(&v), vec![[1.0; 4]; 2]);
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn installed_water_colours_preserve_rgb_and_reject_out_of_range_alpha() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&dir).unwrap();
        let mut loader = Loader::new(&rm);
        for name in ["ost101d_water_6522", "lak100d_water_12"] {
            let model = loader.read_model(name, &Lightmaps::new()).unwrap();
            let mesh = model
                .meshes
                .iter()
                .find(|mesh| loader.material(&mesh.material_name).water)
                .unwrap();
            let colors = water_vertex_colors(&mesh.vertices);
            assert_eq!(colors.len(), mesh.vertices.positions.len());
            assert!(
                colors.iter().any(|c| (c[0] - 1.0).abs() > 0.01),
                "{name}: RGB variation"
            );
            assert!(
                colors.iter().all(|c| c[3] == 1.0),
                "{name}: invalid alpha fallback"
            );
        }
    }

    #[test]
    fn a_flowing_water_material_carries_its_foam_and_mask_rows() {
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<MaterialObject Name=\"R\"><Material Name=\"Water.mat\"></Material>\
<DefaultSemantic Name=\"FlowingWater\"></DefaultSemantic>\
<Vector4f Name=\"mml_vVSHWaterAlphaMaskParams\" value=\"0.000 0.000 1.000 1.000\"></Vector4f>\
<Vector4fArray Name=\"mml_vVSHWaterDiffuseParams\" value=\"0.003 0.020 1.000 1.000 0.003 -0.020 0.500 0.500\"></Vector4fArray>\
<Vector4fArray Name=\"mat_vPSHWaterParams\" value=\"0.2 0.1 0.07 0.1 1.0 0.5 20.0 1.0\"></Vector4fArray>\
<Vector4fArray Name=\"mat_vVSHWaterParams\" value=\"0 0.04 1 0 0 -0.08 0.7 0 0.01 0 1.3 0\"></Vector4fArray>\
</MaterialObject>";
        let data = MaterialData::parse(xml.as_bytes()).unwrap();
        assert_eq!(data.default_semantic, "FlowingWater");
        let params = water_params(&data);
        assert_eq!(params[2], [0.01, 0.0, 1.3, 0.0]);
        assert_eq!(params[3], [0.2, 0.1, 0.07, 0.1]);
        assert_eq!(params[5], [0.003, 0.02, 1.0, 1.0]);
        assert_eq!(params[6], [0.003, -0.02, 0.5, 0.5]);
        assert_eq!(params[7], [0.0, 0.0, 1.0, 1.0]);
    }

    /// The fallbacks are at the indices the scene names (`MISSING_TEXTURE` magenta, `GREY_TEXTURE`
    /// the grey of a diffuse that is not in the install).
    #[test]
    fn the_fallback_textures_are_at_the_indices_the_scene_names() {
        let rm = aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64);
        let loader = Loader::new(&rm);
        assert_eq!(loader.textures[MISSING_TEXTURE].rgba, [255, 0, 255, 255]);
        assert_eq!(loader.textures[GREY_TEXTURE].rgba, [128, 128, 128, 255]);
        assert_eq!(loader.textures[WHITE_TEXTURE].rgba, [255, 255, 255, 255]);
    }

    /// A DXT1 file decodes as blocks, with no RGBA copy; its pixels are the decoder's, and a
    /// released texture has none.
    #[test]
    fn a_block_texture_is_kept_as_blocks_and_released() {
        let rgba = [30u8, 120, 210, 255].repeat(64);
        let file = render::dds_encode::encode_dxt1(8, 8, &rgba);
        let mut texture = decode_dds_bytes("flat", &file).unwrap();
        assert!(texture.rgba.is_empty());
        let compressed = texture.compressed.clone().expect("kept as blocks");
        assert_eq!(compressed.mips.len(), 1);
        let image = dds::parse(&file).unwrap();
        assert_eq!(texture.pixels().as_ref(), image.to_rgba8(0).as_slice());
        texture.release();
        assert!(texture.compressed.is_none());
        assert!(texture.pixels().is_empty());
    }

    #[test]
    fn semantics_pick_blend_and_cutout() {
        assert_eq!(blend_of("Blend"), (Surface::Translucent, false));
        assert_eq!(blend_of("VolTexBlend"), (Surface::Translucent, false));
        assert_eq!(blend_of("VolTexAddv"), (Surface::Additive, false));
        // The DBA semantics take their state from the name's first word: additive, and blended
        assert_eq!(blend_of("Additive_DBA"), (Surface::Additive, false));
        assert_eq!(
            blend_of("Additive_ContactSheet_DBA"),
            (Surface::Additive, false)
        );
        assert_eq!(blend_of("Blend_DBA"), (Surface::Translucent, false));
        assert_eq!(blend_of("LOD1Punch"), (Surface::Opaque, true));
        assert_eq!(blend_of("Eyelash"), (Surface::Opaque, true));
        assert_eq!(blend_of("Default"), (Surface::Opaque, false));
        // A creature's alpha surface (a dragon's wing) is cut out, not blended.
        assert_eq!(blend_of("AlphaNoTint"), (Surface::Opaque, true));
        assert_eq!(blend_of("AlphaLerpedTint"), (Surface::Opaque, true));
        // A cut-out canopy is alpha-tested even though its semantic says additive.
        assert_eq!(
            blend_of("AddvPunchthroughMultiplyTint2S"),
            (Surface::Opaque, true)
        );
    }

    #[test]
    fn type_ids_match_extensions() {
        for (id, ext) in [
            (DDS, "dds"),
            (MAO, "mao"),
            (MMH, "mmh"),
            (MSH, "msh"),
            (ARL, "arl"),
            (RML, "rml"),
        ] {
            assert_eq!(filetype::from_extension(ext), Some(id), "{ext}");
        }
    }

    #[test]
    fn extensions_are_stripped() {
        assert_eq!(base_name("h_togwarena_0.dds"), "h_togwarena_0");
        assert_eq!(base_name("Face.MAO"), "Face");
        assert_eq!(base_name("arena_0_ll.msh"), "arena_0_ll");
        // Only known extensions are removed.
        assert_eq!(base_name("plc.chest_01"), "plc.chest_01");
        assert_eq!(base_name("plain"), "plain");
    }

    /// Names held in memory, as an archive layer of the resource manager (type ids only).
    struct Names(Vec<(String, u16)>);

    impl aurora::resman::ArchiveSource for Names {
        fn entries(&self) -> Vec<aurora::resman::ArchiveEntry> {
            self.0
                .iter()
                .enumerate()
                .map(|(index, (name, ty))| aurora::resman::ArchiveEntry {
                    name: Some(name.clone()),
                    type_id: *ty,
                    hash: None,
                    index,
                })
                .collect()
        }

        fn read(&self, _index: usize) -> aurora::Result<Vec<u8>> {
            Ok(Vec::new())
        }
    }

    /// The LOD fallback: the name itself, then `<name>_0`, then the lowest digit that exists.
    #[test]
    fn model_variant_takes_the_most_detailed_lod() {
        let mmh = filetype::from_extension("mmh").unwrap();
        let names = [
            "cn_eye_hlkb_2",
            "cn_eye_hlkb_3",
            "prp_a_1",
            "prp_a_0",
            "prp_b",
            "prp_b_0",
        ];
        let mut rm = aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64);
        let entries = names.iter().map(|n| (n.to_string(), mmh)).collect();
        rm.add_archive(std::sync::Arc::new(Names(entries)), 0);
        assert_eq!(
            model_variant(&rm, "cn_eye_hlkb").as_deref(),
            Some("cn_eye_hlkb_2")
        );
        assert_eq!(model_variant(&rm, "prp_a").as_deref(), Some("prp_a_0"));
        assert_eq!(model_variant(&rm, "prp_b").as_deref(), Some("prp_b"));
        assert_eq!(model_variant(&rm, "prp_missing"), None);
    }

    #[test]
    fn triangles_with_bad_indices_are_dropped() {
        let indices = [0, 1, 2, 2, 1, 9, 1, 2, 0, 7];
        assert_eq!(valid_triangles(&indices, 3), vec![0, 1, 2, 1, 2, 0]);
        assert!(valid_triangles(&[0, 1], 3).is_empty());
    }

    #[test]
    fn par_map_keeps_input_order() {
        let items: Vec<u32> = (0..1000).collect();
        let doubled = par_map(&items, |x| x * 2);
        assert!(doubled.iter().enumerate().all(|(i, &v)| v == 2 * i as u32));
        assert!(par_map(&Vec::<u32>::new(), |x| *x).is_empty());
    }

    #[test]
    fn sky_material_falls_back_to_its_background() {
        let mut data = MaterialData::default();
        data.textures.insert("SkyBackground".into(), "sky".into());
        data.textures.insert("PerlinNoise".into(), "noise".into());
        assert_eq!(diffuse_slot(&data).as_deref(), Some("sky"));

        // Without the sky slot, the first slot that is not a normal, relief, specular, mask or
        // lightmap texture is taken.
        data.textures.remove("SkyBackground");
        data.textures
            .insert("mml_tNormalMap".into(), "normal".into());
        assert_eq!(diffuse_slot(&data).as_deref(), Some("noise"));
    }

    #[test]
    fn diffuse_fallback_order() {
        let mut data = MaterialData::default();
        data.textures.insert("LowLodMap".into(), "low".into());
        assert_eq!(diffuse_slot(&data).as_deref(), Some("low"));
        data.textures
            .insert("mml_tPackedTexture".into(), "packed".into());
        assert_eq!(diffuse_slot(&data).as_deref(), Some("packed"));
        data.textures.insert("mml_tDiffuse".into(), String::new());
        assert_eq!(diffuse_slot(&data).as_deref(), Some("packed"));
        data.textures
            .insert("mml_tDiffuse".into(), "diffuse".into());
        assert_eq!(diffuse_slot(&data).as_deref(), Some("diffuse"));
        assert_eq!(diffuse_slot(&MaterialData::default()), None);
    }

    #[test]
    fn vertices_tolerate_missing_attributes() {
        let v = Vertices {
            positions: vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]],
            normals: vec![[0.0, 0.0, 1.0]],
            uv0: vec![[0.5, 0.25]],
            ..Vertices::default()
        };
        let out = vertices_of(&v);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].normal, [0.0, 0.0, 1.0]);
        assert_eq!(out[1].normal, [0.0; 3]);
        assert_eq!(out[1].uv0, [0.0; 2]);
        assert_eq!(out[0].uv0, [0.5, 0.25]);
    }

    #[test]
    fn influences_go_through_the_mesh_table() {
        let v = Vertices {
            bone_indices: vec![[0.0, 1.0, 2.0, 0.0]],
            bone_weights: vec![[0.5, 0.25, 0.25, 0.0]],
            ..Vertices::default()
        };
        // Local 0 is skin bone 5 and local 1 is skin bone 7. Local 2 is bone 9, outside a palette
        // of 8, so its weight is dropped and the rest are renormalized.
        let (influences, dropped) = influences_of(&v, &[5, 7, 9], 8);
        assert_eq!(dropped, 1);
        assert_eq!(influences[0].joints[..2], [5, 7]);
        assert!((influences[0].weights[0] - 2.0 / 3.0).abs() < 1e-6);
        assert!((influences[0].weights[1] - 1.0 / 3.0).abs() < 1e-6);

        // Without a table the index is the skin bone.
        let (direct, dropped) = influences_of(&v, &[], 8);
        assert_eq!(dropped, 0);
        assert_eq!(direct[0].joints[..3], [0, 1, 2]);
        assert!((direct[0].weights.iter().sum::<f32>() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_stored_binormal_sets_the_tangent_handedness() {
        // cross(z, x) is +y: a binormal of -y is the mirrored frame, a binormal of +y the plain one
        let mut v = Vertices {
            normals: vec![[0.0, 0.0, 1.0]],
            tangents: vec![[1.0, 0.0, 0.0, 1.0]],
            binormals: vec![[0.0, -1.0, 0.0, 1.0]],
            ..Vertices::default()
        };
        assert_eq!(tangent_of(&v, 0), [1.0, 0.0, 0.0, -1.0]);
        v.binormals = vec![[0.0, 1.0, 0.0, 1.0]];
        assert_eq!(tangent_of(&v, 0), [1.0, 0.0, 0.0, 1.0]);
        v.binormals.clear();
        assert_eq!(tangent_of(&v, 0), [1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn installed_hair_and_beard_retain_packed_textures_and_authored_mips() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let mut loader = Loader::new(&rm);
        for name in [
            "pn_har_all_l2",
            "pn_har_all_l3",
            "pm_brd_all_l2",
            "pm_brd_all_l3",
        ] {
            let material = loader.material(name);
            assert_eq!(material.surface, Surface::HairLod, "{name}");
            assert!(
                !material.cutout,
                "{name} uses Character.sta without alpha test"
            );
        }
        let fallback = loader.material("uh_ulm_basa");
        assert_eq!(fallback.surface, Surface::Hair);
        assert_eq!(fallback.diffuse.as_deref(), Some("Default_Missing"));
        assert_eq!(fallback.specular_map.as_deref(), Some("Default_Missing"));
        assert_eq!(fallback.normal_map.as_deref(), Some("Default_Missing"));
        assert_eq!(fallback.water_params[0], [1.0, 200.0, 30.0, 10.0]);
        assert!(loader.texture("Default_Missing").is_some());
        for name in ["pm_brd_all", "pn_har_all", "uh_har_h01a"] {
            let material = loader.material(name);
            assert_eq!(material.surface, Surface::Hair, "{name}");
            if name == "pn_har_all" {
                assert_eq!(material.water_params[0], [0.01, 60.0, 62.0, 7.32]);
                assert_eq!(material.specular_map.as_deref(), Some("uh_har_0d.dds"));
                assert_eq!(material.normal_map.as_deref(), Some("uh_har_0t.dds"));
            }
            let texture = material.diffuse.unwrap();
            let source = loader.texture(&texture).unwrap();
            let hair = loader.hair_texture(&texture).unwrap();
            assert_eq!(loader.hair_texture(&texture), Some(hair));
            assert_eq!(source, hair, "hair samples the source DDS directly");
            let image = dds::parse(&rm.get(base_name(&texture), DDS).unwrap()).unwrap();
            let levels = loader
                .texture_mips
                .get(&hair)
                .expect("authored uncompressed mipmaps");
            assert_eq!(levels.len(), image.mip_count - 1);
            for (i, pixels) in levels.iter().enumerate() {
                assert_eq!(*pixels, image.to_rgba8(i + 1), "{name}, mip {}", i + 1);
            }
        }
    }

    /// Real data (survey, prints): the material names of the draws of a room, and whether each is
    /// lightmapped. Used to find which room MAOs name a normal map (see NOTES).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn area_colour_curves_follow_authored_area_ids() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let tavern = area_colour_curve(&rm, "den220ar_noble_tavern").unwrap();
        let market = area_colour_curve(&rm, "den200ar_market").unwrap();
        assert_eq!(
            tavern[127],
            [188.0 / 255.0, 176.0 / 255.0, 188.0 / 255.0, 1.0]
        );
        assert_ne!(&*tavern, &*market);
        assert!(area_colour_curve(&rm, "no_such_area").is_none());
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_area_takes_the_bloom_its_arl_lists_on_real_data() {
        use aurora::dao::index_dao;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        // The werewolves' lair: da_bloom with the blur widened to 3; Ostagar's tower: its own values.
        let lair = lighting_for(&rm, Some("brc203d"))
            .bloom
            .expect("the lair lists da_bloom");
        assert_eq!(
            (
                lair.brightness,
                lair.contrast,
                lair.glow_intensity,
                lair.h_blur_width,
                lair.v_blur_width
            ),
            (0.5, 0.5, 0.25, 3.0, 3.0)
        );
        let tower = lighting_for(&rm, Some("ost001d"))
            .bloom
            .expect("the tower lists da_bloom");
        assert_eq!(
            (tower.brightness, tower.contrast, tower.glow_intensity),
            (0.0, 4.0, 0.1)
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn lightmapped_rooms_bind_their_authored_specular_masks() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("set DAO_PATH"));
        let rm = aurora::dao::index_dao(&game).unwrap();
        for area in ["den020d", "brc203d"] {
            let mut loader = Loader::new(&rm);
            loader.specular_enabled = true;
            loader.room_specular_enabled = true;
            let scene = load_room_scene_with_loader(loader, area).unwrap();
            let cubes = scene.probes.iter().filter(|p| p.cube.is_some()).count();
            eprintln!("{area}: {} probes, {cubes} cube maps", scene.probes.len());
            assert!(
                cubes > 0,
                "{area} must exercise the room reflection resource"
            );
            let mut reference = Loader::new(&rm);
            let mut checked = 0;
            let mut coloured = 0;
            let mut inspected = std::collections::HashMap::new();
            let mut materials = std::collections::HashMap::new();
            for draw in scene
                .draws
                .iter()
                .filter(|d| d.lightmap.is_some() && !d.terrain && d.surface != Surface::Water)
            {
                let material = reference.material(&draw.material);
                let data = materials.entry(draw.material.clone()).or_insert_with(|| {
                    rm.get(base_name(&draw.material), MAO)
                        .ok()
                        .and_then(|bytes| MaterialData::parse(&bytes).ok())
                });
                if let Some(data) = data
                    .as_ref()
                    .filter(|d| d.material.eq_ignore_ascii_case("Static.mat"))
                {
                    let expected_name = data
                        .textures
                        .get("mml_tSpecularMask")
                        .filter(|s| !s.is_empty())
                        .map(String::as_str)
                        .unwrap_or("Default_SpecularMask");
                    assert_eq!(material.specular_map.as_deref(), Some(expected_name));
                    assert_eq!(
                        draw.falloff,
                        data.vectors
                            .get("mml_vFalloffParams")
                            .copied()
                            .unwrap_or([0.0, 0.0, 1.5, 1.5])
                    );
                    assert_eq!(
                        draw.reflection[1],
                        data.floats
                            .get("mml_fSpecularReflectionMult")
                            .copied()
                            .unwrap_or(1.0)
                    );
                }
                let expected = material
                    .specular_map
                    .as_deref()
                    .and_then(|name| reference.texture(name));
                if let Some(expected) = expected {
                    let actual = draw
                        .specular
                        .expect("a resolvable authored mask must be bound");
                    let expected = &reference.textures[expected];
                    let actual = &scene.textures[actual];
                    assert_eq!(actual.name, expected.name, "{area}: {}", draw.material);
                    checked += 1;
                    let nonzero = *inspected.entry(draw.specular.unwrap()).or_insert_with(|| {
                        assert_eq!(
                            actual.pixels(),
                            expected.pixels(),
                            "{area}: {}",
                            draw.material
                        );
                        actual
                            .pixels()
                            .chunks_exact(4)
                            .any(|p| p[..3].iter().any(|&v| v != 0))
                    });
                    coloured += usize::from(nonzero);
                } else {
                    assert!(
                        draw.specular.is_none(),
                        "{area}: {} has no resolvable mask",
                        draw.material
                    );
                }
            }
            eprintln!(
                "{area}: {checked} room masks including defaults, {coloured} with nonzero RGB"
            );
            assert!(
                checked > 0 && coloured > 0,
                "{area} must exercise real room masks"
            );
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn room_specular_diagnostic_disables_room_masks() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("set DAO_PATH"));
        let rm = aurora::dao::index_dao(&game).unwrap();
        let load = |enabled| {
            let mut loader = Loader::new(&rm);
            loader.specular_enabled = true;
            loader.room_specular_enabled = enabled;
            load_room_scene_with_loader(loader, "den020d").unwrap()
        };
        let enabled = load(true);
        let disabled = load(false);
        assert_eq!(enabled.draws.len(), disabled.draws.len());
        let mut rooms_with_masks = 0;
        for (on, off) in enabled.draws.iter().zip(&disabled.draws) {
            if on.lightmap.is_some() && !on.terrain && on.surface != Surface::Water {
                rooms_with_masks += usize::from(on.specular.is_some());
                assert!(off.specular.is_none());
            } else {
                let on_name = on.specular.map(|i| &enabled.textures[i].name);
                let off_name = off.specular.map(|i| &disabled.textures[i].name);
                assert_eq!(on_name, off_name, "{}", on.material);
            }
        }
        assert!(rooms_with_masks > 0);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn room_materials_on_real_data() {
        use aurora::dao::index_dao;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let resref =
            std::env::var("DAO_ROOM").unwrap_or_else(|_| "arl100ar_redcliffe_village".into());
        // A survey prints and checks nothing, so a room the install does not have is a skip with a note, not a failure
        // (the default `arl100ar_redcliffe_village` is not a resref of this install: DA:O resrefs are 16 characters).
        let Ok(scene) = load_room_scene(&rm, &resref) else {
            eprintln!("skipped: {resref} does not load from this install (set DAO_ROOM to a room that does)");
            return;
        };
        let mut seen = std::collections::BTreeMap::new();
        for draw in &scene.draws {
            seen.entry(draw.material.clone())
                .and_modify(|lit: &mut (usize, usize)| {
                    lit.0 += 1;
                    lit.1 += usize::from(draw.lightmap.is_some());
                })
                .or_insert((1, usize::from(draw.lightmap.is_some())));
        }
        for (name, (draws, lightmapped)) in &seen {
            eprintln!("MAT {name}: {draws} draws, {lightmapped} lightmapped");
        }
    }

    /// Real data: the tangent frame of a normal-mapped model against its UVs. Per triangle, the
    /// texture's U and V directions are the position derivatives (dP/du, dP/dv). The tangent should
    /// follow +U. The shader's binormal `cross(n, t) * w` is the mesh's stored binormal (see
    /// `tangent_of`), and its share along -V is printed: it is about 0 on the armour (the stored
    /// binormal is +dP/dv, and the sign is per vertex). The test checks nothing; the numbers are the
    /// evidence (see NOTES).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn tangent_frame_against_the_uvs_on_real_data() {
        use aurora::dao::index_dao;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let resref = std::env::var("DAO_MODEL").unwrap_or_else(|_| "cn_bdy_drga".into());
        // The same survey rule: NOTES names `df_arm_hvyb_0` for this check; `cn_bdy_drga` has no MMH in this install.
        let Ok(scene) = load_scene(&rm, &resref) else {
            eprintln!("skipped: {resref} does not load from this install (set DAO_MODEL to a model that does)");
            return;
        };
        let (mut mapped, mut along_u, mut b_minus_v, mut triangles) =
            (0usize, 0usize, 0usize, 0usize);
        let (mut w_plus, mut geo_plus) = (0usize, 0usize);
        for draw in scene.draws.iter().filter(|d| d.normal.is_some()) {
            mapped += 1;
            for tri in draw.indices.as_chunks::<3>().0 {
                let v = [0, 1, 2].map(|k| draw.vertices[tri[k] as usize]);
                let e1 = Vec3::from(v[1].position) - Vec3::from(v[0].position);
                let e2 = Vec3::from(v[2].position) - Vec3::from(v[0].position);
                let (du1, dv1) = (v[1].uv0[0] - v[0].uv0[0], v[1].uv0[1] - v[0].uv0[1]);
                let (du2, dv2) = (v[2].uv0[0] - v[0].uv0[0], v[2].uv0[1] - v[0].uv0[1]);
                let det = du1 * dv2 - du2 * dv1;
                if det.abs() < 1e-9 {
                    continue;
                }
                let dpdu = (e1 * dv2 - e2 * dv1) / det;
                let dpdv = (e2 * du1 - e1 * du2) / det;
                if v.iter().any(|w| w.tangent == [0.0; 4]) {
                    continue;
                }
                triangles += 1;
                for w in &v {
                    let t = w.tangent;
                    let n = Vec3::from(w.normal).normalize_or_zero();
                    let tangent = Vec3::new(t[0], t[1], t[2]);
                    let binormal = n.cross(tangent) * t[3].signum();
                    if tangent.dot(dpdu) > 0.0 {
                        along_u += 1;
                    }
                    if binormal.dot(dpdv) < 0.0 {
                        b_minus_v += 1;
                    }
                    if t[3] > 0.0 {
                        w_plus += 1;
                    }
                    if n.cross(tangent).dot(dpdv) > 0.0 {
                        geo_plus += 1;
                    }
                }
            }
        }
        eprintln!(
            "{resref}: {mapped} normal-mapped draws, {triangles} triangles, their vertices: tangent along +U {:.1}%, binormal along -V {:.1}%, stored w > 0 {:.1}%, geometric cross(n,t).dP/dv > 0 {:.1}%",
            100.0 * along_u as f64 / (3 * triangles).max(1) as f64,
            100.0 * b_minus_v as f64 / (3 * triangles).max(1) as f64,
            100.0 * w_plus as f64 / (3 * triangles).max(1) as f64,
            100.0 * geo_plus as f64 / (3 * triangles).max(1) as f64,
        );
    }

    /// Real data: a door (no bones) is posed by the node transforms of its ani. Its mesh moves
    /// between the closed and the open ani, and at the bind pose it stays where the MSH put it.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_same_dwarf_mesh_and_idle_keep_each_placements_animation_scale() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let rm = aurora::dao::index_dao(&dir).unwrap();
        let clip = Arc::new(load_anim(&rm, "mh_m.p.ani").unwrap());
        let scales = [[0.73; 3], [1.0; 3], [0.73; 3]];
        let mut builder = SceneBuilder::new(&rm);
        for scale in scales {
            builder.model_with_animation_scale(
                "df_arm_lgtd_0",
                Mat4::IDENTITY,
                Some(clip.clone()),
                scale,
            );
        }
        let built = builder.build().unwrap();
        let poses: Vec<_> = built
            .placed
            .iter()
            .map(|p| &built.scene.poses[p.pose.unwrap()].animation)
            .collect();
        for (i, animation) in poses.iter().enumerate() {
            assert_eq!(animation.skeleton.animation_scale, scales[i]);
            let draw = built.placed[i].draws.clone().next().unwrap();
            assert_eq!(
                built.scene.draws[draw].transform,
                built.scene.draws[0].transform
            );
        }
        assert!(Arc::ptr_eq(poses[0], poses[2]));
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn door_is_posed_by_its_nodes_on_real_data() {
        use aurora::dao::index_dao;
        use render::anim_dragonage::Skeleton;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let closed = Arc::new(load_anim(&rm, "ip_door.closed.ani").expect("closed ani"));
        let open = Arc::new(load_anim(&rm, "ip_door.open.ani").expect("open ani"));

        let mut builder = SceneBuilder::new(&rm);
        let index = builder.model("plc_lrgferdrb_01_0", Mat4::IDENTITY, Some(closed.clone()));
        let built = builder.build().expect("the door builds");
        let placed = built.placed[index].clone();
        let pose = placed.pose.expect("the door is posed by its nodes");
        let scene = &built.scene;
        let draws = &scene.draws[placed.draws.clone()];
        assert!(!draws.is_empty());
        assert!(draws.iter().all(|d| d.influences.is_some()));

        // The skeleton is one bone per node, and the bind pose of each bone is the identity
        let animation = &scene.poses[pose].animation;
        let skeleton: &Skeleton = &animation.skeleton;
        assert!(skeleton.bone_count() >= 2);
        let bind = scene.pose_palette(0.0);
        let base = scene.poses[pose].base;
        let closed_palette = &bind[base..base + skeleton.bone_count()];
        // The door's node moves under the open ani: a bone of its palette leaves the identity
        let open_palette = Animation::new(skeleton.clone(), (*open).clone()).palette(0.0);
        let moved = closed_palette
            .iter()
            .zip(&open_palette)
            .filter(|(a, b)| (**a - **b).to_cols_array().iter().any(|d| d.abs() > 1e-3))
            .count();
        assert!(moved >= 1, "the open ani moves no node of the door");
    }
}

#[cfg(test)]
mod local_light_source_survey {
    use super::*;

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn tavern_candle_positions_and_authored_lights() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("set DAO_PATH"));
        let rm = aurora::dao::index_dao(&game).unwrap();
        let mut loader = Loader::new(&rm);
        let mut lights = Vec::new();
        let mut flames = Vec::new();
        for layout in room_layouts(&rm, "den020d") {
            let rml = RoomModels::parse(&rm.get(&layout, RML).unwrap()).unwrap();
            let room =
                Mat4::from_rotation_translation(quat(rml.orientation), Vec3::from(rml.position));
            for model in &rml.models {
                let data = loader.read_model(&model.resref, &model.lightmaps).unwrap();
                let scale = if model.scale == 0.0 { 1.0 } else { model.scale };
                let base = room
                    * node_local(model.position, model.orientation)
                    * Mat4::from_scale(Vec3::splat(scale));
                for (world, node) in placed_nodes(&data.roots, base) {
                    let position = world.transform_point3(Vec3::ZERO);
                    if let Some(light) = &node.light {
                        assert!(
                            !model
                                .resref
                                .to_ascii_lowercase()
                                .starts_with("fxe_fire_cnd_p"),
                            "the surveyed candle effect unexpectedly gained a point light"
                        );
                        lights.push((node.name.clone(), position, light.clone()));
                    }
                    if model
                        .resref
                        .to_ascii_lowercase()
                        .starts_with("fxe_fire_cnd_p")
                        && node.emitter.is_some()
                    {
                        flames.push((node.name.clone(), position));
                    }
                }
            }
        }
        assert!(!flames.is_empty());
        for (name, pos) in flames.iter().filter(|(name, _)| name == "Flame01") {
            let mut nearest: Vec<_> = lights
                .iter()
                .filter(|(_, _, l)| l.affect_domain != 1)
                .map(|(n, p, l)| (pos.distance(*p), n, p, l.radius))
                .collect();
            nearest.sort_by(|a, b| a.0.total_cmp(&b.0));
            eprintln!(
                "flame {name} {pos:?}: nearest {:?}",
                &nearest[..nearest.len().min(3)]
            );
        }
        let (_, fixture, light) = lights
            .iter()
            .find(|(n, _, _)| n.eq_ignore_ascii_case("candlebra_4"))
            .unwrap();
        assert_eq!(light.affect_domain, 2);
        assert!(light.is_static);
        assert_eq!(light.radius, 2.0);
        assert_eq!(
            flames
                .iter()
                .filter(|(n, p)| n == "Flame01" && p.distance(*fixture) < 0.25)
                .count(),
            3
        );
        // List nearby front-facing room vertices and materials to guide a direct-light
        // isolation capture; the renderer still selects lights per draw, not per vertex.
        let scene = load_room_scene(&rm, "den020d").unwrap();
        for (index, draw) in scene.draws.iter().enumerate() {
            let samples: Vec<_> = draw
                .vertices
                .iter()
                .filter_map(|v| {
                    let p = draw.transform.transform_point3(Vec3::from(v.position));
                    let n = draw
                        .transform
                        .transform_vector3(Vec3::from(v.normal))
                        .normalize_or_zero();
                    let to = *fixture - p;
                    (to.length() < light.radius && n.dot(to) > 0.0).then_some(p)
                })
                .collect();
            if !samples.is_empty() {
                eprintln!(
                    "receiver {index} material {} lightmap {:?} receive {} samples {} first {:?}",
                    draw.material,
                    draw.lightmap,
                    draw.receive_shadow,
                    samples.len(),
                    samples[0]
                );
            }
        }
        let unlit_cluster = Vec3::new(19.50479, 4.528045, 4.573188);
        assert!(flames
            .iter()
            .any(|(n, p)| n == "Flame01" && p.distance(unlit_cluster) < 0.01));
        assert!(lights
            .iter()
            .filter(|(_, _, l)| l.affect_domain != 1)
            .all(|(_, p, l)| p.distance(unlit_cluster) > l.radius));
    }
}
