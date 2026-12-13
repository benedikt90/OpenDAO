//! Particle emitters: the CPU simulation of the MMH emitters, and the draw of their particles.
//!
//! An [`Emitter`] is one `NodeEmit*` node (see `render::model_dragonage::Emitter`) placed in the
//! world. While it is birthing it creates particles at its birth rate. Each particle lives for its
//! life and is drawn as a billboard quad whose size and colour follow the emitter's age map.
//!
//! The rules are those of the game's `DAOrigins.exe` (pass 216, decompiled): a particle is born at
//! the emitter's origin moving along its +Z axis (`FUN_0053f980`), the direction turned by the
//! spawn spread (degrees about the emitter's X and Y) and the speed `initial_speed +- range`. Each
//! step the velocity gains `v * acceleration * dt` (a rate, not a push) and the world (or object
//! space) acceleration times `dt`, the position gains the velocity times `dt` and gravity
//! (-9.8 m/s^2 times the multiplier) as `0.5 g (t^2 - (t - dt)^2)` (`FUN_0057bf30`). The movement
//! spread turns the velocity about the emitter's X and Y at a rate of events per second
//! (`FUN_0057c340`). The quad's half width is the age map's scale times the emitter's scale
//! multiplier times `1 + signed_random * scale_range`, its colour the age map's times the colour
//! multiplier (`FUN_00550860`, `FUN_005607c0`; the scale is the quad's half extent). A particle of an emitter with inheritance follows
//! the emitter when it moves.
//!
//! Follow-path, collision and spawn volumes are partial. Optional outdoor wind advects
//! eligible placed emitters as a separate velocity. Age maps are interpolated linearly.
//!
//! [`Layers`] is what a frame adds to a scene: the particle batches and the point lights of the
//! effects. The GPU side (the pipelines and the draw) is at the end of this file.

use std::cell::RefCell;
use std::collections::HashMap;

use glam::{Mat4, Quat, Vec2, Vec3};
use render::model_dragonage::{AgeKey, Emitter as EmitterParams};

use crate::gpu::{Gpu, Renderer};
use crate::scene::{PointLightSource, Texture};

/// The most particles one emitter keeps alive.
pub const MAX_PARTICLES: usize = 256;
/// The width and height of a particle when its emitter has no age map, in metres (a guess).
const DEFAULT_SIZE: f32 = 0.5;
/// Gravity, in metres per second squared (`DAT_00afa648`).
const GRAVITY: f32 = 9.8;
/// What a physics emitter's particle keeps of its fall speed when it hits the ground, if the emitter gives no bounciness
/// (6282), and of its sideways speed (GUESSED; the exe's physics is not read).
const PHYSICS_BOUNCE: f32 = 0.3;
const PHYSICS_FRICTION: f32 = 0.7;
/// The part of the age map's scale (times the emitter's multiplier and the particle's own size factor) that is
/// a quad's half extent: a quad is `scale` wide, not `2 * scale`. The exe's quad builder reads as centre
/// +- scale * unit axis (`FUN_00550860`, pass 233: twice this), but against the original's own pictures that
/// is twice too big: the torch flame (`fxe_fire_small_p`, `Flame`: scale 1.0 by 0.5, multiplier 1) is 3.1
/// times the original's width and 1.7 times its height relative to the torch stand with the half-extent
/// reading, and 1.0 to 1.3 times with this one (pass 279, the saves' `screen.dds`; the owner's GOB factor of
/// the exe, `FUN_0054f7b0`, is 1 for an area model, so it is not the missing half). One constant.
const QUAD_HALF: f32 = 0.5;
/// The shortest life a particle is given, in seconds, so a random life cannot be zero.
const MIN_LIFE: f32 = 0.05;

/// One vertex of a particle quad. The layout matches `PARTICLE_SHADER`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct ParticleVertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
    /// RGBA: the age map's colour at the particle's age. The alpha is its opacity.
    pub color: [f32; 4],
}

/// The triangle corners (position, uv) of a mesh particle's model.
pub type ParticleMesh = std::sync::Arc<Vec<([f32; 3], [f32; 2])>>;

/// How a particle material combines with the scene.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DistortionParams {
    pub magnitude: f32,
    pub fade_distance: f32,
    pub fade_multiplier: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum ParticleBlend {
    #[default]
    Alpha,
    Additive,
    /// Optional ground decal blend retaining the receiver’s lighting.
    ReceiverModulate,
    Distortion(DistortionParams),
}

/// The particles of one texture and blend, drawn in one call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParticleBatch {
    /// Index of the texture in the renderer's effect textures (see `Renderer::effect_texture`).
    pub texture: usize,
    /// Added to the frame (`Addv`), or blended.
    pub blend: ParticleBlend,
    /// Six vertices per particle, two triangles.
    pub vertices: Vec<ParticleVertex>,
}

/// What a frame adds to the scene: particle batches and the point lights of the effects.
#[derive(Debug, Clone, Default)]
pub struct Layers {
    pub batches: Vec<ParticleBatch>,
    /// Point lights of the effects, in world space, added to the scene's.
    pub lights: Vec<PointLightSource>,
    /// The shared outdoor air velocity and its animation time.
    pub wind: Option<(Vec2, f32)>,
    /// The dampness of outdoor surfaces, including a drying tail after rain.
    pub ground_wetness: Option<f32>,
    /// The point the lights are chosen from when there are more than the shader takes: the
    /// camera's eye. None: the centre of the scene's bounds.
    pub eye: Option<Vec3>,
}

/// The slowest a weapon's trail edge moves, in metres a second, to leave a trail: a swing is 5 m/s and more, a walk's arm
/// swing under 2 (GUESSED; the exe's rule for when a trail records is not read).
pub const TRAIL_MIN_SPEED: f32 = 3.0;
/// A jump of the trail's middle beyond this many metres in one frame (a teleport, a new area) cuts the ribbon.
const TRAIL_MAX_JUMP: f32 = 3.0;
/// Once a gated swing is recording, allow brief deceleration without splitting its strip.
const TRAIL_CONTINUE_SPEED: f32 = 1.5;
/// Limit the turn between adjacent ribbon edges; rotation between frame poses follows an arc.
const TRAIL_MAX_ANGLE: f32 = 0.15;

/// The ribbon a swung weapon leaves (`Weapontrail.mat` pass 0, the `wtrl` node of the weapon's model): the edge the trail
/// node spans, sampled while it moves fast, each sample living the node's duration. Built from the samples as a strip
/// of quads that fade with age; where the edge was slow the strip is cut.
#[derive(Debug, Clone, Default)]
pub struct TrailRibbon {
    /// Oldest first: the age in seconds, the edge in the world, and whether the sample joins the one before it.
    samples: std::collections::VecDeque<(f32, [Vec3; 2], bool)>,
    last: Option<[Vec3; 2]>,
    cut: bool,
}

/// Diagnostic comparison with the earlier sampling and speed gate.
fn legacy_trail() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ORIGINS_TRAIL_LEGACY").is_some())
}

impl TrailRibbon {
    /// Age the samples by `dt`, and add the edge as a sample if its middle moved at [`TRAIL_MIN_SPEED`] or more.
    pub fn update(&mut self, dt: f32, edge: [Vec3; 2], duration: f32) {
        for sample in &mut self.samples {
            sample.0 += dt;
        }
        while self.samples.front().is_some_and(|s| s.0 >= duration) {
            self.samples.pop_front();
        }
        let middle = |e: &[Vec3; 2]| (e[0] + e[1]) * 0.5;
        match self.last {
            Some(last) if dt > 0.0 => {
                let moved = if legacy_trail() {
                    middle(&edge).distance(middle(&last))
                } else {
                    // A blade can rotate rapidly about its centre while its midpoint
                    // barely moves. Either endpoint can trace the cutting edge.
                    edge[0].distance(last[0]).max(edge[1].distance(last[1]))
                };
                if moved > TRAIL_MAX_JUMP {
                    self.samples.clear();
                    self.cut = true;
                } else if moved / dt
                    >= if self.cut || legacy_trail() {
                        TRAIL_MIN_SPEED
                    } else {
                        TRAIL_CONTINUE_SPEED
                    }
                {
                    // The ribbon starts where the edge was before it sped up.
                    if self.cut || self.samples.is_empty() {
                        self.samples.push_back((dt, last, false));
                    }
                    // Interpolate the centre and the rotating edge separately. Plain endpoint
                    // lerp shortens a rotating blade and leaves visible straight facets.
                    let a = (last[1] - last[0]).normalize_or_zero();
                    let b = (edge[1] - edge[0]).normalize_or_zero();
                    let angle = a.dot(b).clamp(-1.0, 1.0).acos();
                    let steps =
                        if legacy_trail() || a == Vec3::ZERO || b == Vec3::ZERO || angle > 3.0 {
                            1
                        } else {
                            ((angle / TRAIL_MAX_ANGLE).ceil() as usize).clamp(1, 16)
                        };
                    let rotation = if steps > 1 {
                        glam::Quat::from_rotation_arc(a, b)
                    } else {
                        glam::Quat::IDENTITY
                    };
                    for i in 1..=steps {
                        let t = i as f32 / steps as f32;
                        let centre = middle(&last).lerp(middle(&edge), t);
                        let length = (last[1] - last[0]).length() * (1.0 - t)
                            + (edge[1] - edge[0]).length() * t;
                        let direction = glam::Quat::IDENTITY.slerp(rotation, t) * a;
                        let interpolated = if i == steps || steps == 1 {
                            edge
                        } else {
                            [
                                centre - direction * length * 0.5,
                                centre + direction * length * 0.5,
                            ]
                        };
                        self.samples.push_back((dt * (1.0 - t), interpolated, true));
                    }
                    self.cut = false;
                } else {
                    self.cut = true;
                }
            }
            _ => self.cut = true,
        }
        self.last = Some(edge);
    }

    /// Whether the ribbon has anything to draw.
    pub fn is_empty(&self) -> bool {
        self.samples.len() < 2
    }

    /// Append the strip's quads to `out`, the colour white with the alpha `1 - age / duration` (the texture runs along the
    /// strip, newest to oldest, and across it).
    pub fn quads(&self, duration: f32, out: &mut Vec<ParticleVertex>) {
        let vertex = |age: f32, point: Vec3, u: f32, v: f32| ParticleVertex {
            position: point.to_array(),
            uv: [u, v],
            color: [
                1.0,
                1.0,
                1.0,
                (1.0 - age / duration.max(1e-3)).clamp(0.0, 1.0),
            ],
        };
        for pair in self.samples.iter().zip(self.samples.iter().skip(1)) {
            let (old, new) = pair;
            if !new.2 {
                continue;
            }
            let (u0, u1) = (
                (new.0 / duration.max(1e-3)).clamp(0.0, 1.0),
                (old.0 / duration.max(1e-3)).clamp(0.0, 1.0),
            );
            let quad = [
                vertex(new.0, new.1[0], u0, 0.0),
                vertex(new.0, new.1[1], u0, 1.0),
                vertex(old.0, old.1[1], u1, 1.0),
                vertex(old.0, old.1[0], u1, 0.0),
            ];
            for i in [0, 1, 2, 0, 2, 3] {
                out.push(quad[i]);
            }
        }
    }
}

