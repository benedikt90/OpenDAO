//! Weather-driven wetness on exposed, opaque scenery. Roofs are projected once in world space.

use std::sync::atomic::{AtomicBool, Ordering};

use glam::{Vec2, Vec3};

use crate::scene::{Scene, Surface};

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// The game's environmental rain effects. Spell storms and other falling particles are excluded.
pub fn rain_rate(model: &str) -> f32 {
    let name = model.rsplit_once('.')
        .filter(|(_, extension)| extension.eq_ignore_ascii_case("mmh"))
        .map_or(model, |(name, _)| name);
    [
        ("fxe_rain_light_p", 0.46),
        ("fxe_rain_heavy_p", 1.0),
        ("fxm_rain_heavy_p", 1.0),
        ("fxe_bm_rain_p", 0.75),
        ("fxe_lel_rain_p", 0.65),
    ]
    .into_iter()
    .find_map(|(rain, amount)| name.eq_ignore_ascii_case(rain).then_some(amount))
    .unwrap_or(0.0)
}

/// A steady area emitter has already soaked the ground. Cue-driven rain wets it over a few seconds
/// and leaves a much slower drying tail after the effect's last phase.
pub fn advance(previous: f32, rain: f32, dt: f32) -> f32 {
    let seconds = if rain > previous { 2.4 } else { 25.0 };
    rain + (previous - rain) * (-dt.max(0.0) / seconds).exp()
}

pub(crate) fn diagnostic_amount() -> Option<f32> {
    static OVERRIDE: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        std::env::var("ORIGINS_WETNESS_DIAGNOSTIC")
            .ok()?
            .parse::<f32>()
            .ok()
            .filter(|amount| amount.is_finite())
            .map(|amount| amount.clamp(0.0, 1.0))
    })
}

/// For each cell's centre, the highest solid surface, its two slopes in cell units, and validity.
/// Reconstructing the plane keeps sloped roofs and ground from mistakenly sheltering themselves.
#[derive(Debug, PartialEq)]
pub struct RoofMap {
    pub(crate) origin: Vec2,
    pub(crate) inverse_cell: f32,
    pub(crate) size: [u32; 2],
    pub(crate) cells: Vec<[f32; 4]>,
}

impl RoofMap {
    pub(crate) fn covers(&self, p: Vec3) -> bool {
        let sample = (p.truncate() - self.origin) * self.inverse_cell;
        let cell = sample.floor();
        if !cell.cmpge(Vec2::ZERO).all()
            || cell.x >= self.size[0] as f32
            || cell.y >= self.size[1] as f32
        {
            return false;
        }
        let [height, dx, dy, valid] = self.cells[(cell.y as u32 * self.size[0] + cell.x as u32) as usize];
        valid > 0.0 && p.z + 0.05 < height + Vec2::new(dx, dy).dot(sample - cell - 0.5)
    }

    pub(crate) fn upload(&self, gpu: &crate::gpu::Gpu) -> wgpu::Texture {
        let [width, height] = self.size;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("rain shelter height and slopes"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            texture.as_image_copy(),
            bytemuck::cast_slice(&self.cells),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 16),
                rows_per_image: Some(height),
            },
            size,
        );
        texture
    }

    fn new(lo: Vec2, hi: Vec2) -> Option<Self> {
        let span = hi - lo;
        if !span.is_finite() || span.min_element() <= 0.0 {
            return None;
        }
        let cell = (span.max_element() / 512.0).max(0.5);
        let inverse_cell = cell.recip();
        let size = (span * inverse_cell).ceil().as_uvec2().max(glam::UVec2::ONE);
        Some(Self {
            origin: lo,
            inverse_cell,
            size: size.to_array(),
            cells: vec![[0.0; 4]; (size.x * size.y) as usize],
        })
    }

    fn project(&mut self, world: [Vec3; 3]) {
        let [a, b, c] = world.map(|p| (p.truncate() - self.origin) * self.inverse_cell);
        let u = b - a;
        let v = c - a;
        let area = u.perp_dot(v);
        if !area.is_finite() || area.abs() < 1e-5 {
            return;
        }
        let zu = world[1].z - world[0].z;
        let zv = world[2].z - world[0].z;
        let slope = Vec2::new(zu * v.y - zv * u.y, zv * u.x - zu * v.x) / area;
        // Ignore mostly vertical walls. Very steep faces contribute negligible horizontal shelter,
        // and extrapolating them within a cell can place its reconstructed ceiling far above it.
        if !slope.is_finite() || slope.length_squared() > (3.0 / self.inverse_cell).powi(2) {
            return;
        }
        let start = a.min(b).min(c).floor().max(Vec2::ZERO).as_uvec2();
        let end = a.max(b).max(c).ceil().min(Vec2::from_array(self.size.map(|x| x as f32))).as_uvec2();
        let inverse_area = area.recip();
        for y in start.y..end.y {
            for x in start.x..end.x {
                let delta = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - a;
                let s = delta.perp_dot(v) * inverse_area;
                let t = u.perp_dot(delta) * inverse_area;
                if s < -1e-4 || t < -1e-4 || s + t > 1.0001 {
                    continue;
                }
                let height = world[0].z + slope.dot(delta);
                let texel = &mut self.cells[(y * self.size[0] + x) as usize];
                if texel[3] == 0.0 || height > texel[0] {
                    *texel = [height, slope.x, slope.y, 1.0];
                }
            }
        }
    }
}

