//! Shared outdoor gusts and sparse airborne leaf sprites.

use std::sync::atomic::{AtomicBool, Ordering};

use glam::{Vec2, Vec3};
use render::model_dragonage::Emitter;

use crate::camera::Camera;
use crate::particles::{billboard_basis, ParticleBatch, ParticleBlend, ParticleVertex};
use crate::scene::{Draw, Texture};

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// A world-space horizontal wind. The area name seeds it so revisiting the same map keeps its
/// prevailing direction. The time source is shared by the vegetation and ambient particles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wind {
    direction: Vec2,
    phase: f32,
    traveling: bool,
}

impl Wind {
    pub const CALM: Self = Self {
        direction: Vec2::ZERO,
        phase: 0.0,
        traveling: false,
    };

    pub fn for_area(environment: &str) -> Self {
        let seed = environment.bytes().fold(2_166_136_261_u32, |hash, byte| {
            (hash ^ u32::from(byte.to_ascii_lowercase())).wrapping_mul(16_777_619)
        });
        let angle = std::f32::consts::TAU * ((seed >> 8) as f32 / 16_777_216.0);
        Self {
            direction: Vec2::from_angle(angle),
            phase: std::f32::consts::TAU * ((seed & 255) as f32 / 256.0),
            traveling: false,
        }
    }

    pub fn with_traveling_gusts(mut self) -> Self {
        self.traveling = self.direction != Vec2::ZERO;
        self
    }

    pub(crate) fn traveling(self) -> bool {
        self.traveling
    }

    pub(crate) fn spatial_params(self) -> [f32; 4] {
        [self.direction.x, self.direction.y, self.phase, f32::from(self.traveling)]
    }

    fn gust_at(self, position: Vec2, time: f32) -> f32 {
        if !self.traveling {
            return 1.0;
        }
        let phase = position.dot(self.direction * 0.24 + self.direction.perp() * 0.072)
            - time * 0.9 + self.phase;
        let wave = 0.5 + 0.5 * phase.cos();
        0.52 + 1.65 * wave.powi(4)
    }

    pub fn velocity_at(self, position: Vec3, time: f64) -> Vec2 {
        self.velocity(time) * self.gust_at(position.truncate(), time as f32)
    }

    /// Velocity in metres per second. The sine terms also have a closed-form integral for
    /// leaves, so a leaf slides smoothly along its trajectory even as the wind changes.
    pub fn velocity(self, time: f64) -> Vec2 {
        if self == Self::CALM {
            return Vec2::ZERO;
        }
        let t = time as f32;
        self.direction
            * (1.04 + 0.46 * (0.59 * t + self.phase).sin() + 0.23 * (0.23 * t - self.phase).sin())
            + self.direction.perp() * (0.19 * (0.37 * t + self.phase).sin())
    }

    fn displacement(self, time: f32, age: f32) -> Vec2 {
        let integral = |rate: f32, phase: f32| {
            ((rate * (time - age) + phase).cos() - (rate * time + phase).cos()) / rate
        };
        self.direction
            * (1.04 * age + 0.46 * integral(0.59, self.phase) + 0.23 * integral(0.23, -self.phase))
            + self.direction.perp() * (0.19 * integral(0.37, self.phase))
    }
}

// Model materials distinguish the flexible plant from a planter, basket,
// wall vine or moss decal. These material families are used by both layout
// props and interactable plants in the installed campaign.
fn plant_flex(material: &str) -> Option<f32> {
    let has = |names: &[&str]| names.iter().any(|name| material.eq_ignore_ascii_case(name));
    if material.eq_ignore_ascii_case("prp_plantleafs") {
        Some(0.21)
    } else if has(&["shrub1", "shrub1frond", "shrub1leaves", "plc_tomatoplant01", "prp_tomatoplant01"]) {
        Some(0.10)
    } else if has(&["flowerwild_01", "plc_flowerbunch01", "prp_flowerbunch01"]) {
        Some(0.19)
    } else if has(&["plc_plant01", "plc_plant02", "plc_plant03", "prp_plant01", "prp_plant02", "prp_plant03"]) {
        Some(0.17)
    } else if material.get(..13).is_some_and(|prefix| {
        prefix.eq_ignore_ascii_case("plc_herbalism") || prefix.eq_ignore_ascii_case("prp_herbalism")
    }) && matches!(material.get(13..), Some("01_02" | "03_04" | "05_06" | "07_08" | "09_10")) {
        Some(0.18)
    } else {
        None
    }
}