/// A small xorshift generator, so a run of the simulation is repeatable.
#[derive(Debug, Clone)]
struct Rng(u32);

impl Rng {
    /// A number in [-1, 1).
    fn signed(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

#[derive(Debug, Clone, Copy)]
struct Particle {
    position: Vec3,
    velocity: Vec3,
    age: f32,
    life: f32,
    /// Rotation about the view axis, in radians, and its speed in revolutions per second.
    angle: f32,
    spin: f32,
    /// The size factor `1 + signed_random * scale_range`.
    size: f32,
    /// The flipbook frame the particle starts at (random with the emitter's random-start flag).
    start_frame: f32,
}

/// One emitter in the world, with its live particles.
#[derive(Debug, Clone)]
pub struct Emitter {
    pub params: EmitterParams,
    /// Emitter-to-world transform, set each frame by [`Emitter::update`].
    pub transform: Mat4,
    /// Index of the particles' texture in the renderer's effect textures.
    pub texture: usize,
    pub blend: ParticleBlend,
    /// Material UV scroll speed and current shared-time offset, used by both quads and mesh particles.
    pub scroll_speed: [f32; 2],
    pub uv_offset: [f32; 2],
    /// The effect's user colour (red, green, blue, alpha): the colour of its `vfx_base` row's `Tint`, which the
    /// engine hands to the effect's object and the vfx pixel shaders multiply into every particle's colour
    /// (`mml_vUserColorMultiplier`, after the vertex colour is saturated). `[1.0; 4]` leaves the colour as it is.
    pub user_color: [f32; 4],
    /// The factor the owner's scale puts on every quad, 1 for an area's emitter. The quad builder
    /// (`FUN_00550860`) multiplies the age map's width and height by the owner's scale factor
    /// (`FUN_0054f7b0`, the float at the owner's `+0x5c`) and then the corner offset by it again, so a
    /// quad is `GOB^2` the size (pass 324); an emitter on a creature's hook gets the square of the
    /// hook's scale, the creature's model scale (0.73 for the Dwarf hero).
    pub size_scale: f32,
    /// The point the emitter's `target_attraction` pulls its particles to (the effect's target), if it has one.
    pub target: Option<Vec3>,
    /// The height of the ground under the emitter (its creature's feet), which a physics emitter's particles bounce on.
    /// None: no ground (an area's emitter), so they fall on.
    pub floor: Option<f32>,
    /// The mesh each particle is, in place of a quad (`NodeEmitMeshParticleModelName`): a triangle list of the model's
    /// first mesh, at the model's own size. A particle scales it by its age map's scale.
    pub mesh: Option<ParticleMesh>,
    /// Whether the emitter births particles. A stopped emitter lets its live particles die.
    pub birthing: bool,
    /// Nonzero only for exposed, continuously placed ambient effects.
    pub wind_response: f32,
    particles: Vec<Particle>,
    /// Particles due but not yet born, as a fraction (the birth rate times the time).
    due: f32,
    /// The bursts a burst emitter (`params.burst`) has been told to make and has not made yet ([`Emitter::fire_burst`]).
    bursts_due: u32,
    rng: Rng,
    /// Linked contact sheets advance once per emitter, independently of each particle's age.
    linked_frame: f32,
    /// Number of particles emitted since start, used to keep UV repeats fixed to their links.
    linked_births: usize,
    /// The distance fade of the emitter, 1 (shown) to 0 (hidden): the engine's `+0x4F4`, a factor
    /// on every particle's alpha (`FUN_00550860`). See [`Emitter::fade_by_distance`].
    fade: f32,
}

impl Emitter {
    /// An emitter that is birthing, at `transform`. `seed` picks its random sequence.
    pub fn new(
        params: EmitterParams,
        transform: Mat4,
        texture: usize,
        blend: ParticleBlend,
        seed: u32,
    ) -> Emitter {
        let mut rng = Rng(seed.max(1));
        let linked_frame = if params.link_particles && params.flipbook_random_start {
            (params.flipbook_rows.max(1) * params.flipbook_columns.max(1)) as f32
                * (rng.signed() * 0.5 + 0.5)
        } else {
            0.0
        };
        Emitter {
            params,
            transform,
            texture,
            blend,
            scroll_speed: [0.0; 2],
            uv_offset: [0.0; 2],
            user_color: [1.0; 4],
            size_scale: 1.0,
            target: None,
            floor: None,
            mesh: None,
            birthing: true,
            wind_response: 0.0,
            particles: Vec::new(),
            due: 0.0,
            bursts_due: 0,
            rng,
            linked_frame,
            linked_births: 0,
            fade: 1.0,
        }
    }

    /// Step the emitter's distance fade (the engine's `FUN_00467380` and `FUN_0053f070`): an emitter
    /// whose camera is `distance` metres away is faded out, over a second, once that reaches the
    /// distance of its class ([`render::model_dragonage::lod_distance`], field 6323), and faded back
    /// in when the camera comes nearer. The fade multiplies the particles' alpha, and an emitter
    /// faded out is not drawn. The other factor of that product (`+0x4E0`) is a global the engine
    /// keeps at 1.
    pub fn fade_by_distance(&mut self, distance: f32, dt: f32) {
        let beyond = distance >= render::model_dragonage::lod_distance(self.params.lod);
        let step = if beyond { -dt } else { dt };
        self.fade = (self.fade + step).clamp(0.0, 1.0);
    }

    /// The distance fade now, 1 shown to 0 hidden.
    pub fn fade(&self) -> f32 {
        self.fade
    }

    /// Whether the emitter has nothing to do: it is stopped and its particles are gone.
    pub fn is_idle(&self) -> bool {
        !self.birthing && self.particles.is_empty()
    }

    /// The world position of the first live particle, if any (for the visual effects log).
    pub fn origin(&self) -> Option<Vec3> {
        self.particles.first().map(|p| p.position)
    }

    /// The world positions of the live particles.
    pub fn positions(&self) -> impl Iterator<Item = Vec3> + '_ {
        self.particles.iter().map(|p| p.position)
    }

    /// Visible particle centers and radii for picking a particle-based actor.
    pub fn pick_spheres(&self) -> impl Iterator<Item = (Vec3, f32)> + '_ {
        self.particles.iter().filter_map(|particle| {
            let (_, x, y, color) = self.look(particle);
            let radius = x.hypot(y);
            (color[3] > 0.05 && radius.is_finite() && radius > 0.0)
                .then_some((particle.position, radius))
        })
    }

    /// Live particles.
    pub fn len(&self) -> usize {
        self.particles.len()
    }

    /// Whether there are no live particles.
    pub fn is_empty(&self) -> bool {
        self.particles.is_empty()
    }

    /// The emitter's X, Y and Z axes in the world, each of unit length.
    fn axes(&self) -> [Vec3; 3] {
        let axis = |v: Vec3| self.local(v).try_normalize().unwrap_or(v);
        [axis(Vec3::X), axis(Vec3::Y), axis(Vec3::Z)]
    }

    /// Arm a burst emitter: its next update births its burst (`FUN_00549800`, which an `.evt` event naming the
    /// emitter calls). Other emitters ignore it.
    pub fn fire_burst(&mut self) {
        if self.params.burst {
            self.bursts_due += 1;
        }
    }

    /// Advance by `dt` seconds with the emitter at `transform`.
    pub fn update(&mut self, dt: f32, transform: Mat4) {
        self.update_with_wind(dt, transform, Vec2::ZERO);
    }

    /// Stop authored raindrops at the terrain or the first overhead shelter they reach.
    pub fn clip_rain(&mut self, roof: &crate::wetness::RoofMap) {
        if self.params.material.eq_ignore_ascii_case("fx_rain01") {
            self.particles.retain(|drop| !roof.covers(drop.position));
        }
    }

    /// Advance with an area air velocity in metres per second. The existing particle velocity,
    /// gravity and lifetime still come from the emitter.
    pub fn update_with_wind(&mut self, dt: f32, transform: Mat4, wind: Vec2) {
        let wind_step = (wind * (dt * self.wind_response)).extend(0.0);
        if self.params.link_particles {
            let frames = (self.params.flipbook_rows.max(1)
                * self.params.flipbook_columns.max(1)) as f32;
            self.linked_frame = (self.linked_frame + dt * self.params.flipbook_fps).rem_euclid(frames);
        }
        // An emitter with inheritance carries its live particles when it moves
        let carry = ((self.params.inheritance != 0 || self.params.follow_path)
            && self.transform.determinant().abs() > 1e-9)
            .then(|| transform * self.transform.inverse());
        self.transform = transform;
        let [axis_x, axis_y, _] = self.axes();
        let accel = Vec3::from(self.params.world_acceleration);
        let accel = if self.params.object_space_acceleration {
            self.local(accel)
        } else {
            accel
        };
        let (rate, mx, my) = (
            self.params.movement_rate,
            self.params.movement_spread[0].to_radians(),
            self.params.movement_spread[1].to_radians(),
        );
        let drag = self.params.acceleration;
        let gravity = GRAVITY * self.params.gravity_multiplier;
        // A physics emitter's pieces fall by velocity (they bounce, which the position-form gravity cannot) and rebound off
        // the ground with the emitter's bounciness (0.3 when the node gives none, GUESSED), losing some of their sideways run
        // The object-spawn flag describes a separate spawned object, not the dynamics of
        // billboard particles. Only IsPhysicsEmitter opts these particles into this path.
        let physics = self.params.physics;
        let bounce = if self.params.bounciness > 0.0 {
            self.params.bounciness.min(1.0)
        } else {
            PHYSICS_BOUNCE
        };
        let floor = self.floor;
        let spin_accel = self.params.rotational_acceleration;
        let (target, attraction, radius) = (
            self.target,
            self.params.target_attraction,
            self.params.target_radius,
        );
        let rng = &mut self.rng;
        for p in &mut self.particles {
            if let Some(carry) = carry {
                p.position = carry.transform_point3(p.position);
                p.velocity = carry.transform_vector3(p.velocity);
            }
            p.age += dt;
            // The movement spread: at `rate` events per second, the velocity turns about the
            // emitter's X axis and then its Y axis by a random angle within the spread
            if rate * dt > (rng.signed() + 1.0) * 0.5 {
                if mx != 0.0 {
                    let q = Quat::from_axis_angle(axis_x, rng.signed() * mx);
                    p.velocity = q * p.velocity;
                }
                if my != 0.0 {
                    let q = Quat::from_axis_angle(axis_y, rng.signed() * my);
                    p.velocity = q * p.velocity;
                }
            }
            p.velocity += p.velocity * (drag * dt) + accel * dt;
            // The target attraction pulls towards the effect's target, and a particle that reaches it is gone
            if let (Some(target), true) = (target, attraction != 0.0) {
                let to = target - p.position;
                let distance = to.length();
                if distance <= radius {
                    p.age = p.life;
                } else {
                    p.velocity += to / distance * (attraction * dt);
                }
            }
            if physics {
                p.velocity.z -= GRAVITY * dt;
                p.position += p.velocity * dt;
                if let Some(floor) = floor.filter(|&f| p.position.z < f && p.velocity.z < 0.0) {
                    p.position.z = floor;
                    p.velocity.z = -p.velocity.z * bounce;
                    p.velocity.x *= PHYSICS_FRICTION;
                    p.velocity.y *= PHYSICS_FRICTION;
                }
            } else {
                p.position += p.velocity * dt + wind_step;
                // Gravity is the change of 0.5 g t^2 over the step (the engine's form)
                let before = (p.age - dt).max(0.0);
                p.position.z -= 0.5 * gravity * (p.age * p.age - before * before);
            }
            p.spin += spin_accel * dt;
            p.angle += std::f32::consts::TAU * p.spin * dt;
        }
        self.particles.retain(|p| p.age < p.life);

        if self.birthing && self.params.burst {
            // A burst emitter births its count once for each time it was armed (`FUN_0053ec80`, mode 1)
            for _ in 0..std::mem::take(&mut self.bursts_due) {
                let count =
                    self.params.birth_rate + self.params.birth_rate_range * self.rng.signed();
                for _ in 0..(count.max(0.0) as usize).min(MAX_PARTICLES) {
                    self.spawn();
                }
            }
        } else if self.birthing {
            let rate = self.params.birth_rate + self.params.birth_rate_range * self.rng.signed();
            self.due += rate.max(0.0) * dt;
            while self.due >= 1.0 && self.particles.len() < MAX_PARTICLES {
                self.due -= 1.0;
                self.spawn();
            }
            if self.particles.len() >= MAX_PARTICLES {
                self.due = 0.0;
            }
        }
    }

