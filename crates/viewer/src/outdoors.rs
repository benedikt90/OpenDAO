//! Optional, load-time environmental detail. Placement and water depth samples stay in world space.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use glam::{Mat4, Vec2, Vec3};

use crate::scene::{Aabb, Draw, Scene, Surface, Texture, Vertex};

static DETAIL: AtomicBool = AtomicBool::new(false);
static WATER: AtomicBool = AtomicBool::new(false);

pub fn set_enabled(detail: bool, water: bool) {
    DETAIL.store(detail, Ordering::Relaxed);
    WATER.store(water, Ordering::Relaxed);
}

pub fn detail_enabled() -> bool {
    DETAIL.load(Ordering::Relaxed)
}

pub fn water_enabled() -> bool {
    WATER.load(Ordering::Relaxed)
}

pub(crate) const COVER_MATERIAL: &str = "<procedural ground cover>";
pub(crate) const COVER_DISTANCE: f32 = 36.0;
const WATER_DEPTH: f32 = 4.0;

/// Give each static water surface a small map of vertical bed depth and overhead exposure.
/// The existing water shader reads it through an unused material texture slot.
pub fn prepare_water(
    scene: &mut Scene,
    wind: crate::wind::Wind,
    extent: Option<([f32; 2], [f32; 2])>,
    ground: &mut dyn FnMut(Vec3) -> Option<f32>,
    exposed: &mut dyn FnMut(Vec3) -> bool,
) {
    for (index, draw) in scene.draws.iter_mut().enumerate() {
        if draw.surface != Surface::Water || draw.influences.is_some() {
            continue;
        }
        let mut bounds = Aabb::EMPTY;
        for vertex in &draw.vertices {
            bounds.include(draw.transform.transform_point3(Vec3::from(vertex.position)));
        }
        let mut origin = bounds.min.truncate();
        let mut span = (bounds.max - bounds.min).truncate();
        if !span.is_finite() || span.min_element() < 0.001 {
            continue;
        }
        // Some lakes extend far beyond the played area. Spend the depth samples on its
        // shoreline; the shader uses the authored opacity beyond the sampled rectangle.
        let mut limit = 80;
        if let Some((min, max)) = extent.filter(|_| span.max_element() > 200.0) {
            let first = origin.max(Vec2::from(min) - 16.0);
            let end = (origin + span).min(Vec2::from(max) + 16.0);
            if (end - first).min_element() >= 0.001 {
                origin = first;
                span = end - first;
                limit = 160;
            }
        }
        let dimension = |span: f32| ((span * 1.7).ceil() as u32).clamp(4, limit);
        let (width, height) = (dimension(span.x), dimension(span.y));
        let size = Vec2::new(width as f32, height as f32);
        let uv_of = |point: Vec3| (point.truncate() - origin) / span;
        let mut data = vec![0; (width * height * 4) as usize];
        for triangle in draw.indices.chunks_exact(3) {
            let points = [triangle[0], triangle[1], triangle[2]].map(|i| {
                draw.transform
                    .transform_point3(Vec3::from(draw.vertices[i as usize].position))
            });
            let normal = (points[1] - points[0]).cross(points[2] - points[0]);
            if normal.z.abs() <= normal.length() * 0.35 {
                continue;
            }
            let [a, b, c] = points.map(|p| uv_of(p) * size);
            let area = (b - a).perp_dot(c - a);
            if area.abs() < 1e-5 {
                continue;
            }
            let first = a.min(b).min(c).floor().max(Vec2::ZERO).as_uvec2();
            let end = a.max(b).max(c).ceil().min(size).as_uvec2();
            for y in first.y..end.y {
                for x in first.x..end.x {
                    let at = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - a;
                    let u = at.perp_dot(c - a) / area;
                    let v = (b - a).perp_dot(at) / area;
                    if u < -1e-4 || v < -1e-4 || u + v > 1.0001 {
                        continue;
                    }
                    let i = ((y * width + x) * 4) as usize;
                    if data[i + 3] != 0 {
                        continue;
                    }
                    let p = points[0] + (points[1] - points[0]) * u + (points[2] - points[0]) * v;
                    let depth = ground(p)
                        .filter(|z| z.is_finite())
                        .map(|z| ((p.z - z) / WATER_DEPTH).clamp(0.0, 1.0));
                    let air = if exposed(p) { 255 } else { 0 };
                    data[i..i + 4].copy_from_slice(&[
                        (depth.unwrap_or(1.0) * 255.0).round() as u8,
                        air,
                        if depth.is_some() { 255 } else { 0 },
                        255,
                    ]);
                }
            }
        }
        if !data.chunks_exact(4).any(|pixel| pixel[3] != 0) {
            continue;
        }
        // Extend the sampled boundary by a texel so filtering the mesh edge does not read zero.
        let filled = data.clone();
        for y in 0..height {
            for x in 0..width {
                let i = ((y * width + x) * 4) as usize;
                if filled[i + 3] != 0 {
                    continue;
                }
                for (nx, ny) in [
                    (x.saturating_sub(1), y),
                    ((x + 1).min(width - 1), y),
                    (x, y.saturating_sub(1)),
                    (x, (y + 1).min(height - 1)),
                ] {
                    let j = ((ny * width + nx) * 4) as usize;
                    if filled[j + 3] != 0 {
                        data[i..i + 4].copy_from_slice(&filled[j..j + 4]);
                        break;
                    }
                }
            }
        }
        for vertex in &mut draw.vertices {
            let world = draw.transform.transform_point3(Vec3::from(vertex.position));
            vertex.uv1 = uv_of(world).to_array();
        }
        scene.water_depth.insert(index, scene.textures.len());
        scene.textures.push(Texture {
            name: format!("<water depth {index}>"),
            width,
            height,
            rgba: data,
            compressed: None,
        });
    }
    scene.water_wind = (!scene.water_depth.is_empty()).then_some(wind);
    crate::profile::count("enhanced water surfaces", scene.water_depth.len() as u32);
}

