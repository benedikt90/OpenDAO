//! SpeedTree instances: generated geometry (trunk, branches, leaf clumps or frond cards; see `tree_mesh`), and where
//! a model has none (a model with no composite map or level data) alpha-tested cards. Grass is a tuft of frond blades.
//!
//! The original's SpeedTree generator (`speedtreert.dll`) is not reimplemented, so the real geometry is our own
//! GUESSED generator reading the `.spt`'s levels and image rectangles. A model of the cards path, and any instance
//! beyond [`REAL_VERTEX_BUDGET`] of an area, uses
//! two crossed vertical quads, drawn on both sides, with the model's billboard sprite: one tree
//! image of the `*_Diffuse_Billboards` atlas that the `.spt` names. The sprites have their real
//! silhouettes and alpha, and the trunk. A model with no atlas gets a generated canopy or blade
//! pattern instead. The quads are sized from the sprite (its proportions give the width), and
//! the instance's scale and rotation are applied. Trees with generated geometry switch to their
//! cards with distance. The instance tint remains unimplemented.
//!
//! Cards fade out with their depth in front of the camera (a dither in `shader.wgsl`), so a
//! tree next to the camera does not fill the view.
//!
//! The cards of one tree model share a draw, with the instances baked into its vertices, and
//! the draws are chunked so that their 16-bit indices stay in range.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::Arc;

use aurora::resman::ResMan;
use glam::{Mat4, Vec3};
use render::speedtree::{SptFile, SPT_TYPE_ID};

use crate::assets::decode_texture;
use crate::scene::{Aabb, Draw, Surface, Texture, Vertex, WaterParams};
use crate::tree_mesh::{self, Mesh};

/// Fallback card heights before the instance scale. Billboard sprite proportions supply the width.
const TREE_HEIGHT: f32 = 50.0;
const BUSH_HEIGHT: f32 = 8.0;
/// Bounds on the authored base size used by the approximate generator.
const TREE_SIZE_MIN: f32 = 10.0;
const TREE_SIZE_MAX: f32 = 80.0;
const GRASS_HEIGHT: f32 = 1.8;

/// Instances per draw. Eight vertices each, so 4000 instances use 32000 of the 65535 indices.
const INSTANCES_PER_DRAW: usize = 4000;

/// Sprites: alpha pixels closer than this many texels are one sprite, and a sprite is at least
/// this many texels on a side. An alpha region of fewer than `SPECK_MIN` texels is ignored.
const SPRITE_GAP: usize = 2;
const SPRITE_MIN: usize = 16;
const SPECK_MIN: usize = 16;

/// What a tree model is, from its name. The names are `<area>_tre_...`, `_bsh_`, `_gra_`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Tree,
    Bush,
    Grass,
}

impl Kind {
    pub fn of(name: &str) -> Kind {
        let name = name.to_ascii_lowercase();
        if name.contains("_gra_") {
            Kind::Grass
        } else if name.contains("_bsh_") {
            Kind::Bush
        } else {
            Kind::Tree
        }
    }

    /// Card height and width before the instance scale, for a generated texture. A sprite's
    /// width comes from its own proportions instead.
    fn size(self) -> (f32, f32) {
        match self {
            Kind::Tree => (TREE_HEIGHT, TREE_HEIGHT * 0.75),
            Kind::Bush => (BUSH_HEIGHT, BUSH_HEIGHT),
            Kind::Grass => (GRASS_HEIGHT, GRASS_HEIGHT * 0.9),
        }
    }

    /// Card height before the instance scale.
    fn height(self) -> f32 {
        self.size().0
    }
}

/// The texture and the picture of a model's cards: a rectangle of the texture, in uv units
/// (`[u0, v0, u1, v1]`, with v 0 at the top), and the card's size in metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Card {
    pub texture: usize,
    pub uv: [f32; 4],
    pub height: f32,
    pub width: f32,
}

/// A billboard of an atlas: its rectangle in uv units, and its width over its height in texels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sprite {
    pub uv: [f32; 4],
    pub aspect: f32,
    /// How yellow-green the sprite is, 0 to 255: its opaque texels' mean of (red + green) / 2 minus blue. The oaks'
    /// billboards are yellow-green, the conifers' dark; see [`Sprite::leafy`].
    pub warmth: f32,
}

/// The transform and the authored draw-distance class of one placed model.
#[derive(Clone, Copy)]
pub(crate) struct PlacedTree {
    pub tree: u32,
    pub transform: Mat4,
    pub draw_distance: u32,
    pub wind_exposed: bool,
}

/// The game's world-space distances (metres) before squaring for comparison.
/// 0x52e360 supplies the scaled bounding-box half diagonal and 0x52e260 sets the range.
pub(crate) fn lod_distances(radius: f32, draw_distance: u32) -> [f32; 2] {
    let [near, far] = match draw_distance {
        1 => [1.5, 1.5],
        2 => [2.0, 2.0],
        3 => [0.001, 0.004],
        _ => [1.0, 1.0],
    };
    let t = (radius.clamp(2.0, 30.0) - 2.0) / 28.0;
    [(15.0 + 5.0 * t) * near, (35.0 + 85.0 * t) * far]
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct TreeLod {
    position: Vec3,
    far_squared: f32,
}

/// A batched tree mesh or billboard has one contiguous index span per instance.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TreeDrawLod {
    instances: Arc<[TreeLod]>,
    stride: u32,
    billboard: bool,
}

impl TreeDrawLod {
    pub(crate) fn canopy_positions(&self) -> impl Iterator<Item = Vec3> + '_ {
        // Distant billboards have one entry per tree, regardless of the near mesh's parts.
        self.instances
            .iter()
            .filter(|_| self.billboard)
            .map(|tree| tree.position)
    }

    pub(crate) fn runs(&self, camera: Vec3) -> impl Iterator<Item = Range<u32>> + '_ {
        let mut instances = self.instances.iter().enumerate().peekable();
        let visible = move |lod: &TreeLod| {
            let near = camera.distance_squared(lod.position) < lod.far_squared;
            near != self.billboard
        };
        std::iter::from_fn(move || {
            let (first, _) = instances.find(|&(_, lod)| visible(lod))?;
            let mut end = first + 1;
            while instances.next_if(|&(_, lod)| visible(lod)).is_some() {
                end += 1;
            }
            Some(first as u32 * self.stride..end as u32 * self.stride)
        })
    }
}