    /// A direction in the emitter's frame, in the world.
    fn local(&self, v: Vec3) -> Vec3 {
        self.transform.transform_vector3(v)
    }

    /// Birth one particle at the emitter's origin, moving along its +Z axis, turned by the spawn
    /// spread (`FUN_0053f980`).
    fn spawn(&mut self) {
        let [axis_x, axis_y, axis_z] = self.axes();
        let p = &self.params;
        if p.link_particles {
            self.linked_births = self.linked_births.wrapping_add(1);
        }
        let r = &mut self.rng;
        // The direction turns about the emitter's X axis by a random angle within the X spread,
        // then about its Y axis within the Y spread (degrees).
        let tilt_x = (p.spawn_spread[0] * r.signed()).to_radians();
        let tilt_y = (p.spawn_spread[1] * r.signed()).to_radians();
        let direction = Quat::from_axis_angle(axis_y, tilt_y)
            * (Quat::from_axis_angle(axis_x, tilt_x) * axis_z);
        let speed = p.initial_speed + p.initial_speed_range * r.signed();
        let life = (p.life + p.life_range * r.signed()).max(MIN_LIFE);
        let spin = p.rotation_speed + p.rotation_speed_range * r.signed();
        let angle = p.initial_rotation + p.initial_rotation_range * r.signed();
        let size = 1.0 + p.scale_range * r.signed();
        let frames = (p.flipbook_rows * p.flipbook_columns) as f32;
        let start_frame = if p.flipbook_random_start {
            frames * (r.signed() * 0.5 + 0.5)
        } else {
            0.0
        };
        let position = self.transform.transform_point3(Vec3::ZERO);
        self.particles.push(Particle {
            position,
            velocity: direction * speed,
            age: 0.0,
            life,
            angle,
            spin,
            size,
            start_frame,
        });
    }

    /// A particle's look at its age: its life fraction `t`, its half extents and its colour (the age map's, through the
    /// multipliers, the user colour and the emitter's distance fade).
    fn look(&self, p: &Particle) -> (f32, f32, f32, [f32; 4]) {
        let m = &self.params;
        let t = (p.age / p.life).clamp(0.0, 1.0);
        let (scale, mut color) = sample_age_map(&m.age_map, t, m.scale_range);
        // The multipliers and the particle's own size factor (`FUN_005607c0`). The engine builds
        // the corners as centre +- scale * axis (`FUN_00550860`), with the two axes normalised
        // (`FUN_0057bdf0`, called at the end of the orientation `FUN_0057c7b0`) and the scale
        // multiplied by the object's GOB scale (`FUN_0054f7b0`, 1 for an effect): so the scale
        // is the half extent, and a quad is twice `scale` wide (decoded in pass 233; pass 279 halves it, see `QUAD_HALF`).
        // Linked strips instead use the authored age-map extent directly
        // (FUN_005850e0), without applying the owner's scale a second time.
        let (half_x, half_y) = if m.age_map.is_empty() {
            (scale[0] * 0.5 * self.size_scale, scale[1] * 0.5 * self.size_scale)
        } else {
            let scale_factor = if m.link_particles && self.mesh.is_none() {
                1.0
            } else {
                QUAD_HALF * self.size_scale
            };
            (
                scale[0] * m.scale_multiplier[0] * p.size * scale_factor,
                scale[1] * m.scale_multiplier[1] * p.size * scale_factor,
            )
        };
        // The multiplier, then the colour saturated to [0, 1] before it is packed into the
        // vertex (`FUN_0053dd70` clamps the four components in `FUN_00550860`). A stun crust's
        // alpha of 10 is therefore 1, not 10: a blended quad with an alpha above 1 would
        // subtract from the frame.
        for (c, mult) in color.iter_mut().zip(m.color_multiplier) {
            *c = (*c * mult).clamp(0.0, 1.0);
        }
        // The effect's user colour multiplies the vertex colour in the pixel shader, after that saturation
        for (c, user) in color.iter_mut().zip(self.user_color) {
            *c *= user;
        }
        // The alpha is then multiplied by the emitter's distance fade (`FUN_00550860`)
        color[3] *= self.fade;
        (t, half_x, half_y, color)
    }

    /// The retail linked-particle draw (FUN_005850e0). Width follows the
    /// particles' oriented Y axes, blended at joins, and the newest link
    /// connects back to the emitter. V runs along the strip.
    fn ribbon(&self, right: Vec3, up: Vec3, eye: Option<Vec3>, out: &mut Vec<ParticleVertex>) {
        let Some((first, _)) = self.particles.split_first() else { return };
        let count = self.particles.len();
        let cols = self.params.flipbook_columns.max(1);
        let rows = self.params.flipbook_rows.max(1);
        let frame = (self.linked_frame as u32) % (cols * rows);
        let (col, row) = (frame % cols, frame / cols);
        let period = self.params.linked_uv_distribution as usize;
        let (period, start) = if period == 0 {
            (count, 0)
        } else {
            // The advancing birth index keeps an authored UV repeat in place
            // as old particles expire.
            (period, (self.linked_births % period + period - count % period) % period)
        };
        let width_axis = |particle: &Particle| {
            let (a, b) = self.quad_axes(particle, right, up, eye);
            if self.params.orientation == 0 { a } else { b }
        };
        let (_, _, mut width, mut color) = self.look(first);
        let mut previous_axis = width_axis(first);
        let mut center = first.position;
        let mut side = previous_axis * width;
        for i in 0..count {
            let (next_center, next_side, next_color) = if let Some(particle) = self.particles.get(i + 1) {
                let axis = width_axis(particle);
                let joined = (previous_axis + axis).try_normalize().unwrap_or(axis);
                previous_axis = axis;
                let (_, _, next_width, next_color) = self.look(particle);
                let end = (particle.position, joined * width, next_color);
                width = next_width;
                end
            } else {
                (self.transform.w_axis.truncate(), previous_axis * width, color)
            };
            let v0 = ((start + i) % period) as f32 / period as f32;
            let v1 = v0 + 1.0 / period as f32;
            let quad = [
                (center + side, [1.0, v0], color),
                (center - side, [0.0, v0], color),
                (next_center - next_side, [0.0, v1], next_color),
                (next_center + next_side, [1.0, v1], next_color),
            ];
            for index in [0, 1, 2, 0, 2, 3] {
                let (position, uv, color) = quad[index];
                out.push(ParticleVertex {
                    position: position.to_array(),
                    uv: [(uv[0] + col as f32) / cols as f32, (uv[1] + row as f32) / rows as f32],
                    color,
                });
            }
            center = next_center;
            side = next_side;
            color = next_color;
        }
    }

    fn quad_axes(&self, p: &Particle, right: Vec3, up: Vec3, eye: Option<Vec3>) -> (Vec3, Vec3) {
        if self.params.orientation == 3 {
            let Some(axis) = p.velocity.try_normalize() else { return (right, up) };
            // Keep the length along world velocity. The width faces the eye at
            // each particle, including particles away from the view's centre.
            let normal = eye.map_or_else(|| right.cross(up), |eye| eye - p.position);
            return (axis, normal.cross(axis).try_normalize().unwrap_or(right));
        }
        let (sin, cos) = p.angle.sin_cos();
        (right * cos + up * sin, up * cos - right * sin)
    }

    /// Append the particles' quads to `out`, as seen from the camera's `right` and `up` vectors.
    pub fn quads(&self, right: Vec3, up: Vec3, out: &mut Vec<ParticleVertex>) {
        self.quads_shifted(right, up, None, out);
    }

    fn quads_shifted(
        &self,
        right: Vec3,
        up: Vec3,
        eye: Option<Vec3>,
        out: &mut Vec<ParticleVertex>,
    ) {
        let start = out.len();
        self.quads_unshifted(right, up, eye, out);
        for vertex in &mut out[start..] {
            vertex.uv[0] += self.uv_offset[0];
            vertex.uv[1] += self.uv_offset[1];
        }
    }