struct Image {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Image {
    fn from_texture(texture: &Texture) -> Self {
        Self {
            width: texture.width as usize,
            height: texture.height as usize,
            pixels: texture.pixels().into_owned(),
        }
    }

    fn pixel(&self, uv: Vec2) -> [u8; 4] {
        let x = ((uv.x * self.width as f32).floor() as usize).min(self.width - 1);
        let y = ((uv.y * self.height as f32).floor() as usize).min(self.height - 1);
        self.texel(x, y)
    }

    fn texel(&self, x: usize, y: usize) -> [u8; 4] {
        self.pixels[(y * self.width + x) * 4..][..4]
            .try_into()
            .unwrap()
    }

    fn mask(&self, uv: Vec2) -> [f32; 4] {
        let size = Vec2::new(self.width as f32, self.height as f32);
        let pixel = (uv * size - Vec2::splat(0.5)).clamp(Vec2::ZERO, size - 1.0);
        let base = pixel.floor();
        let frac = pixel - base;
        let x = base.x as usize;
        let y = base.y as usize;
        let right = (x + 1).min(self.width - 1);
        let down = (y + 1).min(self.height - 1);
        let [a, b, c, d] = [
            self.texel(x, y),
            self.texel(right, y),
            self.texel(x, down),
            self.texel(right, down),
        ];
        std::array::from_fn(|i| {
            let top = f32::from(a[i]) * (1.0 - frac.x) + f32::from(b[i]) * frac.x;
            let bottom = f32::from(c[i]) * (1.0 - frac.x) + f32::from(d[i]) * frac.x;
            (top * (1.0 - frac.y) + bottom * frac.y) / 255.0
        })
    }