/// The warmth above which a billboard is a broadleaf tree's. GUESSED from the Brecilian atlas, whose oaks sit well above
/// it and conifers well below.
const LEAFY_WARMTH: f32 = 35.0;

impl Sprite {
    /// Whether the sprite is a broadleaf tree (yellow-green) rather than a conifer.
    pub fn leafy(&self) -> bool {
        self.warmth > LEAFY_WARMTH
    }
}

/// Draws the instances `(tree index, transform)` as cards. `names` is the area's tree list, which
/// the index refers to. Each model's cards come from its billboard atlas, found through `rm`, or
/// else from a generated texture. `add_texture` adds a texture to the scene and returns its
/// index. Returns the draws and the number of instances whose index is not in `names`.
pub(crate) fn tree_draws(
    rm: &ResMan,
    instances: &[PlacedTree],
    names: &[String],
    add_texture: &mut dyn FnMut(Texture) -> usize,
) -> (Vec<(Draw, Option<TreeDrawLod>)>, usize) {
    // Models with real geometry (see `tree_mesh`) are drawn as that, up to a vertex budget; the rest as cards.
    let mut real_cache: HashMap<String, Option<RealTree>> = HashMap::new();
    let mut textures = RealTextures::default();
    let mut real_instances: BTreeMap<u32, Vec<PlacedTree>> = BTreeMap::new();
    let mut card_instances: Vec<(u32, Mat4, bool)> = Vec::new();
    let mut budget = REAL_VERTEX_BUDGET;
    for &instance in instances {
        let PlacedTree {
            tree, transform, ..
        } = instance;
        let Some(name) = names.get(tree as usize) else {
            card_instances.push((tree, transform, instance.wind_exposed));
            continue;
        };
        let real = real_cache
            .entry(name.clone())
            .or_insert_with(|| build_real(rm, name, &mut textures, add_texture));
        match real {
            Some(real) if real.vertices <= budget => {
                budget -= real.vertices;
                real_instances.entry(tree).or_default().push(instance);
            }
            _ => card_instances.push((tree, transform, instance.wind_exposed)),
        }
    }
    let mut draws = Vec::new();
    for (tree, instances) in &mut real_instances {
        let name = &names[*tree as usize];
        if let Some(Some(real)) = real_cache.get(name) {
            // Neighbours tend to use the same LOD, which makes the selected spans contiguous.
            instances.sort_by_key(|t| {
                let p = t.transform.w_axis;
                ((p.x / 16.0).floor() as i32, (p.y / 16.0).floor() as i32)
            });
            let chunk_size = INSTANCES_PER_DRAW.min((MAX_DRAW_VERTICES / real.vertices).max(1));
            // Billboards are added after their atlas has been found below.
            for chunk in instances.chunks(chunk_size) {
                let transforms: Vec<_> = chunk.iter().map(|tree| (tree.transform, tree.wind_exposed)).collect();
                let lods: Arc<[_]> = chunk.iter().map(|tree| real.instance_lod(tree)).collect();
                for (texture, cutout, mesh) in real.parts() {
                    let draw = mesh_draw(name, texture, cutout, mesh, &transforms);
                    let lod = TreeDrawLod {
                        instances: Arc::clone(&lods),
                        stride: mesh.indices.len() as u32,
                        billboard: false,
                    };
                    draws.push((draw, Some(lod)));
                }
            }
        }
    }
    let instances = &card_instances[..];

    let mut atlases: HashMap<String, Option<Atlas>> = HashMap::new();
    let mut generated: HashMap<Kind, usize> = HashMap::new();
    let mut card_of = |name: &str, kind: Kind| -> Card {
        let info = tree_info(rm, name);
        // The model's own height (see `SptFile::size`) for a tree; the kind's constant for the rest
        let height = match (kind, info.as_ref().and_then(|(_, spt)| spt.size)) {
            (Kind::Tree, Some(size)) => size.clamp(TREE_SIZE_MIN, TREE_SIZE_MAX),
            _ => kind.height(),
        };
        if let Some((stem, spt)) = info {
            let atlas = atlases
                .entry(stem.clone())
                .or_insert_with(|| load_atlas(rm, &stem, add_texture));
            if let Some(atlas) = atlas {
                // The model stores its own rectangle in the named billboard atlas. V in
                // SPT is bottom-up; textures in the renderer are top-down.
                if let Some(&[u0, v0, u1, v1]) = spt.billboard_rects.first() {
                    if 0.0 <= u0 && u0 < u1 && u1 <= 1.0 && 0.0 <= v0 && v0 < v1 && v1 <= 1.0 {
                        return Card {
                            texture: atlas.texture,
                            uv: [u0, 1.0 - v1, u1, 1.0 - v0],
                            height,
                            width: height * (u1 - u0) * atlas.width as f32
                                / ((v1 - v0) * atlas.height as f32),
                        };
                    }
                }
                // Prefer a yellow-green broadleaf sprite or a dark conifer sprite. The atlas
                // holds multiple trees; species matching within each class remains approximate.
                let wanted =
                    |s: &&Sprite| (!spt.leaves && !spt.fronds) || s.leafy() != spt.conifer();
                let of_class: Vec<&Sprite> = atlas.sprites.iter().filter(wanted).collect();
                let pool: Vec<&Sprite> = if of_class.is_empty() {
                    atlas.sprites.iter().collect()
                } else {
                    of_class
                };
                let sprite = *pool[hash(name) as usize % pool.len()];
                return Card {
                    texture: atlas.texture,
                    uv: sprite.uv,
                    height,
                    width: height * sprite.aspect,
                };
            }
        }
        let texture = *generated
            .entry(kind)
            .or_insert_with(|| add_texture(foliage_texture(kind)));
        let (height, width) = kind.size();
        Card {
            texture,
            uv: [0.0, 0.0, 1.0, 1.0],
            height,
            width,
        }
    };
    for (index, instances) in &real_instances {
        let name = &names[*index as usize];
        let kind = Kind::of(name);
        if kind != Kind::Tree {
            continue;
        }
        let Some(Some(real)) = real_cache.get(name) else {
            continue;
        };
        // Low ground fronds can share the tree model naming convention.
        if real.bark.is_none() {
            continue;
        }
        let mut card = card_of(name, kind);
        let aspect = card.width / card.height;
        card.height = (real.bounds.max.z - real.bounds.min.z).max(f32::EPSILON);
        card.width = card.height * aspect;
        for chunk in instances.chunks(INSTANCES_PER_DRAW) {
            let transforms: Vec<_> = chunk.iter().map(|tree| (tree.transform, tree.wind_exposed)).collect();
            let lods = chunk.iter().map(|tree| real.instance_lod(tree)).collect();
            let mut draw = card_draw(name, card, &transforms);
            // The existing static shadow pass keeps the tree geometry as its caster.
            draw.cast_shadow = false;
            draws.push((
                draw,
                Some(TreeDrawLod {
                    instances: lods,
                    stride: 24,
                    billboard: true,
                }),
            ));
        }
    }
    let (card_draws, unknown) = tree_draws_with_exposure(instances.iter().copied(), names, &mut card_of);
    draws.extend(card_draws.into_iter().map(|draw| (draw, None)));
    (draws, unknown)
}