    fn quads_unshifted(
        &self,
        right: Vec3,
        up: Vec3,
        eye: Option<Vec3>,
        out: &mut Vec<ParticleVertex>,
    ) {
        const CORNERS: [([f32; 2], [f32; 2]); 6] = [
            ([-1.0, -1.0], [0.0, 1.0]),
            ([1.0, -1.0], [1.0, 1.0]),
            ([1.0, 1.0], [1.0, 0.0]),
            ([-1.0, -1.0], [0.0, 1.0]),
            ([1.0, 1.0], [1.0, 0.0]),
            ([-1.0, 1.0], [0.0, 0.0]),
        ];
        let (rows, cols) = (
            self.params.flipbook_rows.max(1),
            self.params.flipbook_columns.max(1),
        );
        let m = &self.params;
        if self.fade <= 0.0 {
            return;
        }
        if let Some(mesh) = &self.mesh {
            // A mesh particle: the model's triangles scaled by the quad's width, turned about the vertical by the particle's angle
            for p in &self.particles {
                let (_, half_x, half_y, color) = self.look(p);
                let scale = (half_x + half_y).max(1e-4);
                let rotation = Quat::from_rotation_z(p.angle);
                for &(position, uv) in mesh.iter() {
                    out.push(ParticleVertex {
                        position: (p.position + rotation * (Vec3::from(position) * scale))
                            .to_array(),
                        uv,
                        color,
                    });
                }
            }
            return;
        }
        if m.link_particles {
            self.ribbon(right, up, eye, out);
            return;
        }
        for p in &self.particles {
            let (t, half_x, half_y, color) = self.look(p);
            // Retail orientation 0 puts the age map's X extent along the vertical
            // billboard axis and Y along the horizontal axis. The UVs stay upright.
            // A marked native sprite with deliberately unequal extents confirms the
            // screen axes; FUN_00550860 associates X with texture V and Y with U.
            let (half_x, half_y) = if m.orientation == 0 {
                (half_y, half_x)
            } else {
                (half_x, half_y)
            };
            // Velocity-aligned billboards keep their length on the world-space emission axis.
            // Only the width turns toward the camera. Projecting both axes into the camera plane
            // changes the endpoints when the view turns and removes perspective foreshortening.
            let (axis_a, axis_b) = self.quad_axes(p, right, up, eye);
            let (col, row) = flipbook_cell(m, p.start_frame, p.age, t);
            for (offset, uv) in CORNERS {
                // With a marked texture in Wine, U increases along the opposite
                // side of the eye-facing width and V runs down the velocity axis.
                let uv = if m.orientation == 3 {
                    [uv[1], 1.0 - uv[0]]
                } else {
                    uv
                };
                let position =
                    p.position + axis_a * (offset[0] * half_x) + axis_b * (offset[1] * half_y);
                out.push(ParticleVertex {
                    position: position.to_array(),
                    // The sheet's cell: the corner's uv scaled to one cell and moved to it
                    // (`vfx0_contactsheet.vsh`).
                    uv: [
                        (uv[0] + col as f32) / cols as f32,
                        (uv[1] + row as f32) / rows as f32,
                    ],
                    color,
                });
            }
        }
    }
}

/// The cell (column, row) of the flipbook a particle shows. `vfx0_contactsheet.vsh` takes a frame
/// number `f` and shows column `f mod columns`, row `f / columns`. The frame is the start frame
/// plus the age times the frames per second; with no frames per second the start frame stays
/// (a random pick of the sheet), or the sheet plays once over the particle's life `t`.
/// The flipbook type is not decoded, and the engine's source of the frame number is a guess.
fn flipbook_cell(params: &EmitterParams, start: f32, age: f32, t: f32) -> (u32, u32) {
    let (rows, cols) = (params.flipbook_rows.max(1), params.flipbook_columns.max(1));
    let frames = rows * cols;
    if frames == 1 {
        return (0, 0);
    }
    // Type 2 is a volume texture, whose "rows" are the slices of a 3D texture (`assets.rs` stacks
    // them into a one-column sheet): the particle steps through the volume over its life, one slice
    // per `1 / frames` of it (GUESSED: the engine's third coordinate; the slices are not blended).
    if params.flipbook_type == 2 {
        let f = ((t * frames as f32).floor() as i64).clamp(0, i64::from(frames) - 1) as u32;
        return (0, f);
    }
    let f = if params.flipbook_fps > 0.0 {
        start + age * params.flipbook_fps
    } else if params.flipbook_random_start {
        start
    } else {
        t * frames as f32
    };
    let f = (f.floor() as i64).rem_euclid(i64::from(frames)) as u32;
    (f % cols, f / cols)
}

/// The size and colour of a particle at `t` (0 at its birth, 1 at its death), interpolated from
/// the age map. Without an age map, the particle is a `DEFAULT_SIZE` square of opaque white, or
/// `scale_range` wide when that is set.
pub fn sample_age_map(keys: &[AgeKey], t: f32, scale_range: f32) -> ([f32; 2], [f32; 4]) {
    let (Some(first), Some(last)) = (keys.first(), keys.last()) else {
        let size = if scale_range > 0.0 {
            scale_range
        } else {
            DEFAULT_SIZE
        };
        return ([size, size], [1.0; 4]);
    };
    if t <= first.percent {
        return (first.scale, first.color);
    }
    if t >= last.percent {
        return (last.scale, last.color);
    }
    let i = keys.partition_point(|k| k.percent <= t).max(1);
    let (a, b) = (keys[i - 1], keys[i]);
    let span = (b.percent - a.percent).max(1e-6);
    let f = (t - a.percent) / span;
    let lerp = |x: f32, y: f32| x + (y - x) * f;
    (
        [lerp(a.scale[0], b.scale[0]), lerp(a.scale[1], b.scale[1])],
        [
            lerp(a.color[0], b.color[0]),
            lerp(a.color[1], b.color[1]),
            lerp(a.color[2], b.color[2]),
            lerp(a.color[3], b.color[3]),
        ],
    )
}

/// Group the emitters' particles into batches by texture and blend.
pub fn batch<'a>(
    emitters: impl IntoIterator<Item = &'a Emitter>,
    camera: &crate::camera::Camera,
) -> Vec<ParticleBatch> {
    let (right, up) = billboard_basis(camera.forward());
    let mut batches: Vec<ParticleBatch> = Vec::new();
    for emitter in emitters.into_iter().filter(|e| !e.is_empty()) {
        let index = batches
            .iter()
            .position(|b| b.texture == emitter.texture && b.blend == emitter.blend);
        let index = index.unwrap_or_else(|| {
            batches.push(ParticleBatch {
                texture: emitter.texture,
                blend: emitter.blend,
                vertices: Vec::new(),
            });
            batches.len() - 1
        });
        emitter.quads_shifted(right, up, Some(camera.eye), &mut batches[index].vertices);
    }
    batches
}

/// The billboard basis of a camera whose view direction (from the eye into the scene) is `forward`.
pub fn billboard_basis(forward: Vec3) -> (Vec3, Vec3) {
    let forward = forward.normalize_or_zero();
    let mut right = forward.cross(Vec3::Z);
    if right.length_squared() < 1e-6 {
        right = Vec3::X;
    }
    let right = right.normalize();
    let up = right.cross(forward).normalize_or_zero();
    (right, up)
}

// --- GPU ---

/// The particle shader: billboard quads, textured, with the vertex colour. The camera group binds
/// the full camera uniform, of which only the view-projection matrix is read here.
const PARTICLE_SHADER: &str = r#"
struct Camera {
    view_proj: mat4x4<f32>,
}

@group(0) @binding(0) var<uniform> camera: Camera;
@group(1) @binding(0) var particle_tex: texture_2d<f32>;
@group(1) @binding(1) var particle_sampler: sampler;

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
}

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
}

@vertex
fn vs_particle(v: VertexIn) -> VertexOut {
    var out: VertexOut;
    out.clip = camera.view_proj * vec4<f32>(v.position, 1.0);
    out.uv = v.uv;
    out.color = v.color;
    return out;
}

// Added to the frame as `vfx0_addv.psh` does: c = texel * colour, the blend's source alpha is
// min(c.a, max(c.r, c.g, c.b)), and the source is c.rgb times that alpha (SRCALPHA, ONE).
@fragment
fn fs_additive(f: VertexOut) -> @location(0) vec4<f32> {
    let c = textureSample(particle_tex, particle_sampler, f.uv) * f.color;
    let a = min(c.a, max(c.r, max(c.g, c.b)));
    return vec4<f32>(c.rgb * a * fade(f), 1.0);
}

// Blended over the frame by the texel's alpha times the colour's (`vfx0.psh`, SRCALPHA and
// INVSRCALPHA). The pipeline's blend is premultiplied (ONE, INVSRCALPHA), so the colour is
// multiplied by the alpha here.
@fragment
fn fs_alpha(f: VertexOut) -> @location(0) vec4<f32> {
    let t = textureSample(particle_tex, particle_sampler, f.uv);
    let a = t.a * f.color.a * fade(f);
    return vec4<f32>(t.rgb * f.color.rgb * a, a);
}
@fragment
fn fs_stain_base(f: VertexOut) -> @location(0) vec4<f32> {
    let t = textureSample(particle_tex, particle_sampler, f.uv);
    let a = t.a * f.color.a * 0.75;
    return vec4<f32>(t.rgb * f.color.rgb * a, a);
}
@fragment
fn fs_stain_receiver(f: VertexOut) -> @location(0) vec4<f32> {
    let t = textureSample(particle_tex, particle_sampler, f.uv);
    let a = t.a * f.color.a * 0.25;
    return vec4<f32>(t.rgb * f.color.rgb * a, a);
}
"#;

const PARTICLE_ATTRIBUTES: [wgpu::VertexAttribute; 3] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x2,
    2 => Float32x4,
];

/// The particle pipelines and the layout of a particle texture's bind group.
pub(crate) struct ParticlePipelines {
    pub(crate) soft: Option<Box<ParticlePipelines>>,
    pub(crate) depth_layout: Option<wgpu::BindGroupLayout>,
    alpha: wgpu::RenderPipeline,
    additive: wgpu::RenderPipeline,
    receiver_modulate: wgpu::RenderPipeline,
    receiver_base: wgpu::RenderPipeline,
}

