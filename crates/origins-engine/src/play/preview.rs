//! Project ability footprints and candidate marks through the world depth test.
use super::{InstanceKind, Play};
use glam::{Vec2, Vec3};
use viewer::{
    particles::{ParticleBatch, ParticleVertex},
    scene::Texture,
    window::Live,
};

struct Area {
    origin: Vec3,
    radius: f32,
    heading: f32,
    half: f32,
}
impl Area {
    fn inside(&self, p: Vec3) -> bool {
        let d = (p - self.origin).truncate();
        d.length_squared() <= self.radius * self.radius
            && (d.length_squared() < 1e-6
                || d.normalize().dot(Vec2::from_angle(self.heading)) >= self.half.cos())
    }
    fn edges(&self, mut draw: impl FnMut(Vec3, Vec3)) {
        let at = |i| {
            self.origin
                + Vec2::from_angle(self.heading + self.half * (i as f32 / 32. - 1.)).extend(0.)
                    * self.radius
        };
        for i in 0..64 {
            draw(at(i), at(i + 1))
        }
        if self.half < std::f32::consts::PI {
            for side in [0, 64] {
                for i in 0..24 {
                    draw(
                        self.origin.lerp(at(side), i as f32 / 24.),
                        self.origin.lerp(at(side), (i + 1) as f32 / 24.),
                    )
                }
            }
        }
    }
}
impl Play {
    pub(super) fn footprint(
        &mut self,
        live: &Live<'_>,
        point: [f32; 3],
        radius: f32,
    ) -> ParticleBatch {
        let mut batch = ParticleBatch::default();
        let lead = self.lead();
        let Some(start) = self.world.object(lead).map(|o| Vec3::from(o.position)) else {
            return batch;
        };
        let point = Vec3::from(point);
        let dir = (point - start).truncate();
        let mut area = Area {
            origin: point,
            radius,
            heading: dir.to_angle(),
            half: std::f32::consts::PI,
        };
        let mut valid = true;
        if let Some(id) = self.targeting {
            if self.world.ability_script(id).contains("cone") {
                area.origin = start;
                area.half = 0.5 * radius.clamp(1., 179.).to_radians();
                area.radius = self.world.ability_row(id, "AOE_Param2");
            }
            valid = dir.length() <= self.world.ability_reach(id)
                && self.world.line_clear(
                    (start + Vec3::Z).to_array(),
                    (point + Vec3::Z * 0.45).to_array(),
                );
        }
        if !(0.01..=100.).contains(&area.radius) {
            return batch;
        }
        let contrast = crate::options_file::flag("GameOptions.HighContrast", false);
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
        let mut stroke = |a: Vec3, b: Vec3, color| {
            let n =
                (a - b).cross(Vec3::Z).normalize_or_zero() * if contrast { 0.085 } else { 0.045 };
            for p in [a + n, a - n, b + n, b + n, a - n, b - n] {
                batch.vertices.push(ParticleVertex {
                    position: p.to_array(),
                    color,
                    ..Default::default()
                })
            }
        };
        let color = if !valid {
            [1., 0.48, 0.04, 1.]
        } else if contrast {
            [1.; 4]
        } else {
            [0.3, 0.87, 1., 0.9]
        };
        let floor = self.world.area_collision();
        let project = |mut p: Vec3| {
            if let Some(h) = floor
                .and_then(|c| c.floor_height(p.x, p.y, p.z + 1.6))
                .filter(|h| (*h - p.z).abs() < 1.6)
            {
                p.z = h;
            }
            p + Vec3::Z * 0.055
        };
        area.edges(|a, b| {
            let (a, b) = (project(a), project(b));
            if (a.z - b.z).abs() < 0.55 {
                stroke(a, b, color)
            }
        });
        for t in &self.tracked {
            if !matches!(
                t.kind,
                InstanceKind::Hero | InstanceKind::Follower(_) | InstanceKind::Creature(_)
            ) {
                continue;
            }
            let id = t.object;
            let Some(p) = self
                .world
                .object(id)
                .filter(|o| o.active && !o.static_creature)
                .map(|o| Vec3::from(o.position))
            else {
                continue;
            };
            if !area.inside(p)
                || (p.z - area.origin.z).abs() > 2.
                || self.world.is_dead(id)
                || !self.world.creature_can_be_targeted(id)
                || self.world.is_cutscene_hidden(id)
                || self.world.creature_alpha(id) <= 0.
            {
                continue;
            }
            let color = if !self.world.line_of_sight(lead, id) {
                [0.62, 0.62, 0.62, 0.8]
            } else if self.world.is_hostile_to(lead, id) {
                [1., 0.16, 0.08, 1.]
            } else {
                [0.26, 1., 0.35, 1.]
            };
            let p = p + Vec3::Z * 0.08;
            for axis in [Vec3::X, Vec3::Y] {
                stroke(p - axis * 0.31, p + axis * 0.31, color)
            }
        }
        batch
    }
}
#[test]
fn cone_excludes_behind_and_side() {
    let a = Area {
        origin: Vec3::ZERO,
        radius: 10.,
        heading: 0.,
        half: 17.5f32.to_radians(),
    };
    assert!(a.inside(Vec3::X * 9.));
    assert!(!a.inside(Vec3::X * 11.));
    assert!(!a.inside(Vec3::Y));
    assert!(!a.inside(-Vec3::X));
}