/// Use an exposed broadleaf stand as a source of loose leaves. One source per 12 m
/// cell keeps nearby trees from producing overlapping streams.
pub(crate) fn wind_leaf_sources(
    rm: &ResMan,
    instances: &[PlacedTree],
    names: &[String],
) -> Vec<Vec3> {
    let mut broadleaf = HashMap::new();
    let mut cells = std::collections::HashSet::new();
    let mut sources = Vec::new();
    for tree in instances.iter().filter(|t| t.wind_exposed) {
        let Some(name) = names.get(tree.tree as usize) else { continue };
        let deciduous = *broadleaf.entry(tree.tree).or_insert_with(|| {
            Kind::of(name) == Kind::Tree
                && rm.get(name, SPT_TYPE_ID).ok()
                    .and_then(|data| SptFile::parse(&data).ok())
                    .is_some_and(|spt| spt.leaves && !spt.conifer())
        });
        if !deciduous {
            continue;
        }
        let p = tree.transform.w_axis.truncate();
        let cell = ((p.x / 12.0).floor() as i32, (p.y / 12.0).floor() as i32);
        if cells.insert(cell) {
            sources.push(p + Vec3::Z * (2.8 * tree.transform.z_axis.truncate().length()).clamp(1.4, 4.5));
        }
    }
    sources
}

/// Vertices of real tree geometry in one area, before the remaining instances are drawn as cards instead. GUESSED:
/// about 5000 trees of 500 vertices, 140 MB of vertices.
const REAL_VERTEX_BUDGET: usize = 2_500_000;
/// Vertices per draw (16-bit indices).
const MAX_DRAW_VERTICES: usize = 65_000;

/// A tree model's generated geometry and the textures of its two meshes.
struct RealTree {
    bark: Option<(usize, Mesh)>,
    foliage: Option<(usize, Mesh)>,
    /// Vertices of one instance.
    vertices: usize,
    bounds: Aabb,
}

impl RealTree {
    fn instance_lod(&self, tree: &PlacedTree) -> TreeLod {
        let extent = (self.bounds.max - self.bounds.min) * 0.5;
        let scale = tree.transform.z_axis.truncate().length();
        let [_, far] = lod_distances(extent.length() * scale, tree.draw_distance);
        TreeLod {
            position: tree.transform.w_axis.truncate(),
            far_squared: far * far,
        }
    }

    /// The meshes with their texture and whether they are alpha-tested.
    fn parts(&self) -> impl Iterator<Item = (usize, bool, &Mesh)> {
        self.bark
            .iter()
            .map(|(t, m)| (*t, false, m))
            .chain(self.foliage.iter().map(|(t, m)| (*t, true, m)))
    }
}

/// The textures shared by the real trees of an area: composite maps and bark, by name, and the plain bark.
#[derive(Default)]
struct RealTextures {
    composites: HashMap<String, Option<(usize, u32, u32)>>,
    barks: HashMap<String, Option<usize>>,
    plain_bark: Option<usize>,
}

/// Base size for a tree, authored frond length for a fern, or a kind's fallback height.
fn model_height(kind: Kind, spt: &SptFile) -> f32 {
    match (kind, spt.size) {
        (Kind::Tree, Some(size)) => size.clamp(TREE_SIZE_MIN, TREE_SIZE_MAX),
        // Ferns are frond-only shrubs. Their level-one length is authored as a fraction
        // of the model size (e.g. 40 * 0.055..0.068 for the Brecilian fern), not the
        // fixed 8-unit fallback. Placement scale is applied later by mesh_draw.
        (Kind::Bush, Some(size)) if spt.textures.iter().any(|name| {
            let name = name.to_ascii_lowercase();
            name.contains("fr_") && name.contains("fern")
        }) && spt.fronds && !spt.leaves && spt.levels.len() == 3 => spt.levels.get(1)
            .and_then(|level| level.length_scale)
            .map(|[min, max]| size * (min + max) * 0.5)
            .filter(|length| length.is_finite() && *length > 0.0)
            .unwrap_or_else(|| kind.height()),
        _ => kind.height(),
    }
}