/// Include opaque scenery, even untextured collision-like meshes or roofs without shadow flags.
/// Excluding skinned meshes and foliage prevents actors and individual leaves from sheltering the soil.
pub fn prepare(scene: &mut Scene, extent: Option<([f32; 2], [f32; 2])>) {
    let (lo, hi) = extent.map_or_else(
        || (scene.bounds.min.truncate(), scene.bounds.max.truncate()),
        |(lo, hi)| (Vec2::from_array(lo) - 12.0, Vec2::from_array(hi) + 12.0),
    );
    let Some(mut roof) = RoofMap::new(lo, hi) else {
        return;
    };
    let mut lower_lod = vec![false; scene.draws.len()];
    for (_, low, _) in &scene.terrain_lod {
        lower_lod[low.clone()].fill(true);
    }
    for (draw, is_low) in scene.draws.iter().zip(lower_lod) {
        if is_low
            || draw.influences.is_some()
            || draw.surface != Surface::Opaque
            || draw.cutout
            || draw.fade
            || (!draw.terrain && draw.lightmap.is_none() && !draw.cast_shadow)
        {
            continue;
        }
        let points: Vec<_> = draw
            .vertices
            .iter()
            .map(|v| draw.transform.transform_point3(Vec3::from(v.position)))
            .collect();
        for tri in draw.indices.as_chunks::<3>().0 {
            roof.project(tri.map(|i| points[i as usize]));
        }
    }
    scene.wet_roof = Some(std::sync::Arc::new(roof));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wetness_follows_rain_and_drains_slowly() {
        assert_eq!(rain_rate("FXE_RAIN_HEAVY_P.MMH"), 1.0);
        assert_eq!(rain_rate("fxa_storm_area_p"), 0.0);
        assert_eq!(rain_rate("fxe_grain_dust"), 0.0);
        // A splash emitter alone does not establish area rain.
        assert_eq!(rain_rate("fxe_lel_rain_drops_p"), 0.0);
        assert_eq!(advance(0.0, 0.0, 2.0), 0.0);
        let soaked = advance(0.0, 1.0, 6.0);
        assert!(soaked > 0.9 && soaked < 1.0);
        let receding = advance(soaked, 0.0, 3.0);
        assert!(receding > 0.8 && receding < soaked);
        assert!(advance(receding, 0.0, 120.0) < 0.01);
        assert!((advance(advance(0.0, 1.0, 2.0), 1.0, 4.0) - soaked).abs() < 1e-6);
    }

    #[test]
    fn a_roof_covers_its_own_footprint_and_keeps_its_slope() {
        let mut roof = RoofMap::new(Vec2::ZERO, Vec2::splat(4.0)).unwrap();
        roof.project([[0.0, 0.0, 1.0], [4.0, 0.0, 1.0], [0.0, 4.0, 1.0]].map(Vec3::from_array));
        roof.project([[0.0, 0.0, 3.0], [2.0, 0.0, 4.0], [0.0, 2.0, 3.0]].map(Vec3::from_array));
        assert_eq!(roof.cells[0], [3.125, 0.25, 0.0, 1.0]);
        assert_eq!(roof.cells[4], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(roof.cells[63], [0.0; 4]);
        assert!(roof.covers(Vec3::new(0.4, 0.4, 2.0)));
        assert!(!roof.covers(Vec3::new(0.4, 0.4, 3.2)));
        assert!(!roof.covers(Vec3::new(2.4, 0.4, 2.0)));
    }
}
