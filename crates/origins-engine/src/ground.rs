//! Contact effects use the simulation clock, so pauses freeze them. Water is queried
//! against placed triangles, not an infinite plane at the area's dominant elevation.
use glam::Vec3;
use viewer::{
    scene::{Scene, Surface, Texture},
    particles::{ParticleBatch, ParticleVertex},
    features::*,
    window::Live,
    gpu::Interactions,
};
pub fn enabled() -> bool {
    STEP_RIPPLES.on() || FOOTPRINTS.on() || STEP_FOLEY.on() || BRUSH_PLANTS.on()
}
#[derive(Default)]
pub struct Ground {
    water: std::collections::HashMap<(i32, i32), Vec<[Vec3; 3]>>,
    contacts: std::collections::VecDeque<Contact>,
}
struct Contact {
    p: Vec3,
    forward: Vec3,
    start: f32,
    opacity: f32,
    water: bool,
}
fn cell(p: Vec3) -> (i32, i32) {
    ((p.x / 4.).floor() as i32, (p.y / 4.).floor() as i32)
}
fn height([a, b, c]: [Vec3; 3], p: Vec3) -> Option<f32> {
    let (u, v, w) = ((b - a).truncate(), (c - a).truncate(), (p - a).truncate());
    let det = u.perp_dot(v);
    if det.abs() < 1e-6 {
        return None;
    }
    let x = w.perp_dot(v) / det;
    let y = u.perp_dot(w) / det;
    let h = a.z + x * (b.z - a.z) + y * (c.z - a.z);
    (x >= 0. && y >= 0. && x + y <= 1. && (-0.05..0.75).contains(&(h - p.z))).then_some(h)
}
impl Ground {
    pub fn load(&mut self, scene: &Scene, same: bool) {
        if !same {
            self.contacts.clear()
        }
        self.water.clear();
        if !(STEP_RIPPLES.on() || STEP_FOLEY.on() || FOOTPRINTS.on()) {
            return;
        }
        for d in scene
            .draws
            .iter()
            .filter(|d| matches!(d.surface, Surface::Water))
        {
            for t in d.indices.chunks_exact(3) {
                if t.iter().any(|&i| i as usize >= d.vertices.len()) {
                    continue;
                }
                let tri = [t[0], t[1], t[2]].map(|i| {
                    d.transform
                        .transform_point3(Vec3::from(d.vertices[i as usize].position))
                });
                let (x, y) = cell(tri[0].min(tri[1]).min(tri[2]));
                let (u, v) = cell(tri[0].max(tri[1]).max(tri[2]));
                if u.saturating_sub(x) > 128 || v.saturating_sub(y) > 128 {
                    continue;
                }
                for i in x..=u {
                    for j in y..=v {
                        self.water.entry((i, j)).or_default().push(tri);
                    }
                }
            }
        }
    }
    pub fn step(
        &mut self,
        mut p: Vec3,
        forward: Vec3,
        left: bool,
        now: f32,
        material: u32,
        soft: bool,
        wet: f32,
    ) -> f32 {
        p += forward.cross(Vec3::Z) * if left { -0.10 } else { 0.10 };
        let h = self
            .water
            .get(&cell(p))
            .and_then(|tris| tris.iter().find_map(|&t| height(t, p)));
        let water = h.is_some() || matches!(material, 7 | 8);
        if let Some(z) = h {
            p.z = z
        }
        if if water {
            STEP_RIPPLES.on()
        } else {
            FOOTPRINTS.on() && (soft || wet > 0.22)
        } {
            if self.contacts.len() >= 64 {
                self.contacts.pop_front();
            }
            self.contacts.push_back(Contact {
                p,
                forward,
                start: now,
                opacity: if soft { 0.24 + wet * 0.22 } else { wet * 0.24 },
                water,
            });
            viewer::profile::count("ground contacts", 1);
        }
        if water {
            1.
        } else {
            wet * 0.5
        }
    }
    pub fn present(&mut self, live: &Live<'_>, now: f32, mut data: Interactions) {
        self.contacts
            .retain(|c| (0.0..if c.water { 1. } else { 6. }).contains(&(now - c.start)));
        let mut batch = ParticleBatch::default();
        let mut rings = data.rings.iter_mut();
        for c in self.contacts.iter().rev() {
            let age = now - c.start;
            if c.water {
                if let Some(r) = rings.next() {
                    *r = [c.p.x, c.p.y, c.p.z, age.max(0.001)];
                }
                continue;
            }
            let alpha = c.opacity * (1. - age / 6.);
            let side = c.forward.cross(Vec3::Z);
            for (offset, r, w) in [(0.05, 0.075, 0.057), (-0.071, 0.043, 0.046)] {
                let center = c.p + Vec3::Z * 0.018 + c.forward * offset;
                let edge = |i| {
                    let (s, t) = (i as f32 * std::f32::consts::TAU / 10.).sin_cos();
                    center + c.forward * r * s + side * t * w
                };
                for i in 0..10 {
                    for (p, a) in [
                        (center, alpha),
                        (edge(i), alpha * 0.35),
                        (edge(i + 1), alpha * 0.35),
                    ] {
                        batch.vertices.push(ParticleVertex {
                            position: p.to_array(),
                            color: [0.045, 0.029, 0.018, a],
                            ..Default::default()
                        });
                    }
                }
            }
        }
        live.renderer.interactions(data);
        if !batch.vertices.is_empty() {
            batch.texture = live.renderer.effect_texture(
                live.gpu,
                &Texture {
                    name: "opendao_footprint".into(),
                    width: 1,
                    height: 1,
                    rgba: vec![255; 4],
                    compressed: None,
                },
            );
            live.renderer.add_overlay(batch);
        }
    }
}
#[test]
fn water_is_local_and_height_limited() {
    let t = [Vec3::ZERO, Vec3::X, Vec3::Y];
    assert_eq!(height(t, Vec3::new(0.2, 0.3, -0.25)), Some(0.));
    assert_eq!(height(t, Vec3::new(0.9, 0.9, 0.)), None);
    assert_eq!(height(t, Vec3::Z), None);
    assert_eq!(height(t, -Vec3::Z), None);
}