/// Generate the geometry of a model from its `.spt` (`tree_mesh`), with its textures. None if the file does not
/// read, has no composite map, or yields no geometry: the model then keeps its cards.
fn build_real(
    rm: &ResMan,
    name: &str,
    textures: &mut RealTextures,
    add_texture: &mut dyn FnMut(Texture) -> usize,
) -> Option<RealTree> {
    let kind = Kind::of(name);
    let bytes = rm.get(name, SPT_TYPE_ID).ok()?;
    let spt = SptFile::parse(&bytes).ok()?;
    if spt.levels.is_empty() {
        return None;
    }
    let has = |stem: &str| rm.has(stem, crate::assets::DDS);
    let stem = spt.composite_texture(has)?;
    let (atlas, w, h) = (*textures.composites.entry(stem.clone()).or_insert_with(|| {
        let t = decode_texture(rm, &stem).ok()?;
        let (w, h) = (t.width, t.height);
        Some((add_texture(t), w, h))
    }))?;
    // The retail game computes each model with seed 1 (0x533e19–0x533e21).
    let geometry = tree_mesh::generate(&spt, kind, model_height(kind, &spt), (w, h), 1);
    if geometry.is_empty() {
        return None;
    }
    let bark = if geometry.bark.vertices.is_empty() {
        None
    } else {
        let texture = match spt.bark_texture(has) {
            Some(bark) => *textures
                .barks
                .entry(bark.clone())
                .or_insert_with(|| decode_texture(rm, &bark).ok().map(&mut *add_texture)),
            None => None,
        };
        let texture = texture.unwrap_or_else(|| {
            *textures
                .plain_bark
                .get_or_insert_with(|| add_texture(bark_texture()))
        });
        Some((texture, geometry.bark))
    };
    let foliage = (!geometry.foliage.vertices.is_empty()).then_some((atlas, geometry.foliage));
    let vertices = bark
        .iter()
        .chain(&foliage)
        .map(|(_, m)| m.vertices.len())
        .sum();
    let mut bounds = Aabb::EMPTY;
    for vertex in bark
        .iter()
        .chain(&foliage)
        .flat_map(|(_, mesh)| &mesh.vertices)
    {
        bounds.include(Vec3::from(vertex.position));
    }
    Some(RealTree {
        bark,
        foliage,
        vertices,
        bounds,
    })
}

/// Wind sway of a tree vertex, in its `uv1` (trees have no lightmap, so the slot is free): how far the vertex moves
/// at the gust's peak, in metres, and the tree's phase. The vertex shader (`vs_main`, tree draws: `flags.z` 2) moves
/// it along the wind by that times the gust. GUESSED (pass 790): the original's wind (the `.spt` wind block,
/// speedtreert.dll) is not read; the tip of a tree moves `SWAY` of its height, the way down quadratically less.
fn sway(transform: &Mat4, z: f32, height: f32) -> [f32; 2] {
    let phase =
        (transform.w_axis.x * 0.37 + transform.w_axis.y * 0.73).rem_euclid(std::f32::consts::TAU);
    let scale = transform.transform_vector3(Vec3::Z).length();
    let t = (z / height).clamp(0.0, 1.0);
    [SWAY * height * scale * t * t, phase]
}

fn exposed_sway(exposed: bool, transform: &Mat4, z: f32, height: f32) -> [f32; 2] {
    if exposed { sway(transform, z, height) } else { [0.0; 2] }
}

/// The peak sway of a tree's tip, as a fraction of its height.
const SWAY: f32 = 0.012;

/// One draw of a mesh at each transform of `transforms`.
fn mesh_draw(name: &str, texture: usize, cutout: bool, mesh: &Mesh, transforms: &[(Mat4, bool)]) -> Draw {
    let mut vertices = Vec::with_capacity(mesh.vertices.len() * transforms.len());
    let mut indices: Vec<u16> = Vec::with_capacity(mesh.indices.len() * transforms.len());
    let top = mesh
        .vertices
        .iter()
        .map(|v| v.position[2])
        .fold(f32::MIN_POSITIVE, f32::max);
    for (transform, exposed) in transforms {
        let start = vertices.len() as u16;
        vertices.extend(mesh.vertices.iter().map(|v| {
            Vertex {
                position: transform
                    .transform_point3(Vec3::from(v.position))
                    .to_array(),
                normal: transform
                    .transform_vector3(Vec3::from(v.normal))
                    .normalize_or_zero()
                    .to_array(),
                uv1: exposed_sway(*exposed, transform, v.position[2], top),
                ..*v
            }
        }));
        indices.extend(mesh.indices.iter().map(|&i| start + i));
    }
    tree_draw(name, texture, cutout, vertices, indices, true)
}

/// [`tree_draws`] with the cards of each model given by `card_of`, which gets the model's name
/// and kind. The cards of a model are only asked for once per model in the draws.
pub fn tree_draws_with(
    instances: &[(u32, Mat4)],
    names: &[String],
    card_of: &mut dyn FnMut(&str, Kind) -> Card,
) -> (Vec<Draw>, usize) {
    tree_draws_with_exposure(
        instances.iter().map(|&(tree, transform)| (tree, transform, true)),
        names,
        card_of,
    )
}

fn tree_draws_with_exposure(
    instances: impl IntoIterator<Item = (u32, Mat4, bool)>,
    names: &[String],
    card_of: &mut dyn FnMut(&str, Kind) -> Card,
) -> (Vec<Draw>, usize) {
    let mut by_tree: BTreeMap<u32, Vec<(Mat4, bool)>> = BTreeMap::new();
    let mut unknown = 0;
    for (tree, transform, exposed) in instances {
        if (tree as usize) < names.len() {
            by_tree.entry(tree).or_default().push((transform, exposed));
        } else {
            unknown += 1;
        }
    }

    let mut draws = Vec::new();
    for (tree, transforms) in &by_tree {
        let name = &names[*tree as usize];
        let card = card_of(name, Kind::of(name));
        for chunk in transforms.chunks(INSTANCES_PER_DRAW) {
            draws.push(card_draw(name, card, chunk));
        }
    }
    (draws, unknown)
}