/// The layout of a particle texture's bind group (see `Renderer::effect_texture`), shared by the
/// particle pipelines of every sample count.
pub(crate) fn texture_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("particle texture"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

impl ParticlePipelines {
    pub(crate) fn new(
        device: &wgpu::Device,
        camera_layout: &wgpu::BindGroupLayout,
        texture_layout: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
        samples: u32,
    ) -> ParticlePipelines {
        let mut set = Self::make(
            device,
            camera_layout,
            texture_layout,
            format,
            samples,
            false,
        );
        if crate::features::SOFT_PARTICLES.on() {
            set.soft = Some(Box::new(Self::make(
                device,
                camera_layout,
                texture_layout,
                format,
                samples,
                true,
            )));
        }
        set
    }
    fn make(
        device: &wgpu::Device,
        camera_layout: &wgpu::BindGroupLayout,
        texture_layout: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
        samples: u32,
        soft: bool,
    ) -> Self {
        let depth_layout = soft.then(|| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("particle receiver depth"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: samples > 1,
                    },
                    count: None,
                }],
            })
        });
        let mut groups = vec![camera_layout, texture_layout];
        if let Some(d) = &depth_layout {
            groups.push(d);
        }
        let fade = if soft {
            r#"
@group(2) @binding(0) var opaque_depth: DEPTH_TYPE;
fn fade(f: VertexOut)->f32 {
    // A one-pixel texture is a solid marker, e.g. a targeting ring.
    if (textureDimensions(particle_tex).x<=1u) {return 1.0;}
    let d=textureLoad(opaque_depth,vec2<i32>(f.clip.xy),0);
    let m=camera.view_proj;
    let z=vec3<f32>(m[0].z,m[1].z,m[2].z);
    let w=vec3<f32>(m[0].w,m[1].w,m[2].w);
    let ww=dot(w,w);
    if (ww<1e-6 || d>=1.0) {return 1.0;}
    let a=dot(z,w)/ww;
    let b=m[3].z-a*m[3].w;
    let gap=abs(b)*(d-f.clip.z)/max(abs((d-a)*(f.clip.z-a)),1e-12);
    return smoothstep(0.0,0.18,gap);
}
"#
        } else {
            "fn fade(f: VertexOut)->f32 {return 1.0;}"
        };
        let code = format!(
            "{PARTICLE_SHADER}{}",
            fade.replace(
                "DEPTH_TYPE",
                if samples > 1 {
                    "texture_depth_multisampled_2d"
                } else {
                    "texture_depth_2d"
                }
            )
        );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("particles"),
            source: wgpu::ShaderSource::Wgsl(code.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("particles"),
            bind_group_layouts: &groups,
            push_constant_ranges: &[],
        });
        let pipeline = |label, fragment: &str, blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_particle"),
                    compilation_options: Default::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<ParticleVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &PARTICLE_ATTRIBUTES,
                    }],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    cull_mode: None,
                    ..Default::default()
                },
                // Read the depth of the scene, without writing it.
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: crate::gpu::DEPTH_FORMAT,
                    depth_write_enabled: false,
                    depth_compare: wgpu::CompareFunction::Less,
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview: None,
                cache: None,
            })
        };
        let alpha = pipeline("particles alpha", "fs_alpha", ALPHA);
        let additive = pipeline("particles additive", "fs_additive", ADDITIVE);
        let receiver_modulate = pipeline(
            "splat receiver modulation",
            "fs_stain_receiver",
            RECEIVER_MODULATE,
        );
        let receiver_base = pipeline("splat receiver base", "fs_stain_base", ALPHA);
        ParticlePipelines {
            soft: None,
            depth_layout,
            alpha,
            additive,
            receiver_modulate,
            receiver_base,
        }
    }
}

/// Blend by the fragment's alpha, as the viewer's translucent draws do.
const ALPHA: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
};

// dst * (1 - alpha + alpha * source): keeps existing ground light/shadow variation.
// This is an opt-in approximation, not the native splat blend.
const RECEIVER_MODULATE: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Dst,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
};

/// Add to the frame.
const ADDITIVE: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
};

/// A particle batch uploaded for one frame, with the bind group of its texture.
/// Buffers the particle vertex buffer was made with (tests count them; see `prepare_particles`).
#[cfg(test)]
static BUFFERS_MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(crate) struct PreparedBatch {
    pub blend: ParticleBlend,
    pub count: u32,
    /// The particle buffer the batch's vertices are in, and where they are in it.
    pub vertices: wgpu::Buffer,
    pub range: std::ops::Range<u64>,
    pub group: wgpu::BindGroup,
}

/// The effect textures the renderer holds, by index. Set by [`Renderer::effect_texture`].
#[derive(Default)]
pub(crate) struct EffectTextures {
    pub groups: RefCell<Vec<wgpu::BindGroup>>,
    /// The index of each uploaded texture by its name, so a name is uploaded once for the whole
    /// session: an area's emitters and effects look their textures up here, not per area.
    pub by_name: RefCell<HashMap<String, usize>>,
    /// The bytes of the textures in `groups`, for the memory report.
    pub bytes: std::cell::Cell<u64>,
    /// The vertex buffer of the particle batches, kept and grown (with its size). A buffer made for
    /// each batch of each frame piled up: a dropped buffer is freed only when the GPU is done with it.
    pub vertices: RefCell<Option<(wgpu::Buffer, u64)>>,
}