    /// The palette atlas has no plant species labels. Look for consistently green source
    /// texels in each tile, using its own values before any light or grade is applied.
    fn grass_tiles(&self) -> [f32; 8] {
        std::array::from_fn(|tile| {
            let mut green = 0.0;
            for y in 0..8 {
                for x in 0..8 {
                    let uv = Vec2::new(
                        (tile / 4) as f32 * 0.5 + 0.0625 + (x as f32 + 0.5) * 0.375 / 8.0,
                        (tile % 4) as f32 * 0.25 + 0.03125 + (y as f32 + 0.5) * 0.1875 / 8.0,
                    );
                    let [r, g, b, _] = self.pixel(uv).map(f32::from);
                    if g > 22.0 && g > r * 1.04 && g > b * 1.22 {
                        green += 1.0;
                    }
                }
            }
            green / 64.0
        })
    }
}

const VEGETATED_TILE: f32 = 0.25;

fn cover_density(uv: Vec2, tiles: &[f32; 8], masks: [&Image; 3]) -> f32 {
    let codes = masks[0].pixel(uv);
    let weights = [masks[1].mask(uv), masks[2].mask(uv)];
    let mut total = 0.0;
    let mut plant = 0.0;
    let mut fertile = 0.0;
    for code in &codes[..3] {
        let raw = f32::from(*code) * (7.5 / 255.0);
        let tile = raw.round() as usize;
        if (raw - tile as f32).abs() < 0.46875 {
            let weight = weights[tile / 4][tile % 4];
            plant += weight * tiles[tile];
            total += weight;
            if tiles[tile] >= VEGETATED_TILE {
                fertile += weight;
            }
        }
    }
    // The painted path must win even if the strip beside it is a rich green tile.
    // Fade into the verge once grass covers most of the blended material.
    if total <= 1e-5 || fertile <= total * 0.58 {
        return 0.0;
    }
    let verge = ((fertile / total - 0.58) / (0.85 - 0.58)).min(1.0);
    let vigour = ((plant / total - VEGETATED_TILE) * 1.9).clamp(0.0, 1.0);
    verge * (0.46 + 0.48 * vigour)
}

fn random(seed: u32) -> f32 {
    let seed = (seed ^ (seed >> 16)).wrapping_mul(0x7feb_352d);
    let seed = (seed ^ (seed >> 15)).wrapping_mul(0x846c_a68b);
    (seed ^ (seed >> 16)) as f32 / 4_294_967_296.0
}

fn cell_seed(x: i32, y: i32) -> u32 {
    (x as u32).wrapping_mul(0x9e37_79b9) ^ (y as u32).wrapping_mul(0x85eb_ca6b)
}

fn patch_density(point: Vec2) -> f32 {
    let cell = point / 4.5;
    let corner = cell.floor().as_ivec2();
    let f = cell - corner.as_vec2();
    let blend = f * f * (Vec2::splat(3.0) - 2.0 * f);
    let value = |x, y| random(cell_seed(corner.x + x, corner.y + y));
    let top = value(0, 0) + blend.x * (value(1, 0) - value(0, 0));
    let bottom = value(0, 1) + blend.x * (value(1, 1) - value(0, 1));
    0.38 + 0.62 * (top + blend.y * (bottom - top))
}

/// Batch clumps by 12 m tile. Material masks keep bare paths bare and the mesh's local slope
/// keeps tufts off cliff faces. The same world cell always keeps the same clump.
pub fn prepare_cover(
    scene: &mut Scene,
    extent: Option<([f32; 2], [f32; 2])>,
    exposed: &mut dyn FnMut(Vec3) -> bool,
    clear_floor: &mut dyn FnMut(Vec3) -> bool,
) -> Vec<Vec3> {
    const SPACING: f32 = 0.50;
    const TILE: f32 = 12.0;
    let extent = extent.map(|(min, max)| (Vec2::from(min) - 12.0, Vec2::from(max) + 12.0));
    let mut masks = HashMap::new();
    let mut palettes = HashMap::new();
    let mut clumps = BTreeMap::new();
    let low_terrain: HashSet<_> = scene
        .terrain_lod
        .iter()
        .flat_map(|(_, low, _)| low.clone())
        .collect();
    for (index, draw) in scene.draws.iter().enumerate() {
        let Some(terrain) = &draw.terrain_blend else {
            continue;
        };
        let tiles = palettes
            .entry(draw.diffuse)
            .or_insert_with(|| Image::from_texture(&scene.textures[draw.diffuse]).grass_tiles());
        if !tiles.iter().any(|&green| green >= VEGETATED_TILE) || low_terrain.contains(&index) {
            continue;
        }
        let layers = [terrain.mask_v, terrain.mask_a, terrain.mask_a2];
        for layer in layers {
            masks
                .entry(layer)
                .or_insert_with(|| Image::from_texture(&scene.textures[layer]));
        }
        let layers = layers.map(|layer| &masks[&layer]);
        for tri in draw.indices.chunks_exact(3) {
            let vs = [tri[0], tri[1], tri[2]].map(|i| draw.vertices[i as usize]);
            let [a, b, c] = vs.map(|v| draw.transform.transform_point3(Vec3::from(v.position)));
            let normal = (b - a).cross(c - a);
            if normal.z.abs() <= 0.74 * normal.length() {
                continue;
            }
            let [a_xy, b_xy, c_xy] = [a, b, c].map(Vec3::truncate);
            let area = normal.z;
            let mut lower = a_xy.min(b_xy).min(c_xy);
            let mut upper = a_xy.max(b_xy).max(c_xy);
            if let Some((min, max)) = extent {
                lower = lower.max(min);
                upper = upper.min(max);
            }
            let min = (lower / SPACING).floor().as_ivec2();
            let max = (upper / SPACING).ceil().as_ivec2();
            // Very large triangles belong to distant backgrounds rather than walkable terrain.
            if min.cmpge(max).any() || (upper - lower).max_element() > 158.0 {
                continue;
            }
            let [av, bv, cv] = vs.map(|v| Vec2::from(v.uv0));
            for y in min.y..max.y {
                for x in min.x..max.x {
                    let seed = cell_seed(x, y);
                    let point = Vec2::new(
                        x as f32 + random(seed ^ 0x14),
                        y as f32 + random(seed ^ 0x29),
                    ) * SPACING;
                    let offset = point - a_xy;
                    let u = offset.perp_dot(c_xy - a_xy) / area;
                    let v = (b_xy - a_xy).perp_dot(offset) / area;
                    if u < 0.0 || v < 0.0 || u + v > 1.0 {
                        continue;
                    }
                    let density = cover_density(av + (bv - av) * u + (cv - av) * v, tiles, layers);
                    if density == 0.0 || random(seed ^ 0x83) > density * patch_density(point) {
                        continue;
                    }
                    let p = a + (b - a) * u + (c - a) * v;
                    if let std::collections::btree_map::Entry::Vacant(slot) = clumps.entry((x, y)) {
                        if clear_floor(p) {
                            slot.insert((p, exposed(p)));
                        }
                    }
                }
            }
        }
    }
    let mut batches = BTreeMap::new();
    for ((x, y), (p, air)) in clumps {
        let tile = ((p.x / TILE).floor() as i32, (p.y / TILE).floor() as i32);
        batches
            .entry(tile)
            .or_insert_with(Vec::new)
            .push((p, air, cell_seed(x, y)));
    }
    if batches.is_empty() {
        return Vec::new();
    }
    // Use the authored trees as a cheap habitat cue for woodland plants.
    let canopy_cell = |p: Vec3| ((p.truncate() / 5.0).floor().as_ivec2()).to_array();
    let mut canopy = HashSet::new();
    for tree in scene
        .tree_lod
        .values()
        .flat_map(|lod| lod.canopy_positions())
    {
        let [x, y] = canopy_cell(tree);
        canopy.extend([[x, y], [x - 1, y], [x + 1, y], [x, y - 1], [x, y + 1]]);
    }
    let texture = scene.textures.len();
    scene.textures.push(cover_texture());
    let mut habitats = Vec::new();
    let mut count = 0;
    for tile in batches.values() {
        let mut vertices = Vec::with_capacity(tile.len() * 8);
        let mut indices = Vec::with_capacity(tile.len() * 24);
        let mut possible_habitat = None;
        for &(p, air, seed) in tile {
            let choice = random(seed ^ 0xe7);
            let woodland = !air || canopy.contains(&canopy_cell(p));
            let plant = if woodland && choice > 0.69 {
                CoverPlant::Fern
            } else if !woodland && choice > 0.82 {
                CoverPlant::SeedGrass
            } else if choice > 0.57 {
                CoverPlant::Broadleaf
            } else {
                CoverPlant::Grass
            };
            let (height, width, flex) = plant.size(seed);
            let [left, top, right, bottom] = plant.uv();
            let angle = random(seed ^ 0xb5) * std::f32::consts::TAU;
            let phase = angle + p.x * 0.3;
            for angle in [angle, angle + std::f32::consts::FRAC_PI_2] {
                let side = Vec2::from_angle(angle).extend(0.0) * width;
                let tip_offset = Vec3::Z * height + side * (random(seed ^ 0x4f) - 0.5) * 0.5;
                let first = vertices.len() as u16;
                for (position, uv, tip) in [
                    (p - side * 0.5, [left, bottom], 0.0),
                    (p + side * 0.5, [right, bottom], 0.0),
                    (p + side * 0.5 + tip_offset, [right, top], 1.0),
                    (p - side * 0.5 + tip_offset, [left, top], 1.0),
                ] {
                    vertices.push(Vertex {
                        position: position.to_array(),
                        normal: Vec3::Z.to_array(),
                        uv0: uv,
                        uv1: [if air { flex * height * tip } else { 0.0 }, phase],
                        ..Vertex::default()
                    });
                }
                indices.extend([0, 1, 2, 0, 2, 3, 0, 2, 1, 0, 3, 2].map(|i| first + i));
            }
            if air && possible_habitat.is_none() && random(seed ^ 0xd1) > 0.83 {
                possible_habitat = Some(p + Vec3::Z * 0.7);
            }
        }
        count += tile.len();
        habitats.extend(possible_habitat);
        scene.draws.push(Draw {
            transform: Mat4::IDENTITY,
            vertices,
            indices,
            material: COVER_MATERIAL.into(),
            diffuse: texture,
            lightmap: None,
            normal: None,
            specular: None,
            relief: None,
            emissive: None,
            lit: true,
            influences: None,
            cutout: true,
            fade: true,
            keep_near: true,
            plant_wind: [0.0; 4],
            terrain: false,
            terrain_blend: None,
            surface: Surface::Opaque,
            water: Default::default(),
            eye: Default::default(),
            falloff: crate::scene::DEFAULT_FALLOFF,
            reflection: crate::scene::DEFAULT_REFLECTION,
            cast_shadow: false,
            receive_shadow: true,
        });
    }
    crate::profile::count("ground cover batches built", batches.len() as u32);
    crate::profile::count("ground cover plants built", count as u32);
    habitats
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CoverPlant {
    Grass,
    SeedGrass,
    Broadleaf,
    Fern,
}

impl CoverPlant {
    const ALL: [Self; 4] = [Self::Grass, Self::SeedGrass, Self::Broadleaf, Self::Fern];
    const TILE: u32 = 64;
    const PAD: u32 = 3;
    const WIDTH: u32 = Self::TILE * Self::ALL.len() as u32;

    fn size(self, seed: u32) -> (f32, f32, f32) {
        let (height, width, flex) = match self {
            Self::Grass => (0.40, 0.63, 0.37),
            Self::SeedGrass => (0.58, 0.53, 0.31),
            Self::Broadleaf => (0.34, 0.60, 0.23),
            Self::Fern => (0.50, 0.78, 0.30),
        };
        let scale = 0.62 + 0.62 * random(seed ^ 0x32);
        (
            height * scale,
            width * scale * (0.8 + 0.4 * random(seed ^ 0x65)),
            flex,
        )
    }

    fn uv(self) -> [f32; 4] {
        let start = (self as u32 * Self::TILE) as f32 + Self::PAD as f32;
        let span = (Self::TILE - 2 * Self::PAD) as f32;
        [
            start / Self::WIDTH as f32,
            Self::PAD as f32 / Self::TILE as f32,
            (start + span) / Self::WIDTH as f32,
            1.0 - Self::PAD as f32 / Self::TILE as f32,
        ]
    }

    fn paint(self, u: f32, v: f32) -> [u8; 4] {
        let mut stem = 0.0_f32;
        let mut leaf = 0.0_f32;
        let strands = match self {
            Self::Grass => 11,
            Self::SeedGrass => 8,
            Self::Broadleaf | Self::Fern => 4,
        };
        let edge = |distance: f32| (0.5 + 55.0 * distance).clamp(0.0, 1.0);
        let green = |base: [f32; 3], light| base.map(|c| (c * light) as u8);
        for i in 0..strands {
            let s = i as u32 + (self as u32) * 11;
            let spread = i as f32 / (strands - 1) as f32 - 0.5;
            let root = 0.50 + spread * 0.54 + (random(s ^ 31) - 0.5) * 0.06;
            let tall = 0.44 + 0.54 * random(s ^ 17);
            let lean = spread * 0.35 + (random(s ^ 25) - 0.5) * 0.16;
            let center = |t: f32| root + lean * t * t;
            let t = v / tall;
            let slope = if matches!(self, Self::Fern | Self::Broadleaf) {
                0.017
            } else {
                0.028
            };
            if t <= 1.0 {
                stem = stem.max(edge(slope * (1.0 - t * 0.85) - (u - center(t)).abs()));
            }
            match self {
                Self::Grass => {}
                Self::SeedGrass => {
                    let ellipse = Vec2::new((u - center(0.88)) / 0.018, (t - 0.88) / 0.115);
                    leaf = leaf.max((1.5 - ellipse.length_squared() * 1.4).clamp(0.0, 1.0));
                }
                Self::Fern | Self::Broadleaf => {
                    let fern = self == Self::Fern;
                    let pairs = if fern { 6 } else { 3 };
                    for k in 0..pairs {
                        let level = 0.36 + 0.6 * k as f32 / pairs as f32;
                        let length = (1.08 - level) * if fern { 0.21 } else { 0.30 };
                        let x = (u - center(level)).abs();
                        if x > length * 1.15 {
                            continue;
                        }
                        let lift = if fern { 0.53 } else { 0.25 };
                        let y = t - level - lift * x;
                        let radius = if fern { 0.038 } else { 0.083 };
                        let ellipse = Vec2::new((x / length - 0.47) * 2.0, y / radius);
                        leaf = leaf.max((1.35 - ellipse.length_squared() * 1.25).clamp(0.0, 1.0));
                    }
                }
            }
        }
        let light = 0.63 + 0.37 * v;
        let base = match self {
            Self::Grass => [145.0, 170.0, 74.0],
            Self::SeedGrass if leaf > stem => [173.0, 151.0, 87.0],
            Self::SeedGrass => [141.0, 148.0, 70.0],
            Self::Broadleaf => [126.0, 155.0, 67.0],
            Self::Fern => [103.0, 151.0, 59.0],
        };
        let [r, g, b] = green(base, light);
        [r, g, b, (stem.max(leaf) * 255.0) as u8]
    }
}

fn cover_texture() -> Texture {
    let tile = CoverPlant::TILE;
    let width = CoverPlant::WIDTH;
    let pad = CoverPlant::PAD as f32;
    let span = tile as f32 - 2.0 * pad;
    let mut rgba = Vec::with_capacity((width * tile * 4) as usize);
    for y in 0..tile {
        for plant in CoverPlant::ALL {
            for x in 0..tile {
                let u = (x as f32 + 0.5 - pad) / span;
                let v = 1.0 - (y as f32 + 0.5 - pad) / span;
                let mut pixel = plant.paint(u.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
                if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                    pixel[3] = 0;
                }
                rgba.extend(pixel);
            }
        }
    }
    Texture {
        name: COVER_MATERIAL.into(),
        width,
        height: tile,
        rgba,
        compressed: None,
    }
}

/// A small number of stable insects above grassy clearings and shallow banks.
pub fn prepare_insects(
    scene: &mut Scene,
    clearings: Vec<Vec3>,
    ground: &mut dyn FnMut(Vec3) -> Option<f32>,
    exposed: &mut dyn FnMut(Vec3) -> bool,
) {
    use crate::wind::{InsectHabitat, Leaves};

    let sunlight = scene
        .lighting
        .sun_color
        .dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let sun_height = scene.lighting.sun_to.z;
    let clearing_daylight =
        sunlight > 0.24 && sun_height > 0.23 && scene.lighting.fog_density < 0.065;
    let mut sites = BTreeMap::new();
    let cell = |p: Vec3| ((p.x / 18.0).floor() as i32, (p.y / 18.0).floor() as i32);
    if clearing_daylight {
        for position in clearings {
            sites.entry(cell(position)).or_insert(InsectHabitat {
                position,
                waterside: false,
            });
        }
    }
    if sunlight > 0.06 && sun_height > 0.0 {
        for draw in scene
            .draws
            .iter()
            .filter(|draw| draw.surface == Surface::Water)
        {
            for vertex in draw
                .vertices
                .iter()
                .step_by(draw.vertices.len().div_ceil(16).max(1))
            {
                let p = draw.transform.transform_point3(Vec3::from(vertex.position));
                if sites.get(&cell(p)).is_some_and(|site| site.waterside) {
                    continue;
                }
                if ground(p).is_some_and(|z| (p.z - z).abs() < 0.7) && exposed(p) {
                    sites.insert(
                        cell(p),
                        InsectHabitat {
                            position: p + Vec3::Z * 0.49,
                            waterside: true,
                        },
                    );
                }
            }
        }
    }
    if sites.is_empty() {
        return;
    }
    let leaves = scene.wind_leaves.get_or_insert_with(|| Leaves {
        texture: scene.textures.len(),
        sources: Vec::new(),
        insects: Vec::new(),
    });
    let atlas = crate::wind::leaf_texture(true);
    if let Some(old) = scene.textures.get_mut(leaves.texture) {
        *old = atlas;
    } else {
        scene.textures.push(atlas);
    }
    leaves.insects = sites.into_values().collect();
    crate::profile::count("insect habitats built", leaves.insects.len() as u32);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grass_stays_off_the_painted_path() {
        let texel = |pixel: [u8; 4]| Image {
            width: 1,
            height: 1,
            pixels: pixel.to_vec(),
        };
        let codes = texel([0, 34, 255, 0]);
        let empty = texel([0; 4]);
        let tiles = [0.0, 0.9, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let density = |stone, grass| {
            let weight = texel([stone, grass, 0, 0]);
            cover_density(Vec2::splat(0.5), &tiles, [&codes, &weight, &empty])
        };
        assert_eq!(density(255, 0), 0.0);
        assert_eq!(density(125, 130), 0.0);
        assert!(density(65, 190) > 0.0);
        assert!(density(0, 255) > density(65, 190));
    }
}