/// The atlas of a billboard: its texture in the scene, and its sprites in reading order.
#[derive(Debug, Clone)]
struct Atlas {
    texture: usize,
    sprites: Vec<Sprite>,
    width: u32,
    height: u32,
}

/// The billboard atlas a tree model names, if the install has it, and the model's file. `name` is the model's name.
fn tree_info(rm: &ResMan, name: &str) -> Option<(String, SptFile)> {
    let bytes = rm.get(name, SPT_TYPE_ID).ok()?;
    let spt = SptFile::parse(&bytes).ok()?;
    let stem = spt.billboard_texture(|stem| rm.has(stem, crate::assets::DDS))?;
    Some((stem, spt))
}

/// Decode an atlas and find its sprites. None if it does not decode or has no sprites.
fn load_atlas(
    rm: &ResMan,
    stem: &str,
    add_texture: &mut dyn FnMut(Texture) -> usize,
) -> Option<Atlas> {
    let texture = decode_texture(rm, stem).ok()?;
    let sprites = find_sprites(&texture);
    if sprites.is_empty() {
        return None;
    }
    let (width, height) = (texture.width, texture.height);
    Some(Atlas {
        texture: add_texture(texture),
        sprites,
        width,
        height,
    })
}

/// The sprites of an atlas: the regions of its alpha, grown by [`SPRITE_GAP`] so that the leaf
/// clusters of one tree join up, and each region's box. Sorted in reading order.
pub fn find_sprites(texture: &Texture) -> Vec<Sprite> {
    let (w, h) = (texture.width as usize, texture.height as usize);
    let pixels = texture.pixels();
    if w == 0 || h == 0 || pixels.len() < w * h * 4 {
        return Vec::new();
    }
    // Specks of a few texels are left out, so that they do not join two trees together.
    let mut opaque: Vec<bool> = (0..w * h).map(|i| pixels[i * 4 + 3] >= 128).collect();
    let first = label_regions(&opaque, w, h);
    let mut sizes = vec![0usize; first.iter().copied().max().unwrap_or(0) as usize + 1];
    for &l in first.iter().filter(|&&l| l != 0) {
        sizes[l as usize] += 1;
    }
    for (keep, &l) in opaque.iter_mut().zip(&first) {
        *keep = *keep && sizes[l as usize] >= SPECK_MIN;
    }

    let grown = dilate(&dilate(&opaque, w, h, true), w, h, false);
    let labels = label_regions(&grown, w, h);

    // The box of the opaque texels of each region.
    let mut boxes: HashMap<u32, (usize, usize, usize, usize)> = HashMap::new();
    for i in (0..w * h).filter(|&i| opaque[i]) {
        let (x, y) = (i % w, i / w);
        let entry = boxes.entry(labels[i]).or_insert((x, y, x, y));
        entry.0 = entry.0.min(x);
        entry.1 = entry.1.min(y);
        entry.2 = entry.2.max(x);
        entry.3 = entry.3.max(y);
    }
    let mut boxes: Vec<(usize, usize, usize, usize)> = boxes
        .into_values()
        .filter(|&(x0, y0, x1, y1)| x1 - x0 + 1 >= SPRITE_MIN && y1 - y0 + 1 >= SPRITE_MIN)
        .collect();
    boxes.sort_by_key(|&(x0, y0, _, _)| (y0, x0));
    boxes
        .into_iter()
        .map(|(x0, y0, x1, y1)| Sprite {
            warmth: warmth(&pixels, w, (x0, y0, x1, y1)),
            uv: [
                x0 as f32 / w as f32,
                y0 as f32 / h as f32,
                (x1 + 1) as f32 / w as f32,
                (y1 + 1) as f32 / h as f32,
            ],
            aspect: (x1 - x0 + 1) as f32 / (y1 - y0 + 1) as f32,
        })
        .collect()
}

/// The mean of (red + green) / 2 - blue over the opaque texels of a box of the atlas.
fn warmth(pixels: &[u8], w: usize, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> f32 {
    let (mut sum, mut count) = (0.0f32, 0u32);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let p = &pixels[(y * w + x) * 4..][..4];
            if p[3] >= 128 {
                sum += (f32::from(p[0]) + f32::from(p[1])) / 2.0 - f32::from(p[2]);
                count += 1;
            }
        }
    }
    sum / count.max(1) as f32
}

/// The 4-connected regions of `mask`: each set texel gets its region's label, from 1 up, and the
/// others get 0.
fn label_regions(mask: &[bool], w: usize, h: usize) -> Vec<u32> {
    let mut labels = vec![0u32; w * h];
    let mut next = 1u32;
    let mut stack = Vec::new();
    for start in 0..w * h {
        if !mask[start] || labels[start] != 0 {
            continue;
        }
        labels[start] = next;
        stack.push(start);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            let neighbours = [
                (x > 0).then_some(i.wrapping_sub(1)),
                (x + 1 < w).then_some(i + 1),
                (y > 0).then_some(i.wrapping_sub(w)),
                (y + 1 < h).then_some(i + w),
            ];
            for j in neighbours.into_iter().flatten() {
                if mask[j] && labels[j] == 0 {
                    labels[j] = next;
                    stack.push(j);
                }
            }
        }
        next += 1;
    }
    labels
}

/// `mask` grown by [`SPRITE_GAP`] texels along a row (`horizontal`) or a column.
fn dilate(mask: &[bool], w: usize, h: usize, horizontal: bool) -> Vec<bool> {
    let mut out = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let lo = if horizontal {
                x.saturating_sub(SPRITE_GAP)
            } else {
                x
            };
            let hi = if horizontal {
                (x + SPRITE_GAP).min(w - 1)
            } else {
                x
            };
            let top = if horizontal {
                y
            } else {
                y.saturating_sub(SPRITE_GAP)
            };
            let bottom = if horizontal {
                y
            } else {
                (y + SPRITE_GAP).min(h - 1)
            };
            out[y * w + x] = (top..=bottom).any(|yy| (lo..=hi).any(|xx| mask[yy * w + xx]));
        }
    }
    out
}