/// A bind group of the particle texture layout holding one white texel, for a slot that is bound
/// but never read (the decal of a draw with no remote material).
pub(crate) fn white_texture_group(
    gpu: &Gpu,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    let size = wgpu::Extent3d {
        width: 1,
        height: 1,
        depth_or_array_layers: 1,
    };
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("white decal"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    gpu.queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &[255; 4],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        size,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("white decal"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

impl Renderer {
    /// How many effect textures the renderer holds (see [`Renderer::effect_texture`]), and their
    /// bytes.
    pub fn effect_texture_count(&self) -> (usize, u64) {
        (
            self.effect_textures.groups.borrow().len(),
            self.effect_textures.bytes.get(),
        )
    }

    /// Upload `texture` for particles and return its index, for [`ParticleBatch::texture`]. The
    /// texture is kept until the renderer is dropped, and a texture of the same name is uploaded
    /// once, so the textures of a session are bounded by the distinct names it draws.
    pub fn effect_texture(&self, gpu: &Gpu, texture: &Texture) -> usize {
        if let Some(&index) = self.effect_textures.by_name.borrow().get(&texture.name) {
            return index;
        }
        // Keep the texture's authored minification levels. Procedural sprites and
        // decoded atlases without authored levels retain their original single level.
        let lower = if texture
            .compressed
            .as_ref()
            .is_some_and(|data| data.mips.len() > 1)
        {
            crate::gpu::texture_levels(texture, false)
        } else {
            Vec::new()
        };
        let base = texture.pixels();
        let mips: Vec<_> = std::iter::once((texture.width, texture.height, base.as_ref()))
            .chain(
                lower
                    .iter()
                    .map(|(width, height, rgba)| (*width, *height, rgba.as_slice())),
            )
            .collect();
        let bytes = mips.iter().map(|(_, _, rgba)| rgba.len() as u64).sum::<u64>();
        let gpu_texture = crate::gpu::upload_rgba(&gpu.device, &gpu.queue, texture, mips);
        let view = gpu_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("particle texture"),
            layout: &self.particle_texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        self.effect_textures
            .bytes
            .set(self.effect_textures.bytes.get() + bytes);
        let mut groups = self.effect_textures.groups.borrow_mut();
        groups.push(group);
        let index = groups.len() - 1;
        self.effect_textures
            .by_name
            .borrow_mut()
            .insert(texture.name.clone(), index);
        index
    }

    /// Replace the layers the next frames draw: particles and the effects' point lights.
    pub fn set_layers(&self, layers: Layers) {
        *self.layers.borrow_mut() = layers;
    }

    pub fn add_overlay(&self, batch: ParticleBatch) {
        if !batch.vertices.is_empty() {
            self.layers.borrow_mut().batches.push(batch);
        }
    }

    /// The vertices in the current layers' batches (for tests and sweeps that ask whether a frame draws anything).
    pub fn layer_vertices(&self) -> usize {
        self.layers
            .borrow()
            .batches
            .iter()
            .map(|b| b.vertices.len())
            .sum()
    }

    /// Upload the particle batches of the current layers, for one frame's pass.
    pub(crate) fn prepare_particles(
        &self,
        gpu: &Gpu,
        layers: &Layers,
        refraction_view: Option<&crate::camera::Frustum>,
    ) -> Vec<PreparedBatch> {
        let groups = self.effect_textures.groups.borrow();
        // The batches of the frame go into one buffer, at their own offsets: it is kept from frame
        // to frame and grown when a frame needs more.
        let mut bytes: Vec<u8> = Vec::new();
        let mut spans = Vec::new();
        for batch in &layers.batches {
            let Some(group) = groups.get(batch.texture) else {
                continue;
            };
            if batch.vertices.is_empty() {
                continue;
            }
            let start = bytes.len() as u64;
            if let ParticleBlend::Distortion(params) = batch.blend {
                let Some(view) = refraction_view else {
                    continue;
                };
                let mut bounds = crate::scene::Aabb::EMPTY;
                for vertex in &batch.vertices {
                    bounds.include(Vec3::from(vertex.position));
                    let mut vertex = *vertex;
                    vertex.color = [
                        params.magnitude,
                        params.fade_distance,
                        params.fade_multiplier,
                        vertex.color[3],
                    ];
                    bytes.extend_from_slice(bytemuck::bytes_of(&vertex));
                }
                // An effect in another room must not trigger two full-screen targets.
                if !view.intersects_aabb(bounds.min, bounds.max) {
                    bytes.truncate(start as usize);
                    continue;
                }
            } else {
                bytes.extend_from_slice(bytemuck::cast_slice(&batch.vertices));
            }
            spans.push((batch, group, start, bytes.len() as u64));
        }
        let mut slot = self.effect_textures.vertices.borrow_mut();
        if bytes.is_empty() {
            return Vec::new();
        }
        if slot
            .as_ref()
            .is_none_or(|(_, size)| *size < bytes.len() as u64)
        {
            let size = (bytes.len() as u64).next_power_of_two().max(4096);
            let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("particles"),
                size,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            *slot = Some((buffer, size));
            #[cfg(test)]
            BUFFERS_MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let Some((buffer, _)) = slot.as_ref() else {
            return Vec::new();
        };
        gpu.queue.write_buffer(buffer, 0, &bytes);
        spans
            .into_iter()
            .map(|(batch, group, start, end)| PreparedBatch {
                blend: batch.blend,
                count: batch.vertices.len() as u32,
                vertices: buffer.clone(),
                range: start..end,
                group: group.clone(),
            })
            .collect()
    }

    pub(crate) fn stain_base_pipeline(set: &ParticlePipelines) -> &wgpu::RenderPipeline {
        &set.receiver_base
    }

    /// The pipeline of a particle batch: additive or alpha blended.
    pub(crate) fn particle_pipeline(
        set: &ParticlePipelines,
        blend: ParticleBlend,
    ) -> &wgpu::RenderPipeline {
        match blend {
            ParticleBlend::Additive => &set.additive,
            ParticleBlend::ReceiverModulate => &set.receiver_modulate,
            _ => &set.alpha,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use render::model_dragonage::AgeKey;

    /// A swung edge leaves a strip that fades and dies after the duration; a slow edge leaves none, and a cut
    /// (slow frames between two swings) is not bridged.
    #[test]
    fn a_trail_records_fast_edges_only_and_expires() {
        let edge = |x: f32| [Vec3::new(x, 0.0, 0.0), Vec3::new(x, 0.0, 1.0)];
        let mut ribbon = TrailRibbon::default();
        // 0.5 m/s: nothing recorded
        for i in 0..10 {
            ribbon.update(0.1, edge(i as f32 * 0.05), 1.0);
        }
        assert!(ribbon.is_empty());
        // 10 m/s for 3 frames: a start sample and 3 more, three quads
        for i in 0..3 {
            ribbon.update(0.1, edge(1.0 + i as f32), 1.0);
        }
        let mut out = Vec::new();
        ribbon.quads(0.5, &mut out);
        assert_eq!(out.len(), 3 * 6);
        assert!(out.iter().all(|v| (0.0..=1.0).contains(&v.color[3])));
        // A pause cuts the strip; a second swing starts a new one, with no quad across the gap
        ribbon.update(0.1, edge(3.0), 1.0);
        ribbon.update(0.1, edge(6.0), 1.0);
        let mut out = Vec::new();
        ribbon.quads(0.5, &mut out);
        assert_eq!(
            out.len(),
            4 * 6,
            "the second swing joins the first only through the cut sample"
        );
        // Everything is older than the duration after a while
        for _ in 0..12 {
            ribbon.update(0.1, edge(6.0), 1.0);
        }
        assert!(ribbon.is_empty());
    }

    #[test]
    fn a_swing_turns_on_an_arc_and_survives_brief_deceleration() {
        let edge =
            |centre: Vec3, direction: Vec3| [centre - direction * 0.5, centre + direction * 0.5];
        let mut ribbon = TrailRibbon::default();
        ribbon.update(0.1, edge(Vec3::ZERO, Vec3::Z), 1.0);
        ribbon.update(0.1, edge(Vec3::X, Vec3::Y), 1.0);
        assert!(ribbon.samples.len() > 2);
        for (a, b) in ribbon.samples.iter().zip(ribbon.samples.iter().skip(1)) {
            let a = (a.1[1] - a.1[0]).normalize();
            let b = (b.1[1] - b.1[0]).normalize();
            assert!(a.dot(b).clamp(-1.0, 1.0).acos() <= TRAIL_MAX_ANGLE + 1e-4);
        }
        for (_, sample, _) in &ribbon.samples {
            assert!(((sample[1] - sample[0]).length() - 1.0).abs() < 1e-5);
        }
        ribbon.update(0.1, edge(Vec3::X * 1.2, Vec3::Y), 1.0);
        assert!(
            !ribbon.cut,
            "deceleration within a swing should remain connected"
        );
        ribbon.update(0.1, edge(Vec3::X * 1.2, Vec3::Y), 1.0);
        assert!(ribbon.cut, "stationary edges still cut the strip");
    }

    #[test]
    fn a_fast_rotation_about_a_stationary_midpoint_records_a_trail() {
        let mut ribbon = TrailRibbon::default();
        ribbon.update(0.1, [-Vec3::Z, Vec3::Z], 1.0);
        ribbon.update(0.1, [-Vec3::Y, Vec3::Y], 1.0);
        assert!(
            !ribbon.is_empty(),
            "a rotating blade sweeps space even with a stationary centre"
        );
    }

    fn params() -> EmitterParams {
        EmitterParams {
            material: String::new(),
            material_library: String::new(),
            birth_rate: 10.0,
            birth_rate_range: 0.0,
            life: 1.0,
            life_range: 0.0,
            scale_range: 0.0,
            initial_speed: 0.0,
            initial_speed_range: 0.0,
            acceleration: 0.0,
            rotation_speed: 0.0,
            rotation_speed_range: 0.0,
            rotational_acceleration: 0.0,
            spawn_spread: [0.0; 2],
            movement_spread: [0.0; 2],
            movement_rate: 0.0,
            gravity_multiplier: 0.0,
            target_attraction: 0.0,
            target_radius: 0.0,
            world_acceleration: [0.0; 3],
            object_space_acceleration: false,
            initial_rotation: 0.0,
            initial_rotation_range: 0.0,
            color_multiplier: [1.0; 4],
            scale_multiplier: [1.0; 2],
            orientation: 0,
            inheritance: 0,
            age_map: vec![],
            flipbook_rows: 1,
            flipbook_columns: 1,
            flipbook_fps: 0.0,
            flipbook_random_start: false,
            flipbook_type: 0,
            lod: 0,
            burst: false,
            splat: [0.0; 2],
            splat_colour: [1.0; 4],
            link_particles: false,
            linked_uv_distribution: 0,
            follow_path: false,
            physics: false,
            bounciness: 0.0,
            physics_spawn: false,
            mesh_model: String::new(),
        }
    }

    #[test]
    fn shared_wind_advects_only_eligible_ambient_particles() {
        let mut mist = params();
        mist.material = "fx_st_cloud".into();
        let response = crate::wind::response(&mist, "vfx_height_fog_p", "", "");
        assert!(response > 0.0);
        let smoke = crate::wind::response(&mist, "fxe_smoke_large_p", "", "");
        assert!(smoke > response);
        assert_eq!(crate::wind::response(&mist, "fxa_poison_aoe", "smoke", ""), 0.0);
        mist.follow_path = true;
        assert_eq!(crate::wind::response(&mist, "vfx_height_fog_p", "", ""), 0.0);
        mist.follow_path = false;

        let mut calm = Emitter::new(mist.clone(), Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        let mut outside = Emitter::new(mist, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        outside.wind_response = response;
        let air = Vec2::new(2.0, -0.4);
        for _ in 0..2 {
            calm.update_with_wind(0.1, Mat4::IDENTITY, air);
            outside.update_with_wind(0.1, Mat4::IDENTITY, air);
        }
        let offset = outside.particles[0].position - calm.particles[0].position;
        assert!(offset.abs_diff_eq((0.1 * response * air).extend(0.0), 1e-6));
        assert_eq!(outside.particles[0].velocity, calm.particles[0].velocity);
    }

    #[test]
    fn birth_rate_gives_particles_per_second() {
        let mut e = Emitter::new(params(), Mat4::IDENTITY, 0, ParticleBlend::Alpha, 7);
        for _ in 0..100 {
            e.update(0.1, Mat4::IDENTITY);
        }
        // Ten seconds at ten per second, of which the ones born in the last life of one second are
        // alive (a rounding of the count either way is fine).
        assert!((9..=11).contains(&e.len()), "{}", e.len());
    }

    #[test]
    fn a_burst_emitter_births_its_count_once_and_not_per_second() {
        let mut p = params();
        p.burst = true;
        p.birth_rate = 3.0;
        p.life = 1.0;
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        for _ in 0..20 {
            e.update(0.1, Mat4::IDENTITY);
        }
        assert_eq!(
            e.len(),
            0,
            "a burst emitter that was not armed births nothing"
        );
        e.fire_burst();
        e.update(0.01, Mat4::IDENTITY);
        assert_eq!(
            e.len(),
            3,
            "the burst comes at the next update, not after 1/rate seconds"
        );
        for _ in 0..20 {
            e.update(0.1, Mat4::IDENTITY);
        }
        assert_eq!(
            e.len(),
            0,
            "and it does not go on (the first three have died by now)"
        );
        e.fire_burst();
        e.fire_burst();
        e.update(0.01, Mat4::IDENTITY);
        assert_eq!(e.len(), 6, "two events in a step make two bursts");
    }

    #[test]
    fn particles_die_after_their_life_and_a_stopped_emitter_goes_idle() {
        let mut e = Emitter::new(params(), Mat4::IDENTITY, 0, ParticleBlend::Alpha, 3);
        e.update(0.5, Mat4::IDENTITY);
        assert_eq!(e.len(), 5);
        e.birthing = false;
        e.update(1.0, Mat4::IDENTITY);
        assert_eq!(e.len(), 0, "all of them have reached their one-second life");
        assert!(e.is_idle());
    }

    /// The linked path uses age Y as its width and closes the strip at the emitter.
    #[test]
    fn linked_particles_make_one_strip_from_the_oldest_particle_to_the_emitter() {
        let mut p = params();
        p.initial_speed = 1.0;
        p.life = 5.0;
        p.birth_rate = 10.0;
        p.link_particles = true;
        p.orientation = 3;
        p.age_map = vec![AgeKey {
            percent: 0.0,
            scale: [2.0, 0.25],
            color: [1.0; 4],
        }];
        let transform = Mat4::from_translation(Vec3::X);
        let mut e = Emitter::new(p, transform, 0, ParticleBlend::Alpha, 3);
        e.size_scale = 2.25;
        for _ in 0..4 {
            e.update(0.1, transform);
        }
        let n = e.len();
        assert!(n >= 3, "{n} particles");
        let (right, up) = billboard_basis(Vec3::Y);
        let mut out = Vec::new();
        e.quads(right, up, &mut out);
        assert_eq!(out.len(), n * 6);
        assert_eq!(out[0].uv, [1.0, 0.0]);
        assert_eq!(out[1].uv, [0.0, 0.0]);
        assert_eq!(out[out.len() - 2].uv, [0.0, 1.0]);
        let point = |i: usize| Vec3::from(out[i].position);
        let width = point(1) - point(0);
        assert!((width.length() - 0.5).abs() < 1e-6, "{width:?}");
        assert!(((point(out.len() - 2) + point(out.len() - 1)) * 0.5).abs_diff_eq(Vec3::X, 1e-6));

        // A linked contact sheet spans one cell instead of displaying the whole atlas.
        e.params.flipbook_rows = 4;
        e.params.flipbook_columns = 8;
        e.params.flipbook_fps = 24.0;
        e.update(0.5, transform);
        out.clear();
        e.quads(right, up, &mut out);
        assert_eq!(out.len(), e.len() * 6);
        let (col, row) = (4, 1); // 12 frames of emitter time.
        for vertex in &out {
            assert!(vertex.uv[0] >= col as f32 / 8.0 && vertex.uv[0] <= (col + 1) as f32 / 8.0);
            assert!(vertex.uv[1] >= row as f32 / 4.0 && vertex.uv[1] <= (row + 1) as f32 / 4.0);
        }
    }

    #[test]
    fn physics_particles_bounce() {
        let mut p = params();
        p.physics = true;
        p.initial_speed = 0.0;
        p.life = 5.0;
        p.birth_rate = 20.0;
        let mut e = Emitter::new(
            p,
            Mat4::from_translation(Vec3::Z),
            0,
            ParticleBlend::Alpha,
            3,
        );
        e.floor = Some(0.0);
        let mut lowest = f32::MAX;
        let mut rebounded = false;
        for _ in 0..60 {
            e.update(0.05, Mat4::from_translation(Vec3::Z));
            let v = e.particles[0].velocity.z;
            lowest = lowest.min(e.particles[0].position.z);
            rebounded |= v > 0.0;
        }
        assert!(lowest >= -1e-4, "never below the floor: {lowest}");
        assert!(rebounded, "it rose again after hitting the floor");
    }

    #[test]
    fn particles_move_along_the_emitter_axis() {
        let mut p = params();
        p.initial_speed = 2.0;
        p.life = 5.0;
        p.birth_rate = 1.0;
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 9);
        e.update(1.0, Mat4::IDENTITY);
        assert_eq!(e.len(), 1);
        let before = e.particles[0].position;
        e.update(1.0, Mat4::IDENTITY);
        let moved = e.particles[0].position - before;
        assert!((moved - Vec3::Z * 2.0).length() < 1e-4, "{moved:?}");
    }

    #[test]
    fn acceleration_is_a_rate_on_the_velocity_not_a_push() {
        // Speed 0 with a negative "acceleration" stays still (the fire crust's rings)
        let mut p = params();
        p.acceleration = -4.0;
        p.life = 5.0;
        p.birth_rate = 1.0;
        let mut e = Emitter::new(p.clone(), Mat4::IDENTITY, 0, ParticleBlend::Alpha, 9);
        e.update(1.0, Mat4::IDENTITY);
        e.update(1.0, Mat4::IDENTITY);
        assert!(e.particles[0].velocity.length() < 1e-6);
        // Speed 2 along the axis decays: v' = v (1 + a dt)
        p.initial_speed = 2.0;
        p.acceleration = -0.5;
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 9);
        e.update(1.0, Mat4::IDENTITY);
        e.update(0.1, Mat4::IDENTITY);
        assert!((e.particles[0].velocity.z - 2.0 * (1.0 - 0.05)).abs() < 1e-4);
    }

    #[test]
    fn target_attraction_pulls_particles_in_and_the_radius_takes_them() {
        let mut p = params();
        p.life = 50.0;
        p.birth_rate = 1.0;
        p.target_attraction = 20.0;
        p.target_radius = 0.5;
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 9);
        e.target = Some(Vec3::new(4.0, 0.0, 0.0));
        e.update(1.0, Mat4::IDENTITY);
        assert_eq!(e.particles.len(), 1);
        e.birthing = false;
        let mut closest = f32::MAX;
        for _ in 0..200 {
            e.update(0.02, Mat4::IDENTITY);
            if let Some(p) = e.particles.first() {
                closest = closest.min(p.position.distance(Vec3::new(4.0, 0.0, 0.0)));
            }
        }
        assert!(
            e.particles.is_empty(),
            "the particle reached the target's radius and went"
        );
        assert!(closest < 4.0, "and was drawn in first: {closest}");
    }

    #[test]
    fn object_spawn_flag_does_not_override_particle_world_acceleration() {
        let mut p = params();
        p.physics_spawn = true;
        p.world_acceleration = [0.0, 0.0, 5.0];
        p.acceleration = -5.0;
        p.life = 1.0;
        p.birth_rate = 10.0;
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Additive, 9);
        e.update(0.1, Mat4::IDENTITY);
        e.birthing = false;
        for _ in 0..10 {
            e.update(0.01, Mat4::IDENTITY);
        }
        assert!(
            e.particles[0].position.z > 0.0,
            "world acceleration lifts the particle"
        );
        assert!(e.particles[0].velocity.z > 0.0);
    }

    #[test]
    fn the_world_acceleration_lifts_a_still_particle() {
        let mut p = params();
        p.world_acceleration = [0.0, 0.0, 4.0];
        p.life = 5.0;
        p.birth_rate = 1.0;
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 9);
        e.update(1.0, Mat4::IDENTITY);
        for _ in 0..10 {
            e.update(0.1, Mat4::IDENTITY);
        }
        // After a second: v = 4 m/s
        assert!((e.particles[0].velocity.z - 4.0).abs() < 1e-3);
    }

    #[test]
    fn the_spread_is_an_angle_in_degrees() {
        let mut p = params();
        p.initial_speed = 1.0;
        p.spawn_spread = [30.0, 30.0];
        p.life = 5.0;
        p.birth_rate = 200.0;
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 11);
        e.update(1.0, Mat4::IDENTITY);
        assert!(e.len() > 100);
        // The speed stays 1 and no direction leaves the cone by more than the two tilts
        let widest = e
            .particles
            .iter()
            .map(|p| p.velocity.angle_between(Vec3::Z))
            .fold(0.0f32, f32::max);
        assert!(e
            .particles
            .iter()
            .all(|p| (p.velocity.length() - 1.0).abs() < 1e-4));
        assert!(
            widest > 20f32.to_radians() && widest < 44f32.to_radians(),
            "{widest}"
        );
    }

    #[test]
    fn a_particle_of_an_inheriting_emitter_follows_it() {
        let mut p = params();
        p.life = 5.0;
        p.birth_rate = 1.0;
        let mut still = Emitter::new(p.clone(), Mat4::IDENTITY, 0, ParticleBlend::Alpha, 9);
        p.inheritance = 1;
        let mut follows = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 9);
        for e in [&mut still, &mut follows] {
            e.update(1.0, Mat4::IDENTITY);
            e.birthing = false;
            e.update(0.1, Mat4::from_translation(Vec3::new(3.0, 0.0, 0.0)));
        }
        assert!(still.particles[0].position.x.abs() < 1e-4);
        assert!((follows.particles[0].position.x - 3.0).abs() < 1e-4);
    }

    /// Pass 324: an emitter on a creature's hook has the creature's scale on its quads twice
    /// (`FUN_00550860`: width times the owner's `+0x5c` factor, then the corner offset times it again), so
    /// the hero's flame (Dwarf, 0.73) is 0.53 of the width an area's fire of the same data has.
    #[test]
    fn a_quad_takes_its_owners_size_scale() {
        let mut p = params();
        p.age_map = vec![AgeKey {
            percent: 0.0,
            scale: [0.4, 0.4],
            color: [1.0; 4],
        }];
        let (right, up) = billboard_basis(Vec3::Y);
        let width_at = |scale: f32| {
            let mut e = Emitter::new(p.clone(), Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
            e.size_scale = scale;
            e.update(0.1, Mat4::IDENTITY);
            let mut out = Vec::new();
            e.quads(right, up, &mut out);
            let xs: Vec<f32> = out
                .iter()
                .map(|v| Vec3::from(v.position).dot(right))
                .collect();
            xs.iter().cloned().fold(f32::MIN, f32::max)
                - xs.iter().cloned().fold(f32::MAX, f32::min)
        };
        let full = width_at(1.0);
        assert!((width_at(0.5) - full * 0.5).abs() < 1e-4);
        assert!(full > 0.0);
    }

    #[test]
    fn picking_uses_rendered_particle_size_and_visibility() {
        let mut p = params();
        p.age_map = vec![AgeKey {
            percent: 0.0,
            scale: [0.4, 0.3],
            color: [1.0; 4],
        }];
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        let emitter = Mat4::from_translation(Vec3::new(2.0, 0.0, 1.0));
        e.update(0.1, emitter);
        let (position, extent) = e.pick_spheres().next().unwrap();
        let (right, up) = billboard_basis(Vec3::Y);
        let mut vertices = Vec::new();
        e.quads(right, up, &mut vertices);
        for vertex in vertices.iter().take(6) {
            let radius = position.distance(Vec3::from(vertex.position));
            assert!((radius - extent).abs() < 1e-4);
        }
        e.user_color[3] = 0.0;
        assert_eq!(e.pick_spheres().count(), 0);
    }

    #[test]
    fn a_quad_is_the_age_maps_scale_times_the_multiplier() {
        let mut p = params();
        p.scale_multiplier = [2.0, 2.0];
        p.age_map = vec![AgeKey {
            percent: 0.0,
            scale: [0.25, 0.25],
            color: [1.0, 1.0, 1.0, 1.0],
        }];
        p.color_multiplier = [1.0, 1.0, 1.0, 10.0];
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        e.update(0.1, Mat4::IDENTITY);
        let (right, up) = billboard_basis(Vec3::Y);
        let mut out = Vec::new();
        e.quads(right, up, &mut out);
        let xs: Vec<f32> = out
            .iter()
            .map(|v| Vec3::from(v.position).dot(right))
            .collect();
        let width = xs.iter().cloned().fold(f32::MIN, f32::max)
            - xs.iter().cloned().fold(f32::MAX, f32::min);
        // The age map's 0.25 times the multiplier 2 is the quad's width (pass 279: not twice that)
        assert!((width - 0.5).abs() < 1e-4, "{width}");
        // The multiplier's alpha of 10 saturates to 1 (the engine clamps the colour).
        assert_eq!(out[0].color[3], 1.0);
    }

    #[test]
    fn camera_facing_particles_put_age_x_on_the_vertical_texture_axis() {
        let mut p = params();
        p.orientation = 0;
        p.age_map = vec![AgeKey {
            percent: 0.0,
            scale: [2.0, 1.0],
            color: [1.0; 4],
        }];
        let (right, up) = billboard_basis(Vec3::Y);
        let quad = |angle: f32| {
            let mut params = p.clone();
            params.initial_rotation = angle;
            let mut emitter = Emitter::new(params, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
            emitter.update(0.1, Mat4::IDENTITY);
            let mut out = Vec::new();
            emitter.quads(right, up, &mut out);
            out
        };
        let extent = |vertices: &[ParticleVertex], axis: Vec3| {
            let projection = |v: &ParticleVertex| Vec3::from(v.position).dot(axis);
            vertices
                .iter()
                .map(projection)
                .fold(f32::NEG_INFINITY, f32::max)
                - vertices
                    .iter()
                    .map(projection)
                    .fold(f32::INFINITY, f32::min)
        };
        let upright = quad(0.0);
        assert!((extent(&upright, right) - 1.0).abs() < 1e-5);
        assert!((extent(&upright, up) - 2.0).abs() < 1e-5);
        // The marked retail sheet stays upright: U goes right and V goes down.
        assert_eq!(upright[0].uv, [0.0, 1.0]);
        assert_eq!(upright[1].uv, [1.0, 1.0]);
        assert_eq!(upright[2].uv, [1.0, 0.0]);
        let rotated = quad(std::f32::consts::FRAC_PI_2);
        assert!((extent(&rotated, right) - 2.0).abs() < 1e-5);
        assert!((extent(&rotated, up) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn a_torch_flame_quad_is_a_metre_long_and_half_a_metre_across() {
        // `fxe_fire_small_p`, `Flame`: age map scale (1.0, 0.5), multipliers 1, orientation 3 (along the velocity)
        let mut p = params();
        p.orientation = 3;
        p.initial_speed = 1.0;
        p.scale_multiplier = [1.0, 1.0];
        p.age_map = vec![AgeKey {
            percent: 0.0,
            scale: [1.0, 0.5],
            color: [1.0; 4],
        }];
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        e.update(0.1, Mat4::IDENTITY);
        for view in [Vec3::Y, Vec3::new(1.0, 2.0, 3.0).normalize(), Vec3::Z] {
            let (right, up) = billboard_basis(view);
            let mut out = Vec::new();
            e.quads(right, up, &mut out);
            let at = |i: usize| Vec3::from(out[i].position);
            let length = at(1) - at(0);
            let width = at(2) - at(1);
            assert!((length - Vec3::Z).length() < 1e-3, "{length:?}");
            assert!((width.length() - 0.5).abs() < 1e-3, "{width:?}");
            assert!(width.z.abs() < 1e-3, "{width:?}");
            assert_eq!(out[0].uv, [1.0, 1.0]);
            assert_eq!(out[1].uv, [1.0, 0.0]);
            assert_eq!(out[2].uv, [0.0, 0.0]);
        }
    }

    #[test]
    fn a_velocity_billboard_faces_the_eye_even_when_the_particle_is_off_centre() {
        let mut params = params();
        params.orientation = 3;
        params.initial_speed = 1.0;
        let mut emitter = Emitter::new(params, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        emitter.update(0.1, Mat4::IDENTITY);
        let (right, up) = billboard_basis(Vec3::Y);
        let eye = Vec3::new(4.0, -10.0, 5.0);
        let mut vertices = Vec::new();
        emitter.quads_shifted(right, up, Some(eye), &mut vertices);
        let point = |i: usize| Vec3::from(vertices[i].position);
        let width = (point(2) - point(1)).normalize();
        let length = (point(1) - point(0)).normalize();
        assert!(length.abs_diff_eq(Vec3::Z, 1e-5));
        assert!(width.dot(eye - emitter.origin().unwrap()).abs() < 1e-5);
        assert!(width.y.abs() > 0.1);
    }

    #[test]
    fn the_colour_is_saturated_after_the_multiplier() {
        let mut p = params();
        p.age_map = vec![AgeKey {
            percent: 0.0,
            scale: [0.5, 0.5],
            color: [0.8, 0.4, 0.1, 0.5],
        }];
        // 0.8 times 2 is 1.6 (clamped to 1); 0.4 times 0.5 and the alpha 0.5 times 0.5 stay
        p.color_multiplier = [2.0, 0.5, 0.0, 0.5];
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        e.update(0.1, Mat4::IDENTITY);
        let (right, up) = billboard_basis(Vec3::Y);
        let mut out = Vec::new();
        e.quads(right, up, &mut out);
        assert_eq!(out[0].color, [1.0, 0.2, 0.0, 0.25]);
        // A negative product is held at 0, not wrapped
        let mut p = params();
        p.color_multiplier = [-1.0, 1.0, 1.0, 1.0];
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        e.update(0.1, Mat4::IDENTITY);
        let mut out = Vec::new();
        e.quads(right, up, &mut out);
        assert_eq!(out[0].color[0], 0.0);
    }

    /// Pass 262: the effect's user colour (a `vfx_base` `Tint`) multiplies the saturated vertex colour, as the vfx pixel
    /// shaders do. A white flame under the flaming weapon's orange tint comes out orange; the default leaves it white.
    #[test]
    fn the_effects_user_colour_multiplies_the_saturated_colour() {
        let mut p = params();
        p.age_map = vec![AgeKey {
            percent: 0.0,
            scale: [0.5, 0.5],
            color: [1.0, 1.0, 1.0, 1.0],
        }];
        // The multiplier 2 saturates first (to 1), so the tint is the only thing that makes the flame orange
        p.color_multiplier = [2.0; 4];
        let (right, up) = billboard_basis(Vec3::Y);
        let mut plain = Emitter::new(p.clone(), Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        plain.update(0.1, Mat4::IDENTITY);
        let mut out = Vec::new();
        plain.quads(right, up, &mut out);
        assert_eq!(out[0].color, [1.0; 4]);
        let mut tinted = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        tinted.user_color = [0.8, 0.3, 0.1, 1.0];
        tinted.update(0.1, Mat4::IDENTITY);
        let mut out = Vec::new();
        tinted.quads(right, up, &mut out);
        assert_eq!(out[0].color, [0.8, 0.3, 0.1, 1.0]);
    }

    /// Pass 240: the emitter's alpha factor (`+0x4F4`, `FUN_00467380`) fades the particles out over
    /// a second once the camera is beyond the distance of the emitter's class, and back in when it
    /// comes nearer; an emitter faded out draws nothing. Class 0 is 2000 m.
    #[test]
    fn an_emitter_fades_out_beyond_its_class_distance_and_back_in_nearer() {
        let (right, up) = billboard_basis(Vec3::Y);
        let alpha_of = |e: &Emitter| {
            let mut out = Vec::new();
            e.quads(right, up, &mut out);
            out.first().map(|v| v.color[3])
        };
        let mut p = params();
        p.lod = 2; // 30 m
        p.age_map = vec![AgeKey {
            percent: 0.0,
            scale: [0.5, 0.5],
            color: [1.0, 1.0, 1.0, 0.8],
        }];
        let mut e = Emitter::new(p, Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        e.update(0.1, Mat4::IDENTITY);
        // Near: the fade stays 1 and the alpha is the age map's
        e.fade_by_distance(10.0, 0.5);
        assert_eq!(e.fade(), 1.0);
        assert_eq!(alpha_of(&e), Some(0.8));
        // Beyond 30 m the fade falls by one a second: half gone after half a second
        e.fade_by_distance(31.0, 0.5);
        assert!((e.fade() - 0.5).abs() < 1e-6);
        assert!((alpha_of(&e).unwrap() - 0.4).abs() < 1e-6);
        e.fade_by_distance(31.0, 0.6);
        assert_eq!(e.fade(), 0.0);
        assert_eq!(alpha_of(&e), None, "an emitter faded out is not drawn");
        // Back inside: it comes in over a second
        e.fade_by_distance(5.0, 0.25);
        assert!((e.fade() - 0.25).abs() < 1e-6);
        // Class 0 is 2000 m: 100 m away is near
        let mut far = Emitter::new(params(), Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        far.fade_by_distance(100.0, 1.0);
        assert_eq!(far.fade(), 1.0);
    }

    #[test]
    fn a_flipbook_shows_one_cell_that_advances_with_age() {
        let mut p = params();
        p.flipbook_rows = 4;
        p.flipbook_columns = 8;
        p.flipbook_fps = 24.0;
        assert_eq!(flipbook_cell(&p, 0.0, 0.0, 0.0), (0, 0));
        // Frame 9 is column 1 of row 1; the sheet wraps at 32 frames.
        assert_eq!(flipbook_cell(&p, 0.0, 9.5 / 24.0, 0.1), (1, 1));
        assert_eq!(flipbook_cell(&p, 30.0, 4.0 / 24.0, 0.1), (2, 0));
        // No frame rate and a random start keeps the start frame.
        p.flipbook_fps = 0.0;
        p.flipbook_random_start = true;
        assert_eq!(flipbook_cell(&p, 17.2, 5.0, 0.9), (1, 2));
        // A plain texture has one cell.
        assert_eq!(flipbook_cell(&params(), 3.0, 1.0, 0.5), (0, 0));
        // A volume (type 2, its slices stacked as rows) steps through them over the particle's life.
        p.flipbook_type = 2;
        p.flipbook_rows = 8;
        p.flipbook_columns = 1;
        assert_eq!(flipbook_cell(&p, 0.0, 0.0, 0.0), (0, 0));
        assert_eq!(flipbook_cell(&p, 0.0, 0.0, 0.5), (0, 4));
        assert_eq!(flipbook_cell(&p, 0.0, 0.0, 1.0), (0, 7));
    }

    #[test]
    fn age_map_interpolates_and_clamps() {
        let keys = [
            AgeKey {
                percent: 0.0,
                scale: [0.0, 0.0],
                color: [1.0, 0.0, 0.0, 0.0],
            },
            AgeKey {
                percent: 1.0,
                scale: [2.0, 4.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
        ];
        let (scale, color) = sample_age_map(&keys, 0.5, 0.0);
        assert_eq!(scale, [1.0, 2.0]);
        assert_eq!(color[3], 0.5);
        assert_eq!(sample_age_map(&keys, 2.0, 0.0).0, [2.0, 4.0]);
        assert_eq!(sample_age_map(&[], 0.5, 0.0).0, [DEFAULT_SIZE; 2]);
    }

    #[test]
    fn material_scroll_moves_quad_and_mesh_particle_uvs() {
        let (right, up) = billboard_basis(Vec3::Y);
        let mut e = Emitter::new(params(), Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        e.update(0.1, Mat4::IDENTITY);
        let compare = |e: &mut Emitter| {
            let mut before = Vec::new();
            e.uv_offset = [0.0; 2];
            e.quads(right, up, &mut before);
            let mut after = Vec::new();
            e.uv_offset = [0.2, 0.7];
            e.quads(right, up, &mut after);
            assert!(!before.is_empty());
            for (a, b) in before.iter().zip(&after) {
                assert!((b.uv[0] - a.uv[0] - 0.2).abs() < 1e-5);
                assert!((b.uv[1] - a.uv[1] - 0.7).abs() < 1e-5);
                assert_eq!(a.position, b.position);
            }
        };
        compare(&mut e);
        e.mesh = Some(std::sync::Arc::new(vec![([0.0; 3], [0.25, 0.5]); 3]));
        compare(&mut e);
    }

    #[test]
    fn quads_face_the_camera_basis() {
        let mut e = Emitter::new(params(), Mat4::IDENTITY, 0, ParticleBlend::Alpha, 5);
        e.update(0.1, Mat4::IDENTITY);
        let (right, up) = billboard_basis(Vec3::Y);
        let mut out = Vec::new();
        e.quads(right, up, &mut out);
        assert_eq!(out.len(), 6);
        // Every corner lies in the plane through the particle, spanned by right and up.
        let centre = e.particles[0].position;
        for v in &out {
            let d = Vec3::from(v.position) - centre;
            assert!(d.dot(Vec3::Y).abs() < 1e-5, "{d:?}");
        }
    }

    #[test]
    fn billboard_basis_is_orthonormal_and_faces_the_view() {
        let (right, up) = billboard_basis(Vec3::new(0.3, 1.0, -0.2));
        assert!((right.length() - 1.0).abs() < 1e-5);
        assert!((up.length() - 1.0).abs() < 1e-5);
        assert!(right.dot(up).abs() < 1e-5);
        assert!(right.dot(Vec3::Z).abs() < 1e-5, "level right");
    }

    /// GPU (skipped without an adapter): the batches of successive frames share one vertex buffer,
    /// and it grows only when a frame needs more. A buffer per batch per frame piled up (about 80 MB
    /// a second in a fight, through the staging of the freed buffers).
    #[test]
    fn particle_batches_share_one_buffer_across_frames() {
        let gpu = match crate::gpu::headless() {
            Ok(gpu) => gpu,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let renderer = Renderer::new(&gpu, wgpu::TextureFormat::Rgba8Unorm);
        let texture = renderer.effect_texture(
            &gpu,
            &Texture {
                name: "particle".into(),
                width: 1,
                height: 1,
                rgba: vec![255; 4],
                compressed: None,
            },
        );
        let vertex = ParticleVertex {
            position: [0.0; 3],
            uv: [0.0; 2],
            color: [1.0; 4],
        };
        let layers = |count: usize| Layers {
            wind: None,
            ground_wetness: None,
            batches: vec![ParticleBatch {
                texture,
                blend: ParticleBlend::Alpha,
                vertices: vec![vertex; count],
            }],
            lights: Vec::new(),
            eye: None,
        };
        use std::sync::atomic::Ordering::Relaxed;
        let made = || BUFFERS_MADE.load(Relaxed);
        let before = made();
        let first = renderer.prepare_particles(&gpu, &layers(6), None);
        assert_eq!(made(), before + 1, "the first frame makes the buffer");
        let second = renderer.prepare_particles(&gpu, &layers(6), None);
        assert_eq!(made(), before + 1, "the next frame reuses it");
        assert_eq!(first.len(), 1);
        assert_eq!(
            second[0].range,
            0..(6 * std::mem::size_of::<ParticleVertex>()) as u64
        );
        renderer.prepare_particles(&gpu, &layers(600), None);
        assert_eq!(made(), before + 2, "a bigger frame grows the buffer once");
    }
}