/// Give every flexible mesh in a placed plant the same root plane. Separate
/// stems and leaves then stay attached, and lightmap UVs and render passes are unchanged.
pub(crate) fn prepare_authored_plants(draws: &mut [Draw], sheltered: &mut dyn FnMut(Vec3) -> bool) {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for draw in draws.iter().filter(|draw| draw.influences.is_none() && plant_flex(&draw.material).is_some()) {
        for v in &draw.vertices {
            let world = draw.transform.transform_point3(v.position.into());
            min = min.min(world);
            max = max.max(world);
        }
    }
    let height = max.z - min.z;
    if !height.is_finite() || height <= 0.05 {
        return;
    }
    let root = ((min + max) * 0.5).with_z(min.z);
    if sheltered(root + Vec3::Z * height * 0.45) {
        return;
    }
    let phase = (root.x * 0.37 + root.y * 0.73).rem_euclid(std::f32::consts::TAU);
    for draw in draws {
        if let Some(flex) = plant_flex(&draw.material).filter(|_| draw.influences.is_none()) {
            draw.plant_wind = [
                root.z - draw.transform.w_axis.z,
                1.0 / height,
                (height * flex).min(0.16),
                phase,
            ];
        }
    }
}

/// Only consider continuously placed environment effects. Material names and textures are
/// shared by spell VFX, so the model and emitter flags are part of the classification.
pub(crate) fn response(emitter: &Emitter, model: &str, node: &str, diffuse: &str) -> f32 {
    if emitter.burst
        || emitter.inheritance != 0
        || emitter.follow_path
        || emitter.physics
        || emitter.physics_spawn
        || emitter.link_particles
        || emitter.target_attraction != 0.0
        || emitter.splat != [0.0; 2]
        || !emitter.mesh_model.is_empty()
    {
        return 0.0;
    }

    let model = model.to_ascii_lowercase();
    if ["fxa_", "fxc_", "fxm_", "fxp_"]
        .iter()
        .any(|p| model.starts_with(p))
        || model.contains("tainting_fog")
    {
        return 0.0;
    }
    let names = [
        model,
        node.to_ascii_lowercase(),
        emitter.material.to_ascii_lowercase(),
        diffuse.to_ascii_lowercase(),
    ];
    let has = |token: &str| names.iter().any(|name| name.contains(token));
    let response: f32 = if has("leaf") || has("leaves") {
        1.0
    } else if has("mist") || has("fog") {
        0.18
    } else if has("smok") && !has("dust") {
        0.42
    } else {
        0.0
    };
    // Very long-lived sheets can drift, but stay near where level artists placed them.
    response.min(6.0 / (emitter.life + emitter.life_range.abs()).max(1.0))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Leaves {
    pub texture: usize,
    pub sources: Vec<Vec3>,
    /// Insects share the small particle atlas and the wind clock.
    pub insects: Vec<InsectHabitat>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InsectHabitat {
    pub position: Vec3,
    pub waterside: bool,
}


/// A small original leaf silhouette. The particle shader supplies opacity and autumnal tint.
pub(crate) fn leaf_texture(insects: bool) -> Texture {
    const SIZE: u32 = 24;
    let width = if insects { SIZE * 2 } else { SIZE };
    let mut rgba = Vec::with_capacity((4 * width * SIZE) as usize);
    for row in 0..SIZE {
        for col in 0..SIZE {
            let x = (2.0 * col as f32 + 1.0) / SIZE as f32 - 1.0;
            let y = (2.0 * row as f32 + 1.0) / SIZE as f32 - 1.0;
            let taper = (1.0 - (x / 0.92).powi(2)).max(0.0).powf(0.8);
            let edge = 0.62 * taper - (y - 0.14 * x * x).abs();
            let alpha = (edge * 12.0 + 0.5).clamp(0.0, 1.0);
            let vein = y.abs() < 0.06;
            rgba.extend_from_slice(&[if vein { 230 } else { 185 }, 162, 94, (255.0 * alpha) as u8]);
        }
        if insects {
            for col in 0..SIZE {
                let x = (2.0 * col as f32 + 1.0) / SIZE as f32 - 1.0;
                let y = (2.0 * row as f32 + 1.0) / SIZE as f32 - 1.0;
                let wing = x.abs();
                let top = ((wing - 0.39) * 1.81).powi(2) + ((y + 0.17 + wing * 0.38) * 2.36).powi(2);
                let bottom = ((wing - 0.30) * 2.9).powi(2) + ((y - 0.23) * 2.5).powi(2);
                let alpha = ((1.0 - top.min(bottom)) * 3.5).clamp(0.0, 1.0);
                rgba.extend_from_slice(&[243, if wing > 0.57 { 193 } else { 219 }, 155, (255.0 * alpha) as u8]);
            }
        }
    }
    Texture {
        name: "<wind leaf>".into(),
        width,
        height: SIZE,
        rgba,
        compressed: None,
    }
}

impl Leaves {
    pub fn batch(&self, wind: Wind, time: f64, camera: &Camera, texture: usize) -> ParticleBatch {
        let (right, up) = billboard_basis(camera.forward());
        let mut vertices = Vec::new();
        let t = time as f32;
        let leaves_uv = if self.insects.is_empty() { 1.0 } else { 0.5 };
        let atlas_inset = if leaves_uv == 0.5 { 1.0 / 96.0 } else { 0.0 };
        for &source in &self.sources {
            let distance = source.distance_squared(camera.eye);
            if distance >= 32.0 * 32.0 {
                continue;
            }
            let fade = ((32.0 * 32.0 - distance) / 440.0).min(1.0);
            let seed = source.x * 0.634 + source.y * 0.281;
            for i in 0..3 {
                let phase = seed + 2.399_963 * i as f32;
                let age = (t + phase * 3.1).rem_euclid(7.8 + i as f32 * 0.8);
                if !(0.0..5.2).contains(&age) {
                    continue;
                }
                let gust = wind.gust_at(source.truncate(), t - age * 0.5);
                let shed = if wind.traveling() { (0.42 + 0.54 * gust).min(1.0) } else { 1.0 };
                let opacity = age.min(1.0) * ((5.2 - age) * 1.3).min(1.0) * fade * 0.66 * shed;
                let sway = Vec2::from_angle(phase) * (0.85 + 0.28 * (3.1 * age + phase).sin());
                let pos = source + (sway + wind.displacement(t, age) * gust).extend(-0.27 * age);
                let (s, c) = (2.4 * age + phase).sin_cos();
                let x = (right * c + up * s) * 0.074;
                let y = (up * c - right * s) * (0.008 + 0.035 * (age * 4.2 + phase).cos().abs());
                let corners = [pos - x - y, pos + x - y, pos + x + y, pos - x + y];
                let uv = [[atlas_inset, 1.0], [leaves_uv - atlas_inset, 1.0],
                    [leaves_uv - atlas_inset, 0.0], [atlas_inset, 0.0]];
                let color = [0.92, 0.70 + 0.16 * c, 0.47, opacity];
                vertices.extend([0, 1, 2, 0, 2, 3].map(|j| ParticleVertex {
                    position: corners[j].to_array(),
                    uv: uv[j],
                    color,
                }));
            }
        }
        for habitat in self.insects.iter().filter(|h| {
            h.position.distance_squared(camera.eye) < 19.0 * 19.0
        }).take(24) {
            let centre = habitat.position;
            let seed = centre.x * 0.78 - centre.y * 0.42;
            let clock = t + seed * 13.9;
            let air = wind.velocity_at(centre, time);
            let calm = (1.0 - (air.length() - 1.05) * 0.8).clamp(0.0, 1.0);
            let flight = (0.5 + 0.5 * (clock * 0.31).sin()).powi(2);
            let opacity = calm * flight * (1.0 - (centre.distance(camera.eye) - 10.0) / 9.0).min(1.0);
            if opacity < 0.08 {
                continue;
            }
            let (radius, speed, size, tint) = if habitat.waterside {
                (0.58, 1.24, 0.035, [0.92, 0.84, 0.64, opacity])
            } else {
                (1.28, 0.62, 0.061, [0.98, 0.91, 0.73, opacity])
            };
            let phase = clock * speed;
            let drift = (Vec2::new(phase.cos(), (phase * 0.81).sin()) * radius + air * 0.17)
                .extend((phase * 1.53).sin() * 0.26);
            let p = centre + drift;
            let wing = size * (0.23 + 0.77 * (clock * 27.0).sin().abs());
            let [x, y] = [right * wing + up * size * 0.08, up * size * 0.73];
            let corners = [p - x - y, p + x - y, p + x + y, p - x + y];
            let uv = [[0.51, 1.0], [0.99, 1.0], [0.99, 0.0], [0.51, 0.0]];
            vertices.extend([0, 1, 2, 0, 2, 3].map(|i| ParticleVertex {
                position: corners[i].to_array(), uv: uv[i], color: tint,
            }));
        }
        ParticleBatch {
            texture,
            blend: ParticleBlend::Alpha,
            vertices,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gust_bands_move_through_world_space() {
        let wind = Wind::for_area("woods").with_traveling_gusts();
        let shifted = wind.direction * (0.9 / 0.24);
        assert!((wind.gust_at(Vec2::ZERO, 0.0) - wind.gust_at(shifted, 1.0)).abs() < 0.001);
        assert!((wind.gust_at(Vec2::ZERO, 0.0) - wind.gust_at(shifted * 3.0, 0.0)).abs() > 0.05);
        assert_eq!(Wind::CALM.with_traveling_gusts().velocity_at(Vec3::ONE, 10.0), Vec2::ZERO);
    }

    #[test]
    fn leaf_drift_matches_the_shared_air_velocity() {
        let wind = Wind::for_area("woods");
        assert_eq!(wind, Wind::for_area("WOODS"));
        assert_eq!(Wind::CALM.velocity(100.0), Vec2::ZERO);
        for time in [0.0, 1.0, 20.0, 91.0] {
            let instantaneous = wind.displacement(time, 0.01) / 0.01;
            assert!((instantaneous - wind.velocity(f64::from(time))).length() < 0.005);
        }
    }
}