/// A stable hash of a model's name, for choosing its sprite.
fn hash(name: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in name.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// One draw of crossed cards at each transform in `transforms`.
fn card_draw(name: &str, card: Card, transforms: &[(Mat4, bool)]) -> Draw {
    let half = card.width / 2.0;
    let height = card.height;
    // Two vertical quads in the model's local space, at right angles: the first lies in XZ, the
    // second in YZ. Corners are bottom-left, bottom-right, top-right, top-left.
    let quads = [
        (
            [
                [-half, 0.0, 0.0],
                [half, 0.0, 0.0],
                [half, 0.0, height],
                [-half, 0.0, height],
            ],
            [0.0, 1.0, 0.0],
        ),
        (
            [
                [0.0, -half, 0.0],
                [0.0, half, 0.0],
                [0.0, half, height],
                [0.0, -half, height],
            ],
            [1.0, 0.0, 0.0],
        ),
    ];
    let [u0, v0, u1, v1] = card.uv;
    let uvs = [[u0, v1], [u1, v1], [u1, v0], [u0, v0]];

    let mut vertices = Vec::with_capacity(transforms.len() * 8);
    let mut indices: Vec<u16> = Vec::with_capacity(transforms.len() * 24);
    for (transform, exposed) in transforms {
        for (corners, normal) in &quads {
            let start = vertices.len() as u16;
            let normal = transform
                .transform_vector3(Vec3::from(*normal))
                .normalize_or_zero()
                .to_array();
            for (corner, uv) in corners.iter().zip(uvs) {
                vertices.push(Vertex {
                    position: transform.transform_point3(Vec3::from(*corner)).to_array(),
                    normal,
                    uv0: uv,
                    uv1: exposed_sway(*exposed, transform, corner[2], height),
                    tangent: [0.0; 4],
                });
            }
            // Both sides: the front winding, then the back winding over the same corners.
            for order in [[0, 1, 2, 0, 2, 3], [0, 2, 1, 0, 3, 2]] {
                indices.extend(order.iter().map(|&i| start + i));
            }
        }
    }

    tree_draw(name, card.texture, true, vertices, indices, false)
}

/// A draw of tree vertices already in world space, alpha-tested if `cutout`.
fn tree_draw(
    name: &str,
    texture: usize,
    cutout: bool,
    vertices: Vec<Vertex>,
    indices: Vec<u16>,
    keep_near: bool,
) -> Draw {
    Draw {
        transform: Mat4::IDENTITY,
        vertices,
        indices,
        diffuse: texture,
        lightmap: None,
        lit: true,
        material: format!("tree {name}"),
        influences: None,
        cutout,
        fade: true,
        keep_near,
        plant_wind: [0.0; 4],
        terrain: false,
        terrain_blend: None,
        surface: Surface::Opaque,
        water: WaterParams::default(),
        eye: [0.0; 4],
        falloff: crate::scene::DEFAULT_FALLOFF,
        reflection: crate::scene::DEFAULT_REFLECTION,
        cast_shadow: true,
        receive_shadow: true,
        normal: None,
        specular: None,
        relief: None,
        emissive: None,
    }
}

/// Bark for a model whose own bark texture is not in the install (`newbark.tga` of the Ostagar models): dark brown
/// with vertical streaks.
fn bark_texture() -> Texture {
    let (width, height) = (32usize, 64usize);
    let mut rgba = Vec::with_capacity(width * height * 4);
    for py in 0..height {
        for px in 0..width {
            let (u, v) = (px as f32 / width as f32, py as f32 / height as f32);
            // Streaks run along v, so the noise is stretched along it; u wraps around the trunk
            let n = 0.6 * noise(u * 24.0, v * 3.0, 11) + 0.4 * noise(u * 48.0, v * 9.0, 12);
            let shade = 0.55 + 0.9 * n;
            rgba.extend_from_slice(&[
                (74.0 * shade) as u8,
                (62.0 * shade) as u8,
                (50.0 * shade) as u8,
                255,
            ]);
        }
    }
    Texture {
        name: "<bark>".into(),
        width: width as u32,
        height: height as u32,
        rgba,
        compressed: None,
    }
}

/// A foliage texture with alpha for a model with no atlas: a canopy for trees and bushes, blades
/// for grass. Alpha is 0 or 255, so the cards are alpha-tested.
pub fn foliage_texture(kind: Kind) -> Texture {
    let (width, height) = match kind {
        Kind::Grass => (32, 64),
        _ => (96, 96),
    };
    let mut rgba = Vec::with_capacity(width * height * 4);
    for py in 0..height {
        for px in 0..width {
            let u = (px as f32 + 0.5) / width as f32;
            let v = (py as f32 + 0.5) / height as f32;
            let (colour, opaque) = match kind {
                Kind::Grass => grass_texel(u, v),
                _ => canopy_texel(u, v),
            };
            rgba.extend_from_slice(&[
                (colour[0] * 255.0) as u8,
                (colour[1] * 255.0) as u8,
                (colour[2] * 255.0) as u8,
                if opaque { 255 } else { 0 },
            ]);
        }
    }
    Texture {
        name: format!("<foliage {kind:?}>"),
        width: width as u32,
        height: height as u32,
        rgba,
        compressed: None,
    }
}

/// A texel of a canopy: an ellipse with a ragged rim, darker towards the bottom.
fn canopy_texel(u: f32, v: f32) -> ([f32; 3], bool) {
    let dx = (u - 0.5) / 0.5;
    let dy = (v - 0.42) / 0.42;
    let edge = dx * dx + dy * dy;
    let n = 0.65 * noise(u * 10.0, v * 10.0, 1) + 0.35 * noise(u * 24.0, v * 24.0, 2);
    let opaque = edge < 1.0 && n > 0.36 + 0.3 * edge;
    let shade = (0.55 + 0.6 * noise(u * 40.0, v * 40.0, 3)) * (1.0 - 0.3 * v);
    ([0.20 * shade, 0.36 * shade, 0.12 * shade], opaque)
}

/// A texel of grass: blades rising from the bottom edge, of varying height.
fn grass_texel(u: f32, v: f32) -> ([f32; 3], bool) {
    let top = 0.35 + 0.65 * noise(u * 20.0, 0.5, 7);
    let opaque = 1.0 - v <= top;
    let shade = 0.6 + 0.5 * noise(u * 12.0, v * 6.0, 9);
    ([0.36 * shade, 0.42 * shade, 0.16 * shade], opaque)
}

/// Deterministic hash of a lattice point, in [0, 1].
fn lattice(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x27d4_eb2d)
        ^ (y as u32).wrapping_mul(0x1656_67b1)
        ^ seed.wrapping_mul(0x9e37_79b9);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297a_2d39);
    h ^= h >> 15;
    h as f32 / u32::MAX as f32
}

/// Smooth value noise in [0, 1].
fn noise(x: f32, y: f32, seed: u32) -> f32 {
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (fx, fy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (xi, yi) = (x0 as i32, y0 as i32);
    let a = lattice(xi, yi, seed);
    let b = lattice(xi + 1, yi, seed);
    let c = lattice(xi, yi + 1, seed);
    let d = lattice(xi + 1, yi + 1, seed);
    let top = a + (b - a) * fx;
    let bottom = c + (d - c) * fx;
    top + (bottom - top) * fy
}

#[cfg(test)]
mod tests {
    use crate::tree_mesh::Mesh;

    use super::*;

    #[test]
    fn fern_height_uses_authored_branch_length_before_instance_scale() {
        let level = render::speedtree::SptLevel {
            length_segments: 3,
            cross_segments: 8,
            first: 0.017,
            last: 0.049,
            count: Some(0.0),
            angle: 30.0,
            length_scale: Some([0.055, 0.068]),
            length_knots: vec![],
        };
        let spt = SptFile {
            textures: vec!["FR_f_fern.tga".into()],
            splines: 0,
            size: Some(40.0),
            size_variance: None,
            lod_limits: None,
            leaves: false,
            fronds: true,
            levels: vec![level.clone(), level.clone(), level],
            leaf_rects: vec![],
            frond_rects: vec![],
            billboard_rects: vec![],
        };
        assert!((model_height(Kind::Bush, &spt) - 2.46).abs() < 1e-5);
        let mut big = spt.clone();
        big.levels[1].length_scale = Some([0.108, 0.164]);
        assert!((model_height(Kind::Bush, &big) - 5.44).abs() < 1e-5);
        assert_eq!(model_height(Kind::Grass, &spt), GRASS_HEIGHT);
        // The multi-level cattail's level 1 is a different structural branch, not
        // a fern blade: 144.1 * 0.737 would produce a 106-unit giant card.
        let mut cattail = spt.clone();
        cattail.textures = vec!["FR_m_catgrass.tga".into()];
        cattail.size = Some(144.1);
        cattail.levels[1].length_scale = Some([0.737, 0.737]);
        cattail.levels.extend([cattail.levels[2].clone(), cattail.levels[2].clone()]);
        assert_eq!(model_height(Kind::Bush, &cattail), BUSH_HEIGHT);
    }

    #[test]
    fn distances_use_scaled_bounds_and_the_authored_class() {
        assert_eq!(lod_distances(0.5, 0), [15.0, 35.0]);
        assert_eq!(lod_distances(16.0, 1), [26.25, 116.25]);
        assert_eq!(lod_distances(32.0, 2), [40.0, 240.0]);
        assert!((lod_distances(30.0, 3)[1] - 0.48).abs() < 1e-6);
    }

    #[test]
    fn a_camera_selects_complementary_tree_spans_without_unselected_triangles() {
        let lod = TreeDrawLod {
            instances: [0.0, 1.0, 10.0, 11.0, 2.0]
                .map(|x| TreeLod {
                    position: Vec3::X * x,
                    far_squared: 16.0,
                })
                .into(),
            stride: 24,
            billboard: false,
        };
        assert_eq!(lod.runs(Vec3::ZERO).collect::<Vec<_>>(), [0..48, 96..120]);
        assert_eq!(lod.runs(Vec3::X * 10.0).collect::<Vec<_>>(), [48..96]);
        let billboard = TreeDrawLod {
            billboard: true,
            ..lod
        };
        assert_eq!(billboard.runs(Vec3::ZERO).collect::<Vec<_>>(), [48..96]);
    }

    #[test]
    fn sway_grows_with_height_and_scale_and_is_zero_at_the_root() {
        let at = Mat4::from_translation(Vec3::new(10.0, 20.0, 0.0));
        assert_eq!(sway(&at, 0.0, 20.0)[0], 0.0);
        let (half, top) = (sway(&at, 10.0, 20.0)[0], sway(&at, 20.0, 20.0)[0]);
        assert!((top - SWAY * 20.0).abs() < 1e-6 && (half - top / 4.0).abs() < 1e-6);
        let big = at * Mat4::from_scale(Vec3::splat(2.0));
        assert!((sway(&big, 20.0, 20.0)[0] - 2.0 * top).abs() < 1e-6);
        assert!((0.0..std::f32::consts::TAU).contains(&sway(&at, 5.0, 20.0)[1]));
    }

    fn card(texture: usize) -> Card {
        Card {
            texture,
            uv: [0.0, 0.0, 1.0, 1.0],
            height: 2.0,
            width: 1.0,
        }
    }

    #[test]
    fn kinds_come_from_model_names() {
        assert_eq!(Kind::of("Lak100d_tre_m_pinesm"), Kind::Tree);
        assert_eq!(Kind::of("lak100d_bsh_m_broom"), Kind::Bush);
        assert_eq!(Kind::of("Lak100d_gra_m_sticks"), Kind::Grass);
    }

    #[test]
    fn cards_are_double_sided_and_in_range() {
        let names = vec!["x_tre_a".to_owned(), "x_gra_b".to_owned()];
        let instances = [
            (0, Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0))),
            (1, Mat4::IDENTITY),
            (9, Mat4::IDENTITY),
        ];
        let mut asked = Vec::new();
        let (draws, unknown) = tree_draws_with(&instances, &names, &mut |name, kind| {
            asked.push((name.to_owned(), kind));
            card(asked.len() - 1)
        });
        assert_eq!(unknown, 1);
        assert_eq!(draws.len(), 2);
        assert_eq!(asked.len(), 2, "one card per model");
        for draw in &draws {
            assert!(draw.cutout && draw.lit && draw.fade && !draw.keep_near);
            assert_eq!(draw.indices.len(), 24, "two quads, two sides each");
            assert!(draw
                .indices
                .iter()
                .all(|&i| (i as usize) < draw.vertices.len()));
        }
        // The bottom edge of the first card, at its instance's position, is centred on it.
        let (a, b) = (draws[0].vertices[0].position, draws[0].vertices[1].position);
        let mid = [
            (a[0] + b[0]) / 2.0,
            (a[1] + b[1]) / 2.0,
            (a[2] + b[2]) / 2.0,
        ];
        assert!(
            (mid[0] - 1.0).abs() < 1e-4
                && (mid[1] - 2.0).abs() < 1e-4
                && (mid[2] - 3.0).abs() < 1e-4
        );
    }

    #[test]
    fn cards_take_the_sprite_rectangle() {
        let names = vec!["x_tre_a".to_owned()];
        let uv = [0.25, 0.5, 0.5, 1.0];
        let (draws, _) = tree_draws_with(&[(0, Mat4::IDENTITY)], &names, &mut |_, _| Card {
            texture: 3,
            uv,
            height: 10.0,
            width: 4.0,
        });
        let draw = &draws[0];
        assert_eq!(draw.diffuse, 3);
        // Bottom-left is (u0, v1), as the generated cards use it: v 0 is the top of the texture.
        assert_eq!(draw.vertices[0].uv0, [0.25, 1.0]);
        assert_eq!(draw.vertices[2].uv0, [0.5, 0.5]);
        let (a, b) = (draw.vertices[0].position, draw.vertices[1].position);
        assert!((b[0] - a[0] - 4.0).abs() < 1e-4, "the width is the card's");
        assert!(
            (draw.vertices[2].position[2] - 10.0).abs() < 1e-4,
            "the height is the card's"
        );
    }

    #[test]
    fn sprites_are_the_separated_opaque_regions() {
        // A 64x48 atlas with two blobs of alpha, far apart, and a speck too small to count.
        let (w, h) = (64usize, 48usize);
        let mut rgba = vec![0u8; w * h * 4];
        let mut set = |x: usize, y: usize| rgba[(y * w + x) * 4 + 3] = 255;
        for y in 4..28 {
            for x in 4..20 {
                set(x, y);
            }
        }
        for y in 10..44 {
            for x in 44..60 {
                set(x, y);
            }
        }
        set(30, 30);
        let texture = Texture {
            name: "t".into(),
            width: w as u32,
            height: h as u32,
            rgba,
            compressed: None,
        };
        let sprites = find_sprites(&texture);
        assert_eq!(sprites.len(), 2, "{sprites:?}");
        let first = sprites[0];
        assert_eq!(first.uv, [4.0 / 64.0, 4.0 / 48.0, 20.0 / 64.0, 28.0 / 48.0]);
        assert!((first.aspect - 16.0 / 24.0).abs() < 1e-4);
        assert_eq!(
            sprites[1].uv,
            [44.0 / 64.0, 10.0 / 48.0, 60.0 / 64.0, 44.0 / 48.0]
        );
    }

    #[test]
    fn a_yellow_green_sprite_is_leafy_and_a_dark_one_is_not() {
        let (w, h) = (64usize, 32usize);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let (r, g, b) = if x < 32 { (110, 120, 40) } else { (30, 40, 30) };
                rgba[(y * w + x) * 4..][..4].copy_from_slice(&[r, g, b, 255]);
            }
        }
        // Leave a gap of alpha 0 between the two so they are two sprites
        for y in 0..h {
            for x in 24..40 {
                rgba[(y * w + x) * 4 + 3] = 0;
            }
        }
        let texture = Texture {
            name: "t".into(),
            width: w as u32,
            height: h as u32,
            rgba,
            compressed: None,
        };
        let sprites = find_sprites(&texture);
        assert_eq!(sprites.len(), 2, "{sprites:?}");
        assert!(sprites[0].leafy() && !sprites[1].leafy());
    }

    #[test]
    fn foliage_has_holes_and_cover() {
        for kind in [Kind::Tree, Kind::Grass] {
            let t = foliage_texture(kind);
            let alpha: Vec<u8> = t.pixels().chunks(4).map(|p| p[3]).collect();
            assert!(alpha.contains(&0) && alpha.contains(&255), "{kind:?}");
        }
    }

    #[test]
    fn a_mesh_is_baked_at_each_transform() {
        let vertex = |x: f32| Vertex {
            position: [x, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            ..Vertex::default()
        };
        let mesh = Mesh {
            vertices: vec![vertex(0.0), vertex(1.0), vertex(2.0)],
            indices: vec![0, 1, 2],
        };
        let at = |x: f32| Mat4::from_translation(Vec3::new(x, 5.0, 0.0));
        let draw = mesh_draw("t", 3, false, &mesh, &[(at(10.0), true), (at(20.0), true)]);
        assert_eq!(draw.vertices.len(), 6);
        assert_eq!(draw.indices, [0, 1, 2, 3, 4, 5]);
        assert_eq!(draw.vertices[4].position, [21.0, 5.0, 0.0]);
        assert_eq!(draw.vertices[4].normal, [0.0, 0.0, 1.0]);
        assert!(!draw.cutout && draw.diffuse == 3);
        // Real geometry sways but is not dithered out near the camera (pass 792; only the cards are)
        assert!(draw.fade && draw.keep_near);
    }
}
