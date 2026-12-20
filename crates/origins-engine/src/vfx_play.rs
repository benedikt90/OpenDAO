//! Visual effects in play: the visuals the abilities and the scripts ask for, drawn as the particle
//! emitters and point lights of their models, and the emitters the area places (torches, braziers).
//!
//! The requests. A cast queues the ability's `ConjureVFX` on the caster, and its `VFX_Impact0` and
//! `VFX_Impact1` on the target when the cast reaches impact (see [`dragonage::effects_visual`]). A script's
//! `ApplyEffectVisualEffect` queues its visual on the target. A visual is a `vfx_base` row: its
//! `ModelName` is the model, and its phases are the model's sidecars. A type `D` row runs the
//! impact (`.impa`), the duration (`.dura`) and the cessation (`.cess`) in turn; a type `F` row
//! runs the impact only. A phase lasts its sidecar's `AnimLength` (`.gad`, field 4009: 3.4 s for
//! `fxa_fire_conj_c.dura`), or a default guess when the sidecar is missing. While a phase births,
//! the model's emitters make particles and its point lights shine. The cessation births nothing.
//! When the phases end the live particles die out, and the effect is gone.
//!
//! Attached: an effect follows its creature. Its attach point is the creature's origin raised by
//! [`ATTACH_HEIGHT`] (a guess; the install's attach nodes are not read).
//!
//! Crusts: a crust model (`fxa_fire_crust_c`) hangs its emitters on `CrustHookN` nodes, which have no
//! transform of their own. The creature's skeleton has a node of the same name under the body part's
//! bone (`CrustHook7` under `RightCollar`, the right clavicle, which is body part 10 in `crusts.gda`,
//! the part the crust's hook carries too). Each emitter under a hook follows that node's world
//! transform (the skinning of the weapons, `creature_model::attach_point`). A hook the creature has
//! no node for (the lower-arm hooks, in the armour and naked arm models read) keeps the attach point.
//!
//! A projectile's `PRJ_base` model rides the world projectile object from launch to landing.
//! The flight is independent of the time spent casting.
//!
//! The node translations and rotations of the phases' `.ani` move the emitters of their nodes (the
//! stun crust's stars turn on `dazz_spin`, see [`path_transform`]); the emitter fields the `.ani`
//! keys are read by [`phase_curves`].
//!
//! A model with a remote material (root fields 6327 to 6332: the ice crust's `ice_shard_body`, the
//! fire crust's `fx_firetwister1`) puts a decal on its creature's own meshes: the character shader
//! mixes the lit colour towards the decal by a fresnel weight (`viewer::gpu::RemoteMaterial`,
//! `shader.wgsl` `remote_material`; the exe's `ch1.psh`), and the phases' `gob_remotematerialalpha`
//! controller drives the opacity (`FUN_00542630`: property 0x23 is the remote material's alpha, not
//! a mesh's). An emitter fades out beyond the distance of its class (field 6323, `Emitter::fade_by_distance`).
//!
//! Not drawn, so unverified in the port: the `.evt` events of the phases.

use std::collections::VecDeque;

use dragonage::det::HashMap;
use std::sync::Arc;

use aurora::resman::ResMan;
use dragonage::animation::AnimEvent;
use dragonage::game_state::SoundRequest;
use dragonage::vfx::{find_effect, VisualEffect};
use dragonage::world::World;
use glam::{Mat4, Vec3};
use nwscript::ObjectId;
use render::anim_dragonage::AnimData;
use render::model_dragonage::{ModelData, ModelNode, PointLight, RemoteMaterial};
use viewer::camera::Camera;
use viewer::particles::{self, Layers};
use viewer::scene::{node_local, EmitterSource, PointLightSource, Scene, Texture};
use viewer::window::Live;

/// The colour an effect's point light gives to the scene: its model colour (or the phase's colour curve),
/// times the effect's user colour (the `Tint` of the row) when the light's model sets field 6340. The exe's
/// `FUN_0053cd90` multiplies the light's colour by the owner's `+0x2d4` to `+0x2dc` when the light's `+0x196` is
/// set, and `FUN_00546700` is what stores the tint there; both lights of the flaming weapon (row 1067) set it.
pub fn light_colour(colour: Vec3, tint: [f32; 4], owner_colour: bool) -> Vec3 {
    if owner_colour {
        colour * Vec3::new(tint[0], tint[1], tint[2])
    } else {
        colour
    }
}

/// Whether the visual effects log is on (`DAO_VFX_LOG`): each step of a visual, from its request
/// to the particles it draws, is printed as a `[vfx]` line. Read once.
pub fn log_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DAO_VFX_LOG").is_some())
}

/// Print a `[vfx]` line when [`log_on`].
macro_rules! vlog {
    ($($arg:tt)*) => {
        if $crate::vfx_play::log_on() {
            println!("[vfx] {}", format_args!($($arg)*));
        }
    };
}

/// Metres above a creature's origin where its effects attach (a guess at the chest).
const ATTACH_HEIGHT: f32 = 1.0;

/// An `.evt` clip's event list, and an event's time, id and string (`kGFF4AnimationEvent*`).
const F_EVT_LIST: u32 = 4020;
const F_EVT_TIME: u32 = 4016;
const F_EVT_ID: u32 = 4017;
const F_EVT_STRING: u32 = 4019;
/// The id of the event that arms the burst emitter its string names (every one of the 3,171 clips' id 16 events names a
/// node of its model: `the_events_of_the_burst_emitters_phases_on_real_data`).
const EVT_BURST: i64 = 16;
/// Seconds an impact phase lasts when its model has no `.impa` sidecar (a guess).
const DEFAULT_IMPACT: f32 = 1.0;
/// Seconds a duration phase lasts when its model has no `.dura` sidecar (a guess).
const DEFAULT_DURATION: f32 = 2.0;
/// Seconds a cessation phase lasts when its model has no `.cess` sidecar (a guess).
const DEFAULT_CESSATION: f32 = 0.5;
/// The `AnimLength` field of a phase's `.gad` sidecar (`kGFF4AnimationAnimLength`).
const F_ANIM_LENGTH: u32 = 4009;
/// Effects alive at once, and the emitters they and the area make, at most.
const MAX_EFFECTS: usize = 64;
/// How long a worn item's visual plays: until the item is taken off (its visual is permanent).
const WORN_VISUAL_SECONDS: f32 = 1.0e6;
const MAX_SIMS: usize = 4096;

/// A request for a visual, taken at the next frame.
enum Request {
    /// The ability's conjure visual on the caster during the cast.
    Cast {
        caster: ObjectId,
        target: ObjectId,
        ability: i32,
        delay: f32,
    },
    Impact {
        caster: ObjectId,
        target: ObjectId,
        ability: i32,
    },
    /// A script's visual `vfx` on `target`, for `duration` seconds (0 for the row's own). `worn` marks the
    /// visual of a worn item, which an unequip ends.
    Visual {
        target: ObjectId,
        vfx: i32,
        duration: f32,
        worn: bool,
    },
    /// A basic ranged attack's shot: `model` flies from `from` to `to`, leaving after `wait` and landing `length`
    /// seconds later (the hit).
    Shot {
        from: ObjectId,
        to: ObjectId,
        model: String,
        wait: f32,
        length: f32,
        arrow: Option<Arrow>,
    },
}

/// The emitter fields a phase's `.ani` animates, by the controller's name suffix
/// (`<emitter>_birthrate`, `<emitter>_agemapcolormultiplier`, ...). A census of the install's 1,094
/// effect `.ani` files found these suffixes on emitters (counts in the `gaps` notes); the engine
/// writes each value straight into the running emitter (`FUN_0053dae0`'s controller table).
#[derive(Clone, Copy, Debug, PartialEq)]
enum EmitterField {
    BirthRate,
    BirthRateRange,
    Life,
    LifeRange,
    InitialSpeed,
    InitialSpeedRange,
    Acceleration,
    GravityMultiplier,
    ScaleRange,
    /// In radians in the `.ani` (the model's own are degrees).
    SpawnSpreadX,
    SpawnSpreadY,
    MovementSpreadX,
    MovementSpreadY,
    MovementRate,
    RotationSpeedRange,
    /// Revolutions per second a particle turns (`<emitter>_initialrotationspeed`, 18 controllers: the
    /// emitter's own `rotation_speed`, which `_initialrotationspeedrange` randomises around).
    RotationSpeed,
    ColorMultiplier,
    ScaleXMultiplier,
    ScaleYMultiplier,
    WorldAcceleration,
    /// `<emitter>_targetattraction` (286 controllers) and `_targetradius` (34): the pull towards the effect's target and
    /// the radius that takes a particle in (see `particles::Emitter::target`).
    TargetAttraction,
    TargetRadius,
    /// `<emitter>_scale` (28 controllers): read as a multiplier on the quad's size (GUESSED: the node's scale is not
    /// an emitter field the model holds).
    Scale,
    /// The effect's material alpha (`gob_remotematerialalpha`): the whole effect's opacity.
    MaterialAlpha,
    /// The remote material's fresnel falloff (`gob_remotematerialfresnelfalloff`) and tint colour
    /// (`gob_remotematerialtintcolor`): the properties 0x22 and 0x21 beside the alpha's 0x23
    /// (`FUN_00542630` returns the record's +0x2c, +0 and +0x34; the names are matched by that order, not read).
    RemoteFalloff,
    RemoteTint,
    /// A splat emitter's colour (`<emitter>_splatcolormultiplier`): the decal's rgba.
    SplatColor,
    /// A light node's colour and radius (`<light>_color`, `<light>_radius`).
    LightColor,
    LightRadius,
    /// A mesh node's material colour (`<mesh>_materialcolor`), which tints its material.
    MaterialColor,
}

/// The suffixes of the emitter controllers, longest first where one ends another.
const FIELD_SUFFIXES: [(&str, EmitterField); 30] = [
    ("_birthraterange", EmitterField::BirthRateRange),
    ("_birthrate", EmitterField::BirthRate),
    ("_liferange", EmitterField::LifeRange),
    ("_life", EmitterField::Life),
    ("_initialspeedrange", EmitterField::InitialSpeedRange),
    ("_initialspeed", EmitterField::InitialSpeed),
    ("_acceleration", EmitterField::Acceleration),
    ("_gravitymultiplier", EmitterField::GravityMultiplier),
    ("_scalerange", EmitterField::ScaleRange),
    ("_spawnspreadx", EmitterField::SpawnSpreadX),
    ("_spawnspready", EmitterField::SpawnSpreadY),
    ("_movementspreadx", EmitterField::MovementSpreadX),
    ("_movementspready", EmitterField::MovementSpreadY),
    ("_invmovementspreadupdatedelay", EmitterField::MovementRate),
    (
        "_initialrotationspeedrange",
        EmitterField::RotationSpeedRange,
    ),
    ("_initialrotationspeed", EmitterField::RotationSpeed),
    ("_agemapcolormultiplier", EmitterField::ColorMultiplier),
    ("_agemapscalexmultiplier", EmitterField::ScaleXMultiplier),
    ("_agemapscaleymultiplier", EmitterField::ScaleYMultiplier),
    ("_worldaxisacceleration", EmitterField::WorldAcceleration),
    ("_targetattraction", EmitterField::TargetAttraction),
    ("_targetradius", EmitterField::TargetRadius),
    ("_scale", EmitterField::Scale),
    ("_splatcolormultiplier", EmitterField::SplatColor),
    ("_remotematerialalpha", EmitterField::MaterialAlpha),
    ("_remotematerialfresnelfalloff", EmitterField::RemoteFalloff),
    ("_remotematerialtintcolor", EmitterField::RemoteTint),
    ("_materialcolor", EmitterField::MaterialColor),
    ("_color", EmitterField::LightColor),
    ("_radius", EmitterField::LightRadius),
];

/// A controller of a phase's `.ani`: an emitter's field keyed over the phase, as `(seconds, value)`
/// keys in time order (a value has up to four components). The emitters of a crust are born only
/// through these keys (their models carry a birth rate of 0).
#[derive(Clone, Debug)]
struct Curve {
    field: EmitterField,
    keys: Vec<(f32, [f32; 4])>,
}

impl Curve {
    /// The value at `t` seconds into the phase, linear between the keys and held outside them.
    fn at4(&self, t: f32) -> [f32; 4] {
        let (Some(first), Some(last)) = (self.keys.first(), self.keys.last()) else {
            return [0.0; 4];
        };
        if t <= first.0 {
            return first.1;
        }
        if t >= last.0 {
            return last.1;
        }
        let i = self.keys.partition_point(|k| k.0 <= t).max(1);
        let ((t0, v0), (t1, v1)) = (self.keys[i - 1], self.keys[i]);
        let f = (t - t0) / (t1 - t0).max(1e-6);
        std::array::from_fn(|c| v0[c] + (v1[c] - v0[c]) * f)
    }

    /// The first component at `t`.
    #[cfg(test)]
    fn at(&self, t: f32) -> f32 {
        self.at4(t)[0]
    }

    /// Set the emitter's field to the curve's value at `t` seconds.
    fn apply(&self, params: &mut render::model_dragonage::Emitter, t: f32) {
        let v = self.at4(t);
        let x = v[0];
        let deg = 180.0 / std::f32::consts::PI;
        match self.field {
            EmitterField::BirthRate => params.birth_rate = x,
            EmitterField::BirthRateRange => params.birth_rate_range = x,
            EmitterField::Life => params.life = x,
            EmitterField::LifeRange => params.life_range = x,
            EmitterField::InitialSpeed => params.initial_speed = x,
            EmitterField::InitialSpeedRange => params.initial_speed_range = x,
            EmitterField::Acceleration => params.acceleration = x,
            EmitterField::GravityMultiplier => params.gravity_multiplier = x,
            EmitterField::ScaleRange => params.scale_range = x,
            EmitterField::SpawnSpreadX => params.spawn_spread[0] = x * deg,
            EmitterField::SpawnSpreadY => params.spawn_spread[1] = x * deg,
            EmitterField::MovementSpreadX => params.movement_spread[0] = x * deg,
            EmitterField::MovementSpreadY => params.movement_spread[1] = x * deg,
            EmitterField::MovementRate => params.movement_rate = x,
            EmitterField::RotationSpeedRange => params.rotation_speed_range = x,
            EmitterField::RotationSpeed => params.rotation_speed = x,
            EmitterField::ColorMultiplier => params.color_multiplier = v,
            EmitterField::ScaleXMultiplier => params.scale_multiplier[0] = x,
            EmitterField::ScaleYMultiplier => params.scale_multiplier[1] = x,
            EmitterField::WorldAcceleration => params.world_acceleration = [v[0], v[1], v[2]],
            EmitterField::TargetAttraction => params.target_attraction = x,
            EmitterField::TargetRadius => params.target_radius = x,
            EmitterField::Scale => params.scale_multiplier = [x, x],
            // The material alpha and the light fields are not an emitter's
            EmitterField::MaterialAlpha
            | EmitterField::RemoteFalloff
            | EmitterField::RemoteTint
            | EmitterField::SplatColor
            | EmitterField::MaterialColor
            | EmitterField::LightColor
            | EmitterField::LightRadius => {}
        }
    }
}

/// The `.ani` controller list of a phase's animation (`kGFF4AnimationControllers`), its name, its
/// keys and the animation's length (`kGFF4AnimationAnimLength`).
const F_ANI_CONTROLLERS: u32 = 4005;
const F_ANI_NAME: u32 = 4000;
const F_ANI_KEYS: u32 = 4004;
const F_ANI_KEY_TIME: u32 = 4035;
/// The key's value components (`kGFF4AnimationKeyData0` to `Data3`).
const F_ANI_KEY_VALUES: [u32; 4] = [4036, 4037, 4038, 4039];
const F_ANI_LENGTH_ANI: u32 = 4009;

/// The emitter curves of a phase's `.ani` sidecar (`fxa_fire_crust_c.impa.ani`), by the lowercase
/// name of the emitter they animate: the controllers named `<emitter><suffix>` for the suffixes of
/// [`FIELD_SUFFIXES`]. A key's time is a 16-bit fraction of the animation's length. Other
/// controllers (node translations and rotations, lights, the material alphas) are not read. Empty
/// when the phase has no `.ani`.
fn phase_curves(rm: &ResMan, model: &str, phase: &str) -> Vec<(String, Curve)> {
    let Some(ani) = aurora::filetype::from_extension("ani") else {
        return Vec::new();
    };
    let Ok(bytes) = rm.get(&format!("{model}.{phase}"), ani) else {
        return Vec::new();
    };
    let Ok(gff) = aurora::gff4::Gff4::parse(bytes) else {
        return Vec::new();
    };
    let top = gff.top_level();
    let length = top.get_f32(F_ANI_LENGTH_ANI).ok().flatten().unwrap_or(0.0);
    let Ok(Some(controllers)) = top.get_struct_list(F_ANI_CONTROLLERS) else {
        return Vec::new();
    };
    let mut curves = Vec::new();
    for controller in controllers.into_iter().flatten() {
        let Ok(Some(name)) = controller.get_string(F_ANI_NAME) else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        let Some((node, field)) = FIELD_SUFFIXES
            .iter()
            .find_map(|(suffix, field)| name.strip_suffix(suffix).map(|node| (node, *field)))
        else {
            continue;
        };
        // The keys: the controller's child 0 holds the list of `(time, value)` structs
        let Ok(Some(holder)) = controller.get_generic(F_ANI_KEYS) else {
            continue;
        };
        let Ok(Some(child)) = holder.get_struct(0) else {
            continue;
        };
        let Ok(Some(key_structs)) = child.get_struct_list(F_ANI_KEYS) else {
            continue;
        };
        let mut keys: Vec<(f32, [f32; 4])> = key_structs
            .into_iter()
            .flatten()
            .filter_map(|key| {
                let time = key.get_uint(F_ANI_KEY_TIME).ok().flatten()?;
                let mut value = [0.0; 4];
                for (slot, label) in value.iter_mut().zip(F_ANI_KEY_VALUES) {
                    *slot = key.get_f32(label).ok().flatten().unwrap_or(0.0);
                }
                Some((time as f32 / 65535.0 * length, value))
            })
            .collect();
        keys.sort_by(|a, b| a.0.total_cmp(&b.0));
        if !keys.is_empty() {
            curves.push((node.to_string(), Curve { field, keys }));
        }
    }
    curves
}

/// One phase of an effect: its model's emitters birth for `length` seconds, if `birth` is set.
struct Phase {
    model: Arc<ModelData>,
    length: f32,
    birth: bool,
    /// The FEV event the row plays when this phase starts (`SoundImpact`, `SoundDuration` or
    /// `SoundCessation`), if any.
    sound: Option<String>,
    /// The emitter curves of the phase's `.ani`, by the lowercase emitter name.
    curves: Vec<(String, Curve)>,
    /// The phase's `.ani`: the node translations and rotations its channels key (the spinning stars
    /// of the stun crust), applied to the nodes of the model.
    anim: Option<Arc<AnimData>>,
    /// The phase's `.evt` events that arm a burst emitter (event id 16 naming the emitter's node): the time in
    /// seconds from the phase's start and the lowercase node name.
    bursts: Vec<(f32, String)>,
    /// The clip's own length when the phase repeats it (a `.dura` phase runs its clip over and over while the effect
    /// lasts; pass 737), 0 for a phase that plays its clip once.
    cycle: f32,
    clip_offset: f32,
    clip_speed: f32,
}

impl Phase {
    /// The time into the clip at `age` seconds into the phase: wraps around [`Phase::cycle`] for a repeated clip.
    fn clip_time(&self, age: f32) -> f32 {
        clip_time(self.clip_offset + age * self.clip_speed, self.cycle)
    }
}

/// `age` wrapped around `cycle` seconds (no wrap for a cycle of 0).
fn clip_time(age: f32, cycle: f32) -> f32 {
    if cycle > 0.0 {
        age % cycle
    } else {
        age
    }
}

/// The `.evt` events of phase `phase` of `model` that fire a burst emitter (`FUN_00549800`): id 16, its string the
/// emitter node's name. Sorted by time.
fn phase_bursts(rm: &ResMan, model: &str, phase: &str) -> Vec<(f32, String)> {
    let Some(evt) = aurora::filetype::from_extension("evt") else {
        return Vec::new();
    };
    let Ok(bytes) = rm.get(&format!("{model}.{phase}"), evt) else {
        return Vec::new();
    };
    let Ok(gff) = aurora::gff4::Gff4::parse(bytes) else {
        return Vec::new();
    };
    let Ok(Some(list)) = gff.top_level().get_struct_list(F_EVT_LIST) else {
        return Vec::new();
    };
    let mut out: Vec<(f32, String)> = list
        .into_iter()
        .flatten()
        .filter(|e| e.get_sint(F_EVT_ID).ok().flatten() == Some(EVT_BURST))
        .filter_map(|e| {
            let time = e.get_f32(F_EVT_TIME).ok().flatten()?;
            let name = e.get_string(F_EVT_STRING).ok().flatten()?;
            Some((time, name.to_ascii_lowercase()))
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

/// The phase's node animation (`<model>.<phase>.ani`), or None when it has none or does not parse.
fn phase_animation(rm: &ResMan, model: &str, phase: &str) -> Option<Arc<AnimData>> {
    let ani = aurora::filetype::from_extension("ani")?;
    let bytes = rm.get(&format!("{model}.{phase}"), ani).ok()?;
    match AnimData::parse(&bytes) {
        Ok(anim) => Some(Arc::new(anim)),
        Err(e) => {
            vlog!("{model}.{phase}.ani: not read as a node animation: {e:#}");
            None
        }
    }
}

/// A node on the way from a model's root to an emitter: its name and bind transform (the node's
/// own, from the model), which the phase's `.ani` channels of the same name move.
#[derive(Clone, Debug)]
struct PathNode {
    name: String,
    position: [f32; 3],
    rotation: [f32; 4],
    /// The body part of a crust hook node (MMH field 6235), `None` for any other node.
    part: Option<u32>,
}

/// A crust hook of an effect, as the creature is asked for it: the hook node's name, its body part (the exe binds
/// the hook to the node of the target with the same part, not the same name: pass 315), and the hand slot of the
/// worn item the effect is made by (a weapon crust burns on that weapon's own hook).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HookRef {
    pub name: String,
    pub part: Option<u32>,
    pub slot: Option<u32>,
}

/// The transform of a path node at `t` seconds. A `<node>_translation` or `<node>_rotation` channel
/// of the phase's `.ani` REPLACES that part of the node's bind transform, and a part with no channel
/// keeps its bind. Decoded from DAOrigins.exe (pass 233): the controller name maps to a node
/// property (`FUN_0055d770`: Rotation 0, Translation 1; `FUN_0055dbe0` gives the property's slot in
/// the node), and the animation blend (`FUN_00544f30`, called for every animation by `FUN_00549e30`)
/// ends by storing the sampled value into that property (`**(param_1 + 0x10) = value`). Creature
/// bones and effect nodes take the same path. The tested effect tracks use absolute keys.
fn path_transform(node: &PathNode, anim: Option<&AnimData>, t: f32) -> Mat4 {
    let Some(channels) = anim.and_then(|a| a.sample_channels(&node.name, t)) else {
        return node_local(node.position, node.rotation);
    };
    node_local(
        channels.position.unwrap_or(node.position),
        channels.rotation.unwrap_or(node.rotation),
    )
}

/// The product of the transforms of a path, from its first node to its last, at `t` seconds.
fn path_product(path: &[PathNode], anim: Option<&AnimData>, t: f32) -> Mat4 {
    path.iter()
        .fold(Mat4::IDENTITY, |m, node| m * path_transform(node, anim, t))
}

/// The sound of a row's phase, empty cells giving none.
fn phase_sound(sound: &str) -> Option<String> {
    (!sound.is_empty()).then(|| sound.to_string())
}

/// A projectile in flight: its effect's attach point moves from the caster to `to` over `length`
/// seconds, which is the cast's delay, so it lands when the impact (the damage) does.
struct Flight {
    to: ObjectId,
    length: f32,
    elapsed: f32,
    arrow: Option<Arrow>,
}

/// The animation clock drives a single mesh from pickup through release.
/// An arrow in flight keeps its launch point even as the shooter recovers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Arrow {
    start: f32,
    pickup: f32,
    release: f32,
    last_nock: Option<(f32, Vec3)>,
    launch: Option<Vec3>,
}

impl Arrow {
    pub fn new(start: f32, pickup: f32, release: f32) -> Self {
        Self { start, pickup, release, last_nock: None, launch: None }
    }

    fn transform(
        &mut self,
        age: f32,
        duration: f32,
        hands: Option<(Vec3, Vec3)>,
        fallback: Vec3,
        target: Vec3,
    ) -> Option<Mat4> {
        let elapsed = age - self.release;
        let (origin, direction) = if elapsed < 0. {
            if age < self.pickup {
                return None;
            }
            let (nock, grip) = hands?;
            self.last_nock = Some((age, nock));
            // Prop02 is at the centre of the fist. Keep the shaft above the fingers.
            (nock, grip + Vec3::Z * 0.07 - nock)
        } else {
            // Sample the release between animation frames, then detach completely.
            let launch = *self.launch.get_or_insert_with(|| match (self.last_nock, hands) {
                (Some((prev, p)), Some((q, _))) if age > prev => {
                    p.lerp(q, ((self.release - prev) / (age - prev)).clamp(0., 1.))
                }
                (Some((_, p)), _) => p,
                (_, Some((q, _))) => q,
                _ => fallback,
            });
            let t = (elapsed / duration).clamp(0., 1.);
            (launch.lerp(target, t), target - launch)
        };
        // Stock arrow meshes start at the nock and extend along +Y.
        let rotation = glam::Quat::from_rotation_arc(Vec3::Y, direction.try_normalize().unwrap_or(Vec3::Y));
        Some(Mat4::from_rotation_translation(rotation, origin))
    }
}

/// An effect in play: a visual attached to a creature, running through its phases.
struct Effect {
    id: u32,
    attach: ObjectId,
    /// The `vfx_base` row the effect plays (0 for a projectile, which is not a row's own visual).
    row: i32,
    /// Whether it is a worn item's visual (ended by its unequip).
    worn: bool,
    /// The hand slot of the worn weapon whose visual this is (its hooks carry the effect), when it is a weapon's.
    weapon_slot: Option<u32>,
    /// Seconds before the first phase starts (the impact's delay).
    wait: f32,
    /// The phases not begun yet, first first.
    phases: VecDeque<Phase>,
    /// The phase running, if one has begun, and the seconds left in it.
    current: Option<Phase>,
    left: f32,
    /// The point lights of the running phase, with their node transforms.
    lights: Vec<EffectLight>,
    /// The meshes of the running phase's model (shields, rings, roots), drawn as textured triangles.
    meshes: Vec<EffectMesh>,
    /// The splat decals of the running phase (the blood pools), laid on the ground under the effect.
    splats: Vec<EffectSplat>,
    /// Set for a projectile: the effect flies from `attach` to its target.
    flight: Option<Flight>,
    /// Retained world position and authored landing phase after a projectile object is removed.
    landing_anchor: Option<Mat4>,
    landing_phase: Option<Phase>,
    /// The remote material of the effect's model (a decal on the creature's body), if it has one.
    remote: Option<EffectRemote>,
    /// The effect's user colour: its `vfx_base` row's `Tint` (`dragonage::vfx::tint_color`). Every emitter and mesh of the
    /// effect has it multiplied into its colour, as the engine's vfx pixel shaders do (`mml_vUserColorMultiplier`).
    /// A light of the effect takes the tint too when its model says so (`light_colour`).
    tint: [f32; 4],
}

/// The remote material of an effect in play: the model's fields, the decal's effect texture once
/// loaded, and the opacity the phases' controller has set last (it keeps its value between phases,
/// as the engine's property does).
struct EffectRemote {
    spec: RemoteMaterial,
    /// Whether the decal texture was looked up (it is read once, at the first frame).
    loaded: bool,
    decal: Option<usize>,
    alpha: f32,
    /// The fresnel falloff and the tint (rgba), which `gob_remotematerialfresnelfalloff` and
    /// `gob_remotematerialtintcolor` set last, kept between phases like the alpha.
    falloff: f32,
    tint: [f32; 4],
}

/// A point light of an effect's model in play: placed like an emitter (from its crust hook on the
/// creature, or from the effect's attach point), moved by the phase's `.ani`, with the colour and
/// radius the phase's controllers give it.
struct EffectLight {
    chain: Vec<PathNode>,
    hook: Option<HookRef>,
    anim: Option<Arc<AnimData>>,
    light: PointLight,
    /// The node's lowercase name, which the controllers `<name>_color` and `<name>_radius` use.
    name: String,
    flicker: viewer::scene::LightFlicker,
}

/// The cells along a side of a splat's contact sheet (`blood_b`).
const SPLAT_CELLS: f32 = 16.0;

/// A splat emitter of an effect's model in play (`ContactSheetBlendSplat`: the blood pools `fxa_bl_pool_*_p`): a
/// decal of the emitter's `NodeEmitSplatParams` width and height, flat on the ground under the effect, whose colour
/// is the phase's `<node>_splatcolormultiplier` (the pool fades in over `impa` and out over `cess`). The exe drapes
/// the decal over the geometry (a 10 by 10 sample grid, fields 6312 and 6313); the port samples nearby collision floors.
struct EffectSplat {
    name: String,
    texture: usize,
    size: [f32; 2],
    /// The splat's own colour (`Emitter::splat_colour`).
    colour: [f32; 4],
}

/// A mesh node of an effect's model in play: it follows its path from the model's root (moved by
/// the phase's `.ani`), at the effect's attach point.
struct EffectMesh {
    model: Arc<ModelData>,
    mesh: usize,
    chain: Vec<PathNode>,
    hook: Option<HookRef>,
    anim: Option<Arc<AnimData>>,
    texture: usize,
    blend: particles::ParticleBlend,
    /// Authored UV motion for VFX.mat's ChunkyScroll semantics.
    scroll: [f32; 2],
    /// Optional second pass of a diffuse-plus-distortion material.
    distortion: Option<(usize, particles::ParticleBlend)>,
}

/// Both passes share the exact transformed triangles and animated opacity.
fn append_mesh_passes(
    mesh: &render::model_dragonage::MeshData,
    world: Mat4,
    color: [f32; 4],
    uv_offset: [f32; 2],
    passes: impl IntoIterator<Item = (usize, particles::ParticleBlend)>,
    batches: &mut Vec<particles::ParticleBatch>,
) {
    for (texture, blend) in passes {
        let at = match batches
            .iter()
            .position(|b| b.texture == texture && b.blend == blend)
        {
            Some(i) => i,
            None => {
                batches.push(particles::ParticleBatch {
                    texture,
                    blend,
                    vertices: Vec::new(),
                });
                batches.len() - 1
            }
        };
        for &i in &mesh.indices {
            let i = usize::from(i);
            let Some(p) = mesh.vertices.positions.get(i) else {
                continue;
            };
            batches[at].vertices.push(particles::ParticleVertex {
                position: world.transform_point3(Vec3::from(*p)).to_array(),
                uv: {
                    let uv = mesh.vertices.uv0.get(i).copied().unwrap_or([0.0; 2]);
                    [uv[0] + uv_offset[0], uv[1] + uv_offset[1]]
                },
                color,
            });
        }
    }
}

/// Scroll speed used by the three `VFX.mat` ChunkyScroll semantics. The retail
/// `vfxchunky0_scroll.vsh` adds uptime * this vector to the original UV.
fn effect_material_scroll(rm: &ResMan, name: &str, library: &str) -> [f32; 2] {
    let Some(mao) = aurora::filetype::from_extension("mao") else {
        return [0.0; 2];
    };
    let name = name.strip_suffix(".mao").unwrap_or(name);
    let data = rm
        .get(name, mao)
        .ok()
        .and_then(|bytes| render::model_dragonage::MaterialData::parse(&bytes).ok())
        .or_else(|| {
            let mal = aurora::filetype::from_extension("mal")?;
            let bytes = rm.get(library.trim_end_matches(".mal"), mal).ok()?;
            render::model_dragonage::MaterialData::from_library(&bytes, name)
        });
    let Some(data) = data else { return [0.0; 2] };
    scroll_from_material(&data)
}

fn scroll_from_material(data: &render::model_dragonage::MaterialData) -> [f32; 2] {
    if !data.material.eq_ignore_ascii_case("vfx.mat")
        || !matches!(
            data.default_semantic.to_ascii_lowercase().as_str(),
            "chunkyscroll" | "chunkyscrollblend" | "chunkyscrolladdv"
        )
    {
        return [0.0; 2];
    }
    let speed = data
        .vectors
        .get("mml_vUVScrollSpeed")
        .copied()
        .unwrap_or([0.0; 4]);
    [speed[0], speed[1]]
}

/// Keep the repeat-sampled UV offset bounded even in long play sessions.
fn scroll_offset(speed: [f32; 2], elapsed: f64) -> [f32; 2] {
    if speed == [0.0; 2] {
        return speed;
    }
    speed.map(|s| (f64::from(s) * elapsed).rem_euclid(1.0) as f32)
}

struct WindLeaves {
    leaves: viewer::wind::Leaves,
    staging: Option<Arc<Texture>>,
    uploaded: usize,
}

/// A particle emitter in play, and what places it: an effect (by its id), or the area (`None`,
/// with `local` its fixed transform). An emitter of a crust hangs from a hook of its creature
/// (`hook`: the creature and the hook's node name), and `local` is then relative to the hook.
struct Sim {
    owner: Option<u32>,
    hook: Option<(ObjectId, HookRef)>,
    /// The area's emitters: their fixed transform. An effect's emitter has none; its `chain` gives
    /// its place from its base (the hook, or the attach point) each frame.
    local: Mat4,
    /// The nodes from the base down to the emitter (from its hook, or from the model's root), with
    /// the phase's `.ani` (`anim`) moving them.
    chain: Vec<PathNode>,
    anim: Option<Arc<AnimData>>,
    emitter: particles::Emitter,
    /// Seconds since the emitter began, and the curves its fields follow (a phase's emitter).
    age: f32,
    clip_speed: f32,
    curves: Vec<Curve>,
    /// A burst emitter's firing times (seconds of `age`) and how many have fired.
    bursts: Vec<f32>,
    fired: usize,
    /// The clip length a repeated (`.dura`) phase wraps the emitter's `.ani`, curves and bursts around (0: played once),
    /// and the pass of the clip the bursts have reached.
    cycle: f32,
    pass: u32,
}

/// Where an effect puts its model's remote material (the decal): None for nowhere, `Some(None)` over its creature's
/// body, `Some(Some(slot))` over the weapon in that hand only. A visual an item makes while it is worn (a weapon
/// crust: the `itemprps.VFX` row, effect duration "while equipped") puts it on its weapon, not on the wearer. Pass
/// 291: the originals' own screenshots (`screen.dds` of the saves) show the ice-sword carriers (row 1068, whose model
/// names the grey smoke `fx_firetwister` as a decal) with no pale shell over the body; Slot_7's frame in the original
/// shows Morrigan's ice staff pale and frosted. A worn visual of no weapon puts it nowhere. The exe's own condition
/// was not found; this is the rule the frames give.
pub(crate) fn decal_target(
    has_remote_material: bool,
    worn_item_visual: bool,
    weapon_slot: Option<u32>,
) -> Option<Option<u32>> {
    match (has_remote_material, worn_item_visual) {
        (false, _) => None,
        (true, false) => Some(None),
        (true, true) => weapon_slot.map(Some),
    }
}

/// The tint of an effect's decal as the pixel shader gets it (`mml_vRMPSettings` element 0, `FUN_004f8f50`): the
/// remote material record's tint times the effect object's user colour (`+0x2d4`, the row's `Tint` column once
/// `FUN_00546700` has stored it; white when the row has none), component by component, the alpha being the
/// record's. Pass 292; before it the user colour was left out.
pub(crate) fn decal_tint(record: [f32; 4], user: [f32; 4]) -> [f32; 4] {
    [
        record[0] * user[0],
        record[1] * user[1],
        record[2] * user[2],
        record[3],
    ]
}

/// The installed default gore volume contains four density slices in order from
/// sparse speckling to heavy staining. Pack them into one texture for the decal bind group.
const GORE_DECAL: &str = "gore_default";

fn gore_texture(rm: &ResMan) -> Option<Texture> {
    let ty = aurora::filetype::from_extension("dds")?;
    let bytes = rm.get(GORE_DECAL, ty).ok()?;
    let (atlas, slices) = render::dds::parse_slices(&bytes).ok()?;
    if slices != 4 {
        return None;
    }
    let pixels = atlas.to_rgba8(0);
    let slice_pixels = (atlas.width * (atlas.height / slices)) as usize;
    let slice = |layer: usize, offset: usize| 255 - pixels[4 * (layer * slice_pixels + offset)];
    let rgba = (0..slice_pixels)
        .flat_map(|offset| std::array::from_fn::<_, 4, _>(|layer| slice(layer, offset)))
        .collect();
    Some(Texture {
        name: "<gore volume density>".into(),
        width: atlas.width,
        height: atlas.height / slices,
        rgba,
        compressed: None,
    })
}

/// Blood absorbed into the material. Modulate the surface's light instead of
/// painting an unlit decal color over the entire creature.
fn gore_material(level: f32, decal: usize) -> viewer::gpu::RemoteMaterial {
    viewer::gpu::RemoteMaterial {
        decal,
        tint: [0.64, 0.23, 0.18, 0.72],
        alpha: level.clamp(0.0, 1.0),
        falloff: 0.0,
        invert: false,
        gore: true,
    }
}

/// Whether `name` is a crust hook (`CrustHook1`, `CrustHook7`, ...).
fn is_crust_hook(name: &str) -> bool {
    name.len() > "CrustHook".len()
        && name
            .get(.."CrustHook".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("CrustHook"))
}

/// A node of a model with its world transform, and the crust hook it hangs from (the hook's name and
/// world transform), if any.
type Hooked<'a> = (Mat4, Option<(&'a str, Mat4)>, &'a ModelNode);

/// The nodes of `roots` with their world transforms, and the crust hook each hangs from (by name,
/// with the hook's world transform), if any. A hook counts for its own node and its descendants.
fn hooked_nodes(roots: &[ModelNode]) -> Vec<Hooked<'_>> {
    fn visit<'a>(
        node: &'a ModelNode,
        parent: Mat4,
        hook: Option<(&'a str, Mat4)>,
        out: &mut Vec<Hooked<'a>>,
    ) {
        let world = parent * node_local(node.position, node.rotation);
        let hook = if is_crust_hook(&node.name) {
            Some((node.name.as_str(), world))
        } else {
            hook
        };
        out.push((world, hook, node));
        for child in &node.children {
            visit(child, world, hook, out);
        }
    }

    let mut out = Vec::new();
    for root in roots {
        visit(root, Mat4::IDENTITY, None, &mut out);
    }
    out
}

/// The emitters and lights of `roots`, each with the path from its root to it, and the index in that
/// path of the deepest crust hook it hangs from, if any.
fn emitter_paths(roots: &[ModelNode]) -> Vec<(Vec<PathNode>, Option<usize>, &ModelNode)> {
    fn visit<'a>(
        node: &'a ModelNode,
        path: &mut Vec<PathNode>,
        out: &mut Vec<(Vec<PathNode>, Option<usize>, &'a ModelNode)>,
    ) {
        path.push(PathNode {
            name: node.name.clone(),
            position: node.position,
            rotation: node.rotation,
            part: node.crust_part,
        });
        if node.emitter.is_some() || node.light.is_some() || node.mesh.is_some() {
            let hook = path.iter().rposition(|p| is_crust_hook(&p.name));
            out.push((path.clone(), hook, node));
        }
        for child in &node.children {
            visit(child, path, out);
        }
        path.pop();
    }

    let mut out = Vec::new();
    let mut path = Vec::new();
    for root in roots {
        visit(root, &mut path, &mut out);
    }
    out
}

/// The number of nodes of `roots` with an emitter (for the log).
fn count_emitters(roots: &[ModelNode]) -> usize {
    hooked_nodes(roots)
        .iter()
        .filter(|h| h.2.emitter.is_some())
        .count()
}

/// The owner scale multiplies particle extents twice in the original quad builder.
fn particle_size_scale(transform: Mat4) -> f32 {
    let scale = transform.determinant().abs().cbrt();
    if scale.is_finite() && scale > 1e-3 {
        scale * scale
    } else {
        1.0
    }
}

/// The number of nodes of `roots` with a point light (for the log).
fn count_lights(roots: &[ModelNode]) -> usize {
    hooked_nodes(roots)
        .iter()
        .filter(|h| h.2.light.is_some())
        .count()
}

/// The edge of a weapon's trail this frame: its creature, the weapon's index among the creature's, the two world points
/// and the trail's duration (see `play::anim::weapon_trail_edges`).
pub type TrailEdge = (ObjectId, usize, u32, [Vec3; 2], f32);

/// The visual effects of a play view. See the module docs.
#[derive(Default)]
pub struct VfxPlay {
    pub(crate) ground: crate::ground::Ground,
    requests: Vec<Request>,
    /// Mode-5 appearance crusts requested by scripts: appearance, row, running effect ID.
    appearance_requests: HashMap<ObjectId, (i32, i32, Option<u32>)>,
    cutscene_cues: HashMap<(u64, usize, Option<usize>), u32>,
    /// Time accumulated across effect phases and area changes, in seconds. This approximates
    /// the renderer's application-uptime uniform without restarting a scroll at each phase.
    elapsed: f64,
    wind: Option<viewer::wind::Wind>,
    wind_leaves: Option<WindLeaves>,
    ambient_rain: f32,
    ground_wetness: f32,
    rain_shelter: Option<Arc<viewer::wetness::RoofMap>>,
    /// The `vfx_base` table, read the first time a visual is asked for.
    table: Option<Vec<VisualEffect>>,
    models: HashMap<String, Option<Arc<ModelData>>>,
    /// Effect texture index by texture name, so each texture is uploaded once.
    textures: HashMap<String, usize>,
    /// The packed gore mask's effect-texture ID, cached even if the install lacks the volume.
    gore_decal: Option<Option<usize>>,
    /// Decoded effect materials, including packed distortion maps.
    materials: HashMap<(String, String, bool), Option<(usize, particles::ParticleBlend, u32)>>,
    mesh_distortions: HashMap<String, Option<(usize, particles::ParticleBlend)>>,
    scroll_materials: HashMap<(String, String), [f32; 2]>,
    /// The area's emitters and their textures, to upload at the next frame.
    area_pending: Vec<(EmitterSource, Arc<Texture>)>,
    area_mesh_pending: Vec<(particles::ParticleBatch, Arc<Texture>)>,
    area_meshes: Vec<particles::ParticleBatch>,
    effects: Vec<Effect>,
    /// The sounds of the phases that began this frame, by the effect's creature. They go to the
    /// world's sound requests at the end of the frame.
    sounds: Vec<(ObjectId, String)>,
    sims: Vec<Sim>,
    next_id: u32,
    seeds: u32,
    /// Seconds since the last `[vfx]` summary line (with `DAO_VFX_LOG`).
    log_clock: f32,
    /// The draws each creature's remote material was put on last frame, so they can be cleared
    /// when the effect ends.
    remote_draws: HashMap<(ObjectId, Option<u32>), Vec<usize>>,
    /// The creature an effect's particles are drawn to (`targetattraction`): the cast's target for the caster's
    /// conjure, the caster for the target's impact (GUESSED; the exe's target of the controller is not read).
    aims: HashMap<u32, ObjectId>,
    /// The weapon trails: a ribbon per creature's weapon (its index among the creature's weapons) and its duration.
    trails: HashMap<(ObjectId, usize, u32), (viewer::particles::TrailRibbon, f32)>,
}

/// The weapon trail texture (`Weapontrail.mat`'s diffuse, the material of the `wtrl` node of every melee weapon).
const TRAIL_TEXTURE: &str = "weapontrail_streaks";

/// A placed continuous source represents an effect already present in the area. Simulate up to
/// one particle lifetime before its first frame, so persistent flames do not start from empty on
/// every area load. Long-lived effects and the number of integration steps are bounded; this is
/// an approximation, not a reconstruction of the original area's particle history.
fn prewarm_area_emitter(emitter: &mut particles::Emitter, wind: Option<viewer::wind::Wind>, time: f64) {
    if emitter.params.burst || emitter.params.birth_rate + emitter.params.birth_rate_range <= 0.0 {
        return;
    }
    let duration = (emitter.params.life + emitter.params.life_range.abs()).clamp(0.0, 4.0);
    if !duration.is_finite() || duration == 0.0 {
        return;
    }
    let steps = ((duration * 30.0).ceil() as usize).clamp(1, 32);
    let dt = duration / steps as f32;
    for step in (0..steps).rev() {
        let air = wind.filter(|_| emitter.wind_response != 0.0).map_or(glam::Vec2::ZERO, |wind| {
            wind.velocity_at(emitter.transform.w_axis.truncate(), time - f64::from(step as f32 * dt))
        });
        emitter.update_with_wind(dt, emitter.transform, air);
    }
}

fn emitter_air(
    wind: Option<viewer::wind::Wind>,
    elapsed: f64,
    emitter: &particles::Emitter,
    transform: Mat4,
) -> glam::Vec2 {
    wind.filter(|_| emitter.wind_response != 0.0).map_or(glam::Vec2::ZERO, |wind| {
        wind.velocity_at(transform.w_axis.truncate(), elapsed)
    })
}

impl VfxPlay {
    pub fn dampness(&self, p: Vec3) -> f32 {
        if self
            .rain_shelter
            .as_ref()
            .is_some_and(|roof| roof.covers(p))
        {
            0.
        } else {
            self.ground_wetness
        }
    }
    /// Visible particle bounds from this actor's appearance effect. Ordinary attack,
    /// status and environment effects are excluded from creature picking.
    pub fn appearance_particles(&self, actor: ObjectId) -> impl Iterator<Item = (Vec3, f32)> + '_ {
        let id = self.appearance_requests.get(&actor).and_then(|&(_, _, id)| id);
        self.sims
            .iter()
            .filter(move |sim| id.is_some() && sim.owner == id && sim.emitter.fade() > 0.05)
            .flat_map(|sim| sim.emitter.pick_spheres())
    }

    /// Take the area of a new scene: its placed emitters start at the next frame, and the effects
    /// of the old area end.
    pub fn enter_area(&mut self, scene: &Scene) {
        self.replace_area_scene(scene, false);
    }

    /// Rebuild the same area's scene without losing script-owned visuals or pending appearance
    /// effects. Draw indices and fixed area emitters are replaced; live creature effects continue.
    pub fn rebuild_area_scene(&mut self, scene: &Scene) {
        self.replace_area_scene(scene, true);
    }

    fn replace_area_scene(&mut self, scene: &Scene, same_area: bool) {
        self.ground.load(scene, same_area);
        self.ambient_rain = scene.ambient_rain;
        self.rain_shelter = scene.rain_shelter();
        if same_area {
            self.sims.retain(|sim| sim.owner.is_some());
        } else {
            self.effects.clear();
            self.cutscene_cues.clear();
            self.appearance_requests.clear();
            self.sims.clear();
            self.trails.clear();
            self.ground_wetness = self.ambient_rain;
        }
        self.remote_draws.clear();
        self.area_pending.clear();
        self.area_mesh_pending.clear();
        self.area_meshes.clear();
        // The scene may release its CPU copy before the first frame. Keep one
        // staging copy per texture, even if hundreds of placements reference it.
        let mut retained = HashMap::default();
        let mut texture_for = |index: usize| {
            let source = scene.textures.get(index)?;
            Some(Arc::clone(
                retained
                    .entry(index)
                    .or_insert_with(|| Arc::new(source.clone())),
            ))
        };
        self.wind = scene.wind;
        self.wind_leaves = scene.wind_leaves.as_ref().and_then(|leaves| {
            Some(WindLeaves { leaves: leaves.clone(), staging: Some(texture_for(leaves.texture)?), uploaded: 0 })
        });
        for source in &scene.emitters {
            if let Some(texture) = texture_for(source.texture) {
                self.area_pending.push((source.clone(), texture));
            }
        }
        for batch in &scene.distortion_meshes {
            if let Some(texture) = texture_for(batch.texture) {
                self.area_mesh_pending.push((batch.clone(), texture));
            }
        }
    }

    /// Advance only the fixed area sources in a non-play scene preview.
    pub fn area_frame(&mut self, dt: f32, rm: &ResMan, live: &Live<'_>, camera: &Camera) {
        self.elapsed += f64::from(dt.max(0.0));
        self.upload_area(rm, live);
        let wind = self.wind_frame();
        for sim in &mut self.sims {
            sim.emitter.uv_offset = scroll_offset(sim.emitter.scroll_speed, self.elapsed);
            let air = emitter_air(self.wind, self.elapsed, &sim.emitter, sim.local);
            sim.emitter.update_with_wind(dt, sim.local, air);
            if let Some(roof) = &self.rain_shelter {
                sim.emitter.clip_rain(roof);
            }
            sim.emitter
                .fade_by_distance(camera.eye.distance(sim.local.w_axis.truncate()), dt);
        }
        let mut batches = particles::batch(self.sims.iter().map(|s| &s.emitter), camera);
        batches.extend(self.area_meshes.iter().cloned());
        self.add_wind_leaves(camera, &mut batches);
        live.set_layers(Layers {
            batches,
            lights: Vec::new(),
            wind,
            ground_wetness: None,
            eye: Some(camera.eye),
        });
    }

    /// The ability visuals the play view queues at cast start and at impact.
    pub fn event(&mut self, event: &AnimEvent) {
        match *event {
            AnimEvent::Cast {
                who,
                target,
                ability,
                delay,
                ..
            } => self.requests.push(Request::Cast {
                caster: who,
                target,
                ability,
                delay,
            }),
            AnimEvent::CastImpact {
                who,
                target,
                ability,
            } => self.requests.push(Request::Impact {
                caster: who,
                target,
                ability,
            }),
            _ => {}
        }
    }

    /// Schedule a projectile from the authored release through its flight.
    pub(crate) fn shot(
        &mut self,
        model: String,
        from: ObjectId,
        to: ObjectId,
        wait: f32,
        length: f32,
        arrow: Option<Arrow>,
    ) {
        self.requests.push(Request::Shot {
            from,
            to,
            model,
            wait,
            length: length.max(0.05),
            arrow,
        });
    }

    /// Queue a visual on `target`, as a script's `ApplyEffectVisualEffect` does (the debug op `vfx`).
    pub fn request(&mut self, target: ObjectId, vfx: i32, duration: f32) {
        self.requests.push(Request::Visual {
            target,
            vfx,
            duration,
            worn: false,
        });
    }

    /// Apply script requests, including duration-5 appearance crusts.
    fn script_visuals(
        &mut self,
        world: &World,
        rm: &ResMan,
        visuals: Vec<dragonage::effects_visual::VisualRequest>,
    ) {
        // The visuals the scripts applied (`ApplyEffectVisualEffect`). A visual already running on its target is
        // not started again, so a script that applies one repeatedly does not stack copies of it.
        let mut sheets = None;
        for visual in visuals {
            let appearance = if visual.duration_type == 5
                && world
                    .object(visual.target)
                    .is_some_and(|o| o.object_type == dragonage::world::object_type::CREATURE)
            {
                Some(world.appearance_type(visual.target))
            } else {
                None
            };
            let is_appearance = appearance.is_some_and(|appearance| {
                sheets
                    .get_or_insert_with(|| crate::area_scene::Sheets::new(rm))
                    .by_id(2)
                    .and_then(|t| {
                        t.find_row("ID", &appearance.to_string())
                            .map(|r| r.int("Crust_Effect") == visual.vfx)
                    })
                    .unwrap_or(false)
            });
            if is_appearance {
                let appearance = appearance.unwrap();
                if let Some((old_appearance, old_row, old_effect)) =
                    self.appearance_requests.get(&visual.target).copied()
                {
                    if (old_appearance, old_row) != (appearance, visual.vfx) {
                        if let Some(effect) =
                            self.effects.iter_mut().find(|e| Some(e.id) == old_effect)
                        {
                            effect.phases.clear();
                            effect.wait = 0.0;
                            effect.left = 0.0;
                        }
                        self.appearance_requests.remove(&visual.target);
                    }
                }
                self.appearance_requests
                    .entry(visual.target)
                    .or_insert((appearance, visual.vfx, None));
            } else if !self.playing(visual.target, visual.vfx) {
                // Script duration type 3 is permanent. Like restored permanent visuals,
                // retain the duration phase until its target leaves the world.
                let duration = if visual.duration_type == 3 {
                    WORN_VISUAL_SECONDS
                } else {
                    visual.duration
                };
                self.request(visual.target, visual.vfx, duration);
            }
        }
        // The stock duration-5 record persists. Until the port models its removal/save lifecycle,
        // keep the requested appearance visual while the same actor is active and visible.
        let requested: Vec<_> = self
            .appearance_requests
            .iter()
            .map(|(&id, &entry)| (id, entry))
            .collect();
        for (id, (appearance, row, running)) in requested {
            let same = world.object(id).is_some() && world.appearance_type(id) == appearance;
            let dead = same && world.is_dead(id);
            let shown = same
                && !dead
                && world.object(id).is_some_and(|o| o.active)
                && !world.is_cutscene_hidden(id)
                && world.creature_alpha(id) > 0.0;
            if !shown {
                if let Some(effect) = self.effects.iter_mut().find(|e| Some(e.id) == running) {
                    if dead {
                        // The final phase is the installed cessation: it can contain burst events.
                        let cessation = effect.phases.pop_back().filter(|phase| !phase.birth);
                        effect.phases.clear();
                        if let Some(mut phase) = cessation {
                            phase.birth = true;
                            effect.phases.push_back(phase);
                        }
                    } else {
                        effect.phases.clear();
                    }
                    effect.wait = 0.0;
                    effect.left = 0.0;
                }
                if same && !dead {
                    self.appearance_requests.insert(id, (appearance, row, None));
                } else {
                    self.appearance_requests.remove(&id);
                }
            } else if running.is_none() {
                let before = self.effects.len();
                self.start_row(world, rm, row, id, 0.0, None, WORN_VISUAL_SECONDS);
                if self.effects.len() > before {
                    self.appearance_requests
                        .insert(id, (appearance, row, Some(self.effects.last().unwrap().id)));
                }
            }
        }
    }

    /// End the worn visuals of row `vfx` on `target`: the effects a worn item started there stop (their emitters
    /// stop making particles, and the effect goes once its particles are gone).
    fn end_worn(&mut self, target: ObjectId, vfx: i32) {
        for effect in self
            .effects
            .iter_mut()
            .filter(|e| e.worn && e.attach == target && e.row == vfx)
        {
            // No phase is left: the step that follows stops the running phase and ends the effect
            effect.phases.clear();
            effect.wait = 0.0;
            effect.left = 0.0;
        }
    }

    /// Synchronize authored model-only cutscene tracks with the normal effect player.
    /// Particle simulation remains in world time while controllers and events follow CUT clip time.
    pub(crate) fn cutscene_models(
        &mut self,
        rm: &ResMan,
        cues: &[crate::cutscene_play::CutsceneModelCue<'_>],
    ) {
        let effect_key = |cue: &crate::cutscene_play::CutsceneModelCue<'_>| {
            (cue.track.is_some()
                || viewer::wetness::enabled() && viewer::wetness::rain_rate(cue.model) > 0.0)
                .then_some((cue.owner, cue.actor, cue.track))
        };
        let active: std::collections::HashSet<_> = cues.iter()
            .filter_map(effect_key)
            .collect();
        let ended: Vec<_> = self
            .cutscene_cues
            .iter()
            .filter(|(key, _)| !active.contains(key))
            .map(|(key, id)| (*key, *id))
            .collect();
        for (key, id) in ended {
            self.cutscene_cues.remove(&key);
            if let Some(effect) = self.effects.iter_mut().find(|e| e.id == id) {
                effect.phases.clear();
                effect.left = 0.0;
            }
        }
        for cue in cues {
            let Some(key) = effect_key(cue) else {
                continue;
            };
            let mut anchor = node_local(cue.position, cue.orientation);
            if viewer::wetness::enabled() && viewer::wetness::rain_rate(cue.model) > 0.0 {
                anchor *= Mat4::from_scale(Vec3::splat(cue.scale));
            }
            if let Some(id) = self.cutscene_cues.get(&key) {
                if let Some(effect) = self.effects.iter_mut().find(|e| e.id == *id) {
                    effect.attach = cue.target.unwrap_or(ObjectId::INVALID);
                    effect.landing_anchor = Some(anchor);
                }
                continue;
            }
            let Some(model) = self.model(rm, cue.model) else {
                continue;
            };
            if self.effects.len() >= MAX_EFFECTS {
                continue;
            }
            // CUT animation instances append an instance suffix to the phase resource name.
            let phase_name = cue.animation.map(|animation| {
                let name = animation.rsplit('.').next().unwrap_or(animation);
                name.split_once("__").map_or(name, |(phase, _)| phase)
            });
            if phase_name == Some("") {
                continue;
            }
            let phase = Phase {
                model,
                length: cue.remaining.unwrap_or(3600.0).max(0.001),
                birth: true,
                sound: None,
                curves: phase_name.map_or_else(Vec::new, |phase| phase_curves(rm, cue.model, phase)),
                anim: phase_name.and_then(|phase| phase_animation(rm, cue.model, phase)),
                bursts: phase_name.map_or_else(Vec::new, |phase| phase_bursts(rm, cue.model, phase)),
                cycle: 0.0,
                clip_offset: cue.clip_time.max(0.0),
                clip_speed: cue.speed.max(0.0),
            };
            self.next_id = self.next_id.wrapping_add(1);
            let id = self.next_id;
            self.effects.push(Effect {
                id,
                attach: cue.target.unwrap_or(ObjectId::INVALID),
                row: 0,
                worn: false,
                weapon_slot: None,
                wait: 0.0,
                phases: VecDeque::from([phase]),
                current: None,
                left: 0.0,
                lights: Vec::new(),
                meshes: Vec::new(),
                splats: Vec::new(),
                flight: None,
                landing_anchor: Some(anchor),
                landing_phase: None,
                remote: None,
                tint: [1.0; 4],
            });
            self.cutscene_cues.insert(key, id);
            vlog!(
                "cutscene model {} phase {} begins as effect {id}",
                cue.model,
                phase_name.unwrap_or("continuous emitter")
            );
        }
    }

    /// Advance the effects and the emitters by `dt` seconds, and set the frame's layers: the
    /// particles and the effects' point lights, seen from `camera`. `hook` gives the world transform
    /// of a creature's crust hook by its node name, or None if the creature has no such node.
    #[allow(clippy::too_many_arguments)]
    pub fn frame(
        &mut self,
        dt: f32,
        world: &mut World,
        rm: &ResMan,
        live: &Live<'_>,
        camera: &Camera,
        hook: &dyn Fn(ObjectId, &HookRef) -> Option<Mat4>,
        draws_of: &dyn Fn(ObjectId, Option<u32>) -> Vec<usize>,
        reticles: &[(Vec3, bool)],
        trail_edges: Vec<TrailEdge>,
        now: f32,
        drawing: &dyn Fn(ObjectId, f32) -> bool,
    ) {
        self.elapsed += f64::from(dt.max(0.0));
        self.upload_area(rm, live);
        // The worn items that came off end first, so that an item worn again starts a new visual
        let changes = world.take_worn_visual_changes();
        for change in changes.iter().filter(|c| !c.start) {
            self.end_worn(change.target, change.vfx);
        }
        // The permanent visuals a restored save keeps running (`save_effects::restore_visuals`), and the worn
        // items that came to be worn
        for restored in world.take_restored_visuals() {
            self.requests.push(Request::Visual {
                target: restored.target,
                vfx: restored.vfx,
                duration: restored.duration,
                worn: restored.worn,
            });
        }
        for change in changes.into_iter().filter(|c| c.start) {
            {
                self.requests.push(Request::Visual {
                    target: change.target,
                    vfx: change.vfx,
                    duration: WORN_VISUAL_SECONDS,
                    worn: true,
                });
            }
        }
        let visuals = world.take_visual_requests();
        self.script_visuals(world, rm, visuals);
        // The model rides the projectile object, which the world moves.
        for flight in world.take_projectile_requests() {
            self.requests.push(Request::Shot {
                from: flight.object,
                to: flight.object,
                model: flight.model,
                wait: 0.0,
                length: flight.length,
                arrow: None,
            });
        }
        self.take_requests(world, rm);
        for (object, position) in world.take_projectile_landings() {
            for effect in self
                .effects
                .iter_mut()
                .filter(|e| e.attach == object && e.flight.is_some())
            {
                if let Some(phase) = effect.landing_phase.take() {
                    effect.landing_anchor = Some(Mat4::from_translation(Vec3::from(position)));
                    effect.flight = None;
                    effect.phases.clear();
                    effect.phases.push_back(phase);
                    effect.wait = 0.0;
                    effect.left = 0.0;
                }
            }
        }

        // Each effect's attach point, from its creature. An effect whose creature is gone ends.
        let mut attach: HashMap<u32, Mat4> = HashMap::default();
        for effect in &mut self.effects {
            if let Some(object) = world.object(effect.attach) {
                if let Some(Flight { arrow: Some(arrow), to, length, .. }) = &mut effect.flight {
                    let age = now - arrow.start;
                    let Some(goal) = world.object(*to) else { continue };
                    if age >= arrow.release + *length
                        || (arrow.launch.is_none() && !drawing(effect.attach, arrow.start))
                    {
                        continue;
                    }
                    let hands = if age >= arrow.pickup && arrow.launch.is_none() {
                        let position = |name: &str| hook(effect.attach, &HookRef {
                            name: name.into(), part: None, slot: None
                        }).map(|m| m.w_axis.truncate());
                        position("Prop01").zip(position("Prop02"))
                    } else {
                        None
                    };
                    let origin = Vec3::from(object.position) + Vec3::Z * ATTACH_HEIGHT;
                    let target = Vec3::from(goal.position) + Vec3::Z * ATTACH_HEIGHT;
                    let pose = arrow.transform(age, *length, hands, origin, target);
                    // Keep the request pending until the first usable draw pose.
                    effect.wait = if pose.is_some() { 0. } else { arrow.release - age };
                    attach.insert(effect.id, pose.unwrap_or(Mat4::from_translation(origin)));
                    continue;
                }
                let mut at = Vec3::from(object.position);
                if let Some(flight) = &effect.flight {
                    if let Some(goal) = world.object(flight.to) {
                        let t = (flight.elapsed / flight.length).clamp(0.0, 1.0);
                        at = at.lerp(Vec3::from(goal.position), t);
                    }
                }
                if object.object_type & dragonage::world::object_type::PROJECTILE == 0 {
                    at.z += ATTACH_HEIGHT;
                }
                attach.insert(effect.id, node_local(at.to_array(), object.orientation));
            } else if let Some(anchor) = effect.landing_anchor {
                attach.insert(effect.id, anchor);
            }
        }
        for i in (0..self.effects.len()).rev() {
            let id = self.effects[i].id;
            let gone = !attach.contains_key(&id);
            if gone {
                vlog!(
                    "effect {id} ends: its creature {:?} is not in the world",
                    self.effects[i].attach
                );
            }
            // Bow shots already advance on the actor clock, including paused frames.
            let step = if self.effects[i].flight.as_ref().is_some_and(|f| f.arrow.is_some()) { 0. } else { dt };
            if gone || !self.step_effect(i, step, rm, live) {
                vlog!("effect {id} ends");
                self.stop(id);
                self.effects.swap_remove(i);
            }
        }
        // The sounds of the phases that began: the effects' creatures are their sources
        for (source, sound) in std::mem::take(&mut self.sounds) {
            world.push_sound_request(SoundRequest::Play { source, sound });
        }

        // Each emitter moves with its effect, or stays where the area put it. Idle ones go.
        // Hook emitters, and how many of their hooks the creature's pose has (for the log)
        let mut hooks = (0usize, 0usize);
        let aims = &self.aims;
        let wind = self.wind_frame();
        for sim in &mut self.sims {
            let on_hook = match &sim.hook {
                Some((object, name)) => hook(*object, name),
                None => None,
            };
            if sim.hook.is_some() {
                hooks.0 += 1;
                hooks.1 += usize::from(on_hook.is_some());
            }
            sim.age += dt * sim.clip_speed;
            if let Some(owner) = sim.owner {
                sim.emitter.target = aims
                    .get(&owner)
                    .and_then(|aim| world.object(*aim))
                    .map(|o| Vec3::from(o.position) + Vec3::Z * ATTACH_HEIGHT);
            }
            // A repeated clip starts its bursts again at each pass
            let clip = clip_time(sim.age, sim.cycle);
            if sim.cycle > 0.0 {
                let pass = (sim.age / sim.cycle) as u32;
                if pass != sim.pass {
                    sim.pass = pass;
                    sim.fired = 0;
                }
            }
            // The `.evt` events that name a burst emitter fire it (`FUN_00549800`)
            while sim.bursts.get(sim.fired).is_some_and(|&t| t <= clip) {
                vlog!(
                    "effect {:?}: burst {} at {:.2}s",
                    sim.owner,
                    sim.chain.last().map_or("", |n| n.name.as_str()),
                    clip
                );
                sim.emitter.fire_burst();
                sim.fired += 1;
            }
            // An emitter on a creature's hook is the creature's: its quads take the square of the hook's
            // scale, the creature's model scale (`particles::Emitter::size_scale`)
            if sim.owner.is_some() {
                sim.emitter.size_scale = on_hook.map_or(1.0, particle_size_scale);
            }
            // The ground a physics emitter's pieces bounce on: the creature's feet
            sim.emitter.floor = sim
                .owner
                .and_then(|id| attach.get(&id))
                .map(|a| a.w_axis.z - ATTACH_HEIGHT);
            let placed = path_product(&sim.chain, sim.anim.as_deref(), clip);
            let transform = match (sim.owner, on_hook) {
                (None, _) => sim.local,
                (Some(_), Some(at)) => at * placed,
                (Some(id), None) => attach
                    .get(&id)
                    .map_or(sim.emitter.transform, |a| *a * placed),
            };
            for curve in &sim.curves {
                curve.apply(&mut sim.emitter.params, clip);
            }
            sim.emitter.uv_offset = scroll_offset(sim.emitter.scroll_speed, self.elapsed);
            let air = emitter_air(self.wind, self.elapsed, &sim.emitter, transform);
            sim.emitter.update_with_wind(dt, transform, air);
            if let Some(roof) = &self.rain_shelter {
                sim.emitter.clip_rain(roof);
            }
            // An emitter fades out beyond the distance of its class (the camera to the emitter)
            let distance = camera.eye.distance(transform.w_axis.truncate());
            sim.emitter.fade_by_distance(distance, dt);
        }
        self.sims.retain(|s| !s.emitter.is_idle());
        let gore = world.gored_creatures();
        self.apply_remote_materials(rm, live, draws_of, &gore);

        // The lights of the effects whose phase is birthing, at their attach points. The area's own
        // lights are the scene's.
        let mut lights: Vec<PointLightSource> = Vec::new();
        for effect in &mut self.effects {
            let Some(at) = attach.get(&effect.id) else {
                continue;
            };
            // The phase's `<light>_color` and `<light>_radius` controllers set the light's colour
            // and radius over the phase (the lights fade in with an aura, and out at its end)
            let age = effect.current.as_ref().map_or(0.0, |phase| {
                phase.clip_time((phase.length - effect.left).max(0.0))
            });
            for l in &mut effect.lights {
                let base = l
                    .hook
                    .as_ref()
                    .and_then(|name| hook(effect.attach, name))
                    .unwrap_or(*at);
                let world_at = base * path_product(&l.chain, l.anim.as_deref(), age);
                let mut color = Vec3::from(l.light.color);
                let mut radius = l.light.radius;
                if let Some(phase) = &effect.current {
                    for (node, curve) in &phase.curves {
                        if *node == l.name {
                            let v = curve.at4(age);
                            match curve.field {
                                EmitterField::LightColor => color = Vec3::new(v[0], v[1], v[2]),
                                EmitterField::LightRadius => radius = v[0],
                                _ => {}
                            }
                        }
                    }
                }
                if log_on() {
                    static SHOWN: std::sync::atomic::AtomicU32 =
                        std::sync::atomic::AtomicU32::new(0);
                    if SHOWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
                        vlog!(
                            "light {} of effect {} at {:?} (attach {:?}, hook {:?}) colour {:?} radius {} domain {}",
                            l.name,
                            effect.id,
                            world_at.transform_point3(Vec3::ZERO),
                            at.transform_point3(Vec3::ZERO),
                            l.hook,
                            color,
                            radius,
                            l.light.affect_domain
                        );
                    }
                }
                lights.push(PointLightSource {
                    position: world_at.transform_point3(Vec3::ZERO),
                    color: light_colour(color, effect.tint, l.light.owner_colour)
                        * l.flicker.update(dt, (&l.light).into()),
                    radius,
                    // A light of domain 1 is a character light: it lights draws of the character category
                    // only, as the area's lights of that domain do (`viewer::assets`); the other domains
                    // light the other draws. The light belongs to the object the effect is on and lights
                    // that object alone (`FUN_0053d210`, the pass 265 notes).
                    characters_only: l.light.affect_domain == 1,
                    is_static: l.light.is_static,
                    owner: effect.attach.0,
                    priority: l.light.priority,
                });
            }
        }

        let mut batches = particles::batch(self.sims.iter().map(|s| &s.emitter), camera);
        batches.extend(self.area_meshes.iter().cloned());
        self.add_wind_leaves(camera, &mut batches);
        self.mesh_batches(&attach, hook, world, &mut batches);
        self.trail_batches(dt, rm, live, trail_edges, &mut batches);
        self.reticle_batches(rm, live, reticles, &mut batches);
        if log_on() {
            self.log_summary(dt, &attach, hooks, lights.len(), &batches);
        }
        let ground_wetness = viewer::wetness::enabled().then(|| {
            let rain = self.effects.iter()
                .filter(|effect| effect.left > 0.0 && !effect.worn)
                .filter_map(|effect| effect.current.as_ref().filter(|phase| phase.birth))
                .map(|phase| viewer::wetness::rain_rate(&phase.model.name))
                .fold(self.ambient_rain, f32::max);
            self.ground_wetness = viewer::wetness::advance(self.ground_wetness, rain, dt);
            self.ground_wetness
        });
        live.set_layers(Layers {
            batches,
            lights,
            wind,
            ground_wetness,
            eye: Some(camera.eye),
        });
    }

    /// Ground reticles use the installed Selection_Reticules material textures.
    fn reticle_batches(
        &mut self,
        rm: &ResMan,
        live: &Live<'_>,
        reticles: &[(Vec3, bool)],
        batches: &mut Vec<particles::ParticleBatch>,
    ) {
        for &(p, party) in reticles {
            let name = if party { "vfx_selparty2" } else { "vfx_selbad" };
            let texture = match self.textures.get(name).copied() {
                Some(id) => id,
                None => match viewer::assets::decode_texture(rm, name) {
                    Ok(image) => {
                        let id = self.upload(live, &image);
                        self.textures.insert(name.into(), id);
                        id
                    }
                    Err(_) => continue,
                },
            };
            let mut vertices = Vec::with_capacity(6);
            // The retail size depends on creature appearance; 1.5 m is a humanoid estimate.
            let half = 0.75;
            for (x, y, u, v) in [
                (-half, -half, 0., 1.),
                (half, -half, 1., 1.),
                (half, half, 1., 0.),
                (-half, -half, 0., 1.),
                (half, half, 1., 0.),
                (-half, half, 0., 0.),
            ] {
                vertices.push(particles::ParticleVertex {
                    position: (p + Vec3::new(x, y, 0.)).to_array(),
                    uv: [u, v],
                    color: [1.; 4],
                });
            }
            batches.push(particles::ParticleBatch {
                texture,
                blend: particles::ParticleBlend::Alpha,
                vertices,
            });
        }
    }

    /// Advance the weapon trails by `dt` with this frame's `edges` and add their strips to `batches`, blended with the
    /// streak texture. A weapon that is not in `edges` (sheathed, gone) loses its trail.
    fn trail_batches(
        &mut self,
        dt: f32,
        rm: &ResMan,
        live: &Live<'_>,
        edges: Vec<TrailEdge>,
        batches: &mut Vec<particles::ParticleBatch>,
    ) {
        if std::env::var_os("ORIGINS_NO_WEAPON_TRAILS").is_some() {
            return;
        }
        self.trails
            .retain(|key, _| edges.iter().any(|e| (e.0, e.1, e.2) == *key));
        for (object, weapon, swing, edge, duration) in edges {
            if std::env::var_os("ORIGINS_TRAIL_AUDIT").is_some() {
                eprintln!("trail-edge {object:?} {weapon} {swing} {dt:.6} {:.6} {:.6} {:.6} {:.6} {:.6} {:.6}",
                    edge[0].x, edge[0].y, edge[0].z, edge[1].x, edge[1].y, edge[1].z);
            }
            let (ribbon, stored) = self.trails.entry((object, weapon, swing)).or_default();
            *stored = duration;
            ribbon.update(dt, edge, duration);
        }
        if self.trails.values().all(|(r, _)| r.is_empty()) {
            return;
        }
        let texture = match self.textures.get(TRAIL_TEXTURE) {
            Some(&index) => index,
            None => match viewer::assets::decode_texture(rm, TRAIL_TEXTURE) {
                Ok(texture) => self.upload(live, &texture),
                Err(e) => {
                    eprintln!("warning: weapon trail texture: {e:#}");
                    return;
                }
            },
        };
        let mut batch = particles::ParticleBatch {
            texture,
            blend: particles::ParticleBlend::Alpha,
            vertices: Vec::new(),
        };
        for (ribbon, duration) in self.trails.values() {
            ribbon.quads(*duration, &mut batch.vertices);
        }
        if !batch.vertices.is_empty() {
            batches.push(batch);
        }
    }

    /// Put the remote materials of the effects on their creatures' draws, and take them off the
    /// creatures that have none now. The opacity is the running phase's `gob_remotematerialalpha`
    /// at its age (kept between phases); a creature with several decals shows the newest effect's.
    fn apply_remote_materials(
        &mut self,
        rm: &ResMan,
        live: &Live<'_>,
        draws_of: &dyn Fn(ObjectId, Option<u32>) -> Vec<usize>,
        gore: &[(ObjectId, f32)],
    ) {
        let mut wanted: HashMap<(ObjectId, Option<u32>), viewer::gpu::RemoteMaterial> =
            HashMap::default();
        let mut order: Vec<(ObjectId, Option<u32>)> = Vec::new();
        if !gore.is_empty() {
            let decal = match self.gore_decal {
                Some(decal) => decal,
                None => {
                    let decal = gore_texture(rm).map(|texture| self.upload(live, &texture));
                    self.gore_decal = Some(decal);
                    decal
                }
            };
            if let Some(decal) = decal {
                for &(id, level) in gore {
                    let key = (id, None);
                    order.push(key);
                    wanted.insert(key, gore_material(level, decal));
                }
            }
        }
        for i in 0..self.effects.len() {
            let effect = &self.effects[i];
            let Some(target) =
                decal_target(effect.remote.is_some(), effect.worn, effect.weapon_slot)
            else {
                continue;
            };
            let age = self.effects[i]
                .current
                .as_ref()
                .map(|phase| phase.clip_time((phase.length - self.effects[i].left).max(0.0)));
            let at = age.unwrap_or(0.0);
            let curve = |field: EmitterField| {
                self.effects[i].current.as_ref().and_then(|phase| {
                    phase
                        .curves
                        .iter()
                        .find(|(_, c)| c.field == field)
                        .map(|(_, c)| c.at4(at))
                })
            };
            let sample = curve(EmitterField::MaterialAlpha).map(|v| v[0]);
            let falloff = curve(EmitterField::RemoteFalloff).map(|v| v[0]);
            let tint = curve(EmitterField::RemoteTint);
            let attach = (self.effects[i].attach, target);
            if self.effects[i].remote.as_ref().is_some_and(|r| !r.loaded) {
                let name = self.effects[i]
                    .remote
                    .as_ref()
                    .map(|r| r.spec.decal.clone())
                    .unwrap_or_default();
                // A record may name its decal with the extension (`White.dds`)
                let stem = name
                    .get(..name.len().saturating_sub(4))
                    .filter(|_| name.to_ascii_lowercase().ends_with(".dds"));
                let decal = match viewer::assets::decode_texture(rm, stem.unwrap_or(&name)) {
                    Ok(texture) => Some(self.upload(live, &texture)),
                    Err(e) => {
                        eprintln!("warning: remote material decal {name}: {e:#}");
                        None
                    }
                };
                if let Some(remote) = self.effects[i].remote.as_mut() {
                    remote.loaded = true;
                    remote.decal = decal;
                }
            }
            // Before the first phase begins the effect is not on the creature yet
            let begun = self.effects[i].current.is_some();
            let user = self.effects[i].tint;
            let Some(remote) = self.effects[i].remote.as_mut() else {
                continue;
            };
            if !begun {
                continue;
            }
            if let Some(alpha) = sample {
                remote.alpha = alpha;
            }
            if let Some(falloff) = falloff {
                remote.falloff = falloff;
            }
            // The controller's fourth value is not an alpha (the level-up glow keys 0): the record's stays
            if let Some(tint) = tint {
                remote.tint = [tint[0], tint[1], tint[2], remote.spec.tint[3]];
            }
            let Some(decal) = remote.decal else {
                continue;
            };
            if !wanted.contains_key(&attach) {
                order.push(attach);
            }
            wanted.insert(
                attach,
                viewer::gpu::RemoteMaterial {
                    decal,
                    tint: decal_tint(remote.tint, user),
                    alpha: remote.alpha.clamp(0.0, 1.0),
                    falloff: remote.falloff,
                    invert: remote.spec.invert,
                    gore: false,
                },
            );
        }
        // Take the material off the creatures that no longer have one
        let gone: Vec<(ObjectId, Option<u32>)> = self
            .remote_draws
            .keys()
            .filter(|object| !wanted.contains_key(*object))
            .copied()
            .collect();
        for object in gone {
            for draw in self.remote_draws.remove(&object).unwrap_or_default() {
                live.set_remote_material(draw, None);
            }
        }
        for object in order {
            let draws = draws_of(object.0, object.1);
            let material = wanted[&object];
            for &draw in &draws {
                live.set_remote_material(draw, Some(material));
            }
            self.remote_draws.insert(object, draws);
        }
    }

    /// Add the effects' meshes to `batches`, in world space: each mesh node's triangles at the
    /// effect's attach point, moved by the node's path, with the phase's material alpha
    /// (`gob_remotematerialalpha`, 1 when the phase has none) as their opacity, unless the model has
    /// a remote material, which the controller drives instead. The meshes of the
    /// install's effect models are few (the entropy root crust, the AoE ring), so the triangles
    /// are built on the CPU each frame.
    fn mesh_batches(
        &self,
        attach: &HashMap<u32, Mat4>,
        hook: &dyn Fn(ObjectId, &HookRef) -> Option<Mat4>,
        world: &mut World,
        batches: &mut Vec<particles::ParticleBatch>,
    ) {
        for effect in &self.effects {
            let Some(at) = attach.get(&effect.id) else {
                continue;
            };
            let Some(phase) = &effect.current else {
                continue;
            };
            let age = phase.clip_time((phase.length - effect.left).max(0.0));
            // `gob_remotematerialalpha` is the remote material's opacity (`FUN_00542630`), so a model
            // with a remote material has its meshes at full opacity; one with none (the census has
            // no mesh model with the controller) keeps the pass-233 reading
            let alpha = if effect.remote.is_some() {
                1.0
            } else {
                phase
                    .curves
                    .iter()
                    .find(|(_, c)| c.field == EmitterField::MaterialAlpha)
                    .map_or(1.0, |(_, c)| c.at4(age)[0].clamp(0.0, 1.0))
            };
            if alpha <= 0.0 {
                continue;
            }
            let user = effect.tint;
            // Undo only the emitter offset we added to a creature. A projectile
            // or absolute world anchor already supplies its exact model origin.
            let origin = if effect.flight.is_none() && world.object(effect.attach)
                .is_some_and(|o| o.object_type & dragonage::world::object_type::PROJECTILE == 0)
            {
                *at * Mat4::from_translation(-Vec3::Z * ATTACH_HEIGHT)
            } else {
                *at
            };
            for splat in &effect.splats {
                let colour = phase
                    .curves
                    .iter()
                    .find(|(node, c)| *node == splat.name && c.field == EmitterField::SplatColor)
                    .map_or([1.0; 4], |(_, c)| c.at4(age));
                let colour = [
                    colour[0] * splat.colour[0] * user[0],
                    colour[1] * splat.colour[1] * user[1],
                    colour[2] * splat.colour[2] * user[2],
                    colour[3] * splat.colour[3] * user[3],
                ];
                if colour[3] <= 0.0 {
                    continue;
                }
                let ground = origin;
                // The installed blood pools use non-emissive, dark red splat colours.
                // Leave other splat effects on their authored alpha blend.
                let blood_stain = is_dark_red_stain(splat.colour);
                let blend = if blood_stain
                    && std::env::var("ORIGINS_SPLAT_RECEIVER_LIGHTING").as_deref() == Ok("1")
                {
                    particles::ParticleBlend::ReceiverModulate
                } else {
                    particles::ParticleBlend::Alpha
                };
                let at_batch = match batches
                    .iter()
                    .position(|b| b.texture == splat.texture && b.blend == blend)
                {
                    Some(i) => i,
                    None => {
                        batches.push(particles::ParticleBatch {
                            texture: splat.texture,
                            blend,
                            vertices: Vec::new(),
                        });
                        batches.len() - 1
                    }
                };
                // The original uses a 10 by 10 grid. Sample the collision surface for each
                // vertex, omitting cells with missing or discontinuous floor rather than bridging
                // gaps or projecting onto a floor far below the effect.
                let cell = 1.0 / SPLAT_CELLS;
                let column = (effect.id % SPLAT_CELLS as u32) as f32;
                let collision = world.area_collision();
                let vertices = projected_splat(
                    ground,
                    splat.size,
                    colour,
                    [column * cell, 1.0 - cell],
                    cell,
                    |p| match collision {
                        Some(c) => c
                            .snap_floor_height(p.to_array())
                            .or_else(|| c.floor_height(p.x, p.y, p.z + 2.0)),
                        None => Some(p.z),
                    },
                );
                batches[at_batch].vertices.extend(vertices);
            }
            for m in &effect.meshes {
                let base = m
                    .hook
                    .as_ref()
                    .and_then(|name| hook(effect.attach, name))
                    .unwrap_or(origin);
                let world = base * path_product(&m.chain, m.anim.as_deref(), age);
                // The mesh node's own `<node>_materialcolor` tints it (the aura's rings)
                let tint = m
                    .chain
                    .last()
                    .and_then(|n| {
                        let name = n.name.to_ascii_lowercase();
                        phase.curves.iter().find(|(node, c)| {
                            *node == name && c.field == EmitterField::MaterialColor
                        })
                    })
                    .map_or([1.0; 4], |(_, c)| c.at4(age));
                let mesh = &m.model.meshes[m.mesh];
                append_mesh_passes(
                    mesh,
                    world,
                    [
                        tint[0] * user[0],
                        tint[1] * user[1],
                        tint[2] * user[2],
                        tint[3] * alpha * user[3],
                    ],
                    scroll_offset(m.scroll, self.elapsed),
                    std::iter::once((m.texture, m.blend)).chain(m.distortion),
                    batches,
                );
            }
        }
    }

    /// Once a second with `DAO_VFX_LOG`: the effects with their attach points (`gone` when the
    /// creature is not in the world), the emitters and their live particles, the hook emitters with
    /// their hooks found, the lights and the batches the frame draws.
    fn log_summary(
        &mut self,
        dt: f32,
        attach: &HashMap<u32, Mat4>,
        hooks: (usize, usize),
        lights: usize,
        batches: &[particles::ParticleBatch],
    ) {
        self.log_clock += dt;
        if self.log_clock < 1.0 {
            return;
        }
        self.log_clock = 0.0;
        let effects: Vec<String> = self
            .effects
            .iter()
            .map(|e| {
                // The effect's own emitters: how many have particles, and where the first one is
                let own = self.sims.iter().filter(|s| s.owner == Some(e.id));
                let live = own.clone().filter(|s| !s.emitter.is_empty()).count();
                let particles: usize = own.clone().map(|s| s.emitter.len()).sum();
                let first = own.clone().find_map(|s| s.emitter.origin());
                let phases = e.phases.len() + usize::from(e.current.is_some());
                match attach.get(&e.id) {
                    Some(at) => format!(
                        "{} on {:?} at {:.2?} ({phases} phases left; {} emitters, {live} with particles, {particles} particles, first {first:.2?})",
                        e.id,
                        e.attach,
                        at.w_axis.truncate(),
                        own.count(),
                    ),
                    None => format!("{} on {:?} (gone)", e.id, e.attach),
                }
            })
            .collect();
        let live = self.sims.iter().filter(|s| !s.emitter.is_empty()).count();
        let particles: usize = self.sims.iter().map(|s| s.emitter.len()).sum();
        let first = self
            .sims
            .iter()
            .find_map(|s| s.emitter.origin().filter(|_| !s.emitter.is_empty()));
        let vertices: usize = batches.iter().map(|b| b.vertices.len()).sum();
        vlog!(
            "frame: effects [{}]; emitters {} ({live} with particles, first at {first:.2?}); \
             particles {particles}; lights {lights}; batches {} ({vertices} vertices); \
             hook emitters {} of {} hooks found",
            effects.join("; "),
            self.sims.len(),
            batches.len(),
            hooks.1,
            hooks.0,
        );
    }

    fn wind_frame(&self) -> Option<(glam::Vec2, f32)> {
        self.wind.map(|wind| (wind.velocity(self.elapsed), self.elapsed as f32))
    }

    fn add_wind_leaves(&self, camera: &Camera, batches: &mut Vec<particles::ParticleBatch>) {
        if let Some(leaf_sources) = &self.wind_leaves {
            // Insects still fly when ambient wind is disabled.
            let wind = self.wind.unwrap_or(viewer::wind::Wind::CALM);
            let batch = leaf_sources.leaves.batch(wind, self.elapsed, camera, leaf_sources.uploaded);
            if !batch.vertices.is_empty() {
                batches.push(batch);
            }
        }
    }

    /// Upload the textures of the area's emitters, and start the emitters.
    fn upload_area(&mut self, rm: &ResMan, live: &Live<'_>) {
        if let Some(texture) = self.wind_leaves.as_mut().and_then(|leaves| leaves.staging.take()) {
            let uploaded = self.upload(live, &texture);
            if let Some(leaves) = self.wind_leaves.as_mut() {
                leaves.uploaded = uploaded;
            }
        }
        for (mut batch, texture) in std::mem::take(&mut self.area_mesh_pending) {
            batch.texture = self.upload(live, &texture);
            self.area_meshes.push(batch);
        }
        for (source, texture) in std::mem::take(&mut self.area_pending) {
            let index = self.upload(live, &texture);
            let seed = self.seed();
            let speed = self.scroll_speed(
                rm,
                &source.emitter.material,
                &source.emitter.material_library,
            );
            let mut emitter = particles::Emitter::new(
                source.emitter,
                source.transform,
                index,
                source.blend,
                seed,
            );
            emitter.size_scale = particle_size_scale(source.transform);
            emitter.scroll_speed = speed;
            emitter.wind_response = source.wind_response;
            prewarm_area_emitter(&mut emitter, self.wind, self.elapsed);
            // Placed burst events are not read; retain the existing per-second approximation.
            emitter.params.burst = false;
            self.sims.push(Sim {
                owner: None,
                hook: None,
                local: source.transform,
                chain: Vec::new(),
                anim: None,
                emitter,
                age: 0.0,
                clip_speed: 1.0,
                curves: Vec::new(),
                bursts: Vec::new(),
                fired: 0,
                cycle: 0.0,
                pass: 0,
            });
        }
    }

    /// Whether the row `row` is already playing on `attach` (a projectile is not one).
    fn playing(&self, attach: ObjectId, row: i32) -> bool {
        self.effects
            .iter()
            .any(|e| e.attach == attach && e.row == row && e.flight.is_none())
    }

    /// Start the visuals the requests ask for.
    fn take_requests(&mut self, world: &mut World, rm: &ResMan) {
        for request in std::mem::take(&mut self.requests) {
            match request {
                Request::Cast {
                    caster,
                    target,
                    ability,
                    delay,
                } => {
                    let visuals = world.ability_visuals(ability);
                    vlog!(
                        "cast ability {ability} by {caster:?} at {target:?} (target present: {}): conjure {}, impacts {:?}, projectile {}, delay {delay:.2}",
                        world.object(target).is_some(),
                        visuals.conjure,
                        visuals.impact,
                        visuals.projectile
                    );
                    if visuals.conjure != 0 {
                        // The conjure lasts until the impact
                        self.start_row(world, rm, visuals.conjure, caster, 0.0, Some(delay), 0.0);
                        if target != caster {
                            if let Some(e) = self.effects.last() {
                                self.aims.insert(e.id, target);
                            }
                        }
                    }
                }
                Request::Impact {
                    caster,
                    target,
                    ability,
                } => {
                    let visuals = world.ability_visuals(ability);
                    for impact in visuals.impact.into_iter().filter(|&v| v != 0) {
                        let before = self.effects.len();
                        self.start_row(world, rm, impact, target, 0.0, None, 0.0);
                        if target != caster && self.effects.len() > before {
                            if let Some(e) = self.effects.last() {
                                self.aims.insert(e.id, caster);
                            }
                        }
                    }
                }
                Request::Shot {
                    from,
                    to,
                    model,
                    wait,
                    length,
                    arrow,
                } => self.start_flight(rm, &model, from, to, length, wait, arrow),
                Request::Visual {
                    target,
                    vfx,
                    duration,
                    worn,
                } => {
                    vlog!(
                        "visual row {vfx} on {target:?} (target present: {}, worn {worn})",
                        world.object(target).is_some()
                    );
                    let before = self.effects.len();
                    self.start_row(world, rm, vfx, target, 0.0, None, duration);
                    if worn && self.effects.len() > before {
                        if let Some(effect) = self.effects.last_mut() {
                            effect.worn = true;
                            effect.weapon_slot = world.worn_visual_slot(target, vfx);
                        }
                    }
                }
            }
        }
    }

    /// Start the `vfx_base` row `id` on `attach`, after `wait` seconds. `cap` cuts the row's first
    /// phase short (the conjure ends at the impact), and `duration` replaces the duration phase.
    #[allow(clippy::too_many_arguments)]
    fn start_row(
        &mut self,
        world: &World,
        rm: &ResMan,
        id: i32,
        attach: ObjectId,
        wait: f32,
        cap: Option<f32>,
        duration: f32,
    ) {
        if self.effects.len() >= MAX_EFFECTS {
            return;
        }
        // Harness: `DAO_VFX_SKIP=1067,1068` starts none of these rows (to see a body without its effect).
        if std::env::var("DAO_VFX_SKIP").is_ok_and(|v| {
            v.split(',')
                .any(|r| r.trim().parse::<i32>().is_ok_and(|r| r == id))
        }) {
            vlog!("row {id}: skipped (DAO_VFX_SKIP)");
            return;
        }
        let table = self.table.get_or_insert_with(|| world.visual_effects());
        let Some(row) = find_effect(table, id).cloned() else {
            vlog!("row {id}: not in vfx_base ({} rows read)", table.len());
            return;
        };
        let Some(name) = row.model_names.first().cloned() else {
            vlog!("row {id} ({}): no model name", row.label);
            return;
        };
        let Some(model) = self.model(rm, &name) else {
            vlog!("row {id} ({}): model {name} did not load", row.label);
            return;
        };

        let remote_spec = model.remote_material.clone();
        let impact_length = gad_length(rm, &name, "impa").unwrap_or(DEFAULT_IMPACT);
        vlog!(
            "row {id} ({}, type {}) on {attach:?}: model {name} ({} emitters, {} lights in its roots), impact {impact_length:.2}s, cap {cap:?}, duration {duration:.2}",
            row.label,
            row.kind,
            count_emitters(&model.roots),
            count_lights(&model.roots),
        );
        let mut phases = VecDeque::new();
        phases.push_back(Phase {
            model: model.clone(),
            length: cap.map_or(impact_length, |c| impact_length.min(c)),
            birth: true,
            sound: phase_sound(&row.sound_impact),
            curves: phase_curves(rm, &name, "impa"),
            anim: phase_animation(rm, &name, "impa"),
            bursts: phase_bursts(rm, &name, "impa"),
            cycle: 0.0,
            clip_offset: 0.0,
            clip_speed: 1.0,
        });
        // A type F row runs its impact only, but three of them (1509, 1524, 4042) keep their events in the `dura` clip:
        // the duration phase plays once for them, as its sidecar's length, with no cessation (pass 737, GUESSED)
        let fire_dura = row.kind == "F" && gad_length(rm, &name, "dura").is_some();
        if (row.kind == "D" || fire_dura) && cap.is_none() {
            let dura = if duration > 0.0 {
                duration
            } else {
                gad_length(rm, &name, "dura").unwrap_or(DEFAULT_DURATION)
            };
            phases.push_back(Phase {
                model: model.clone(),
                length: dura,
                birth: true,
                sound: phase_sound(&row.sound_duration),
                curves: phase_curves(rm, &name, "dura"),
                anim: phase_animation(rm, &name, "dura"),
                bursts: phase_bursts(rm, &name, "dura"),
                cycle: gad_length(rm, &name, "dura").unwrap_or(0.0),
                clip_offset: 0.0,
                clip_speed: 1.0,
            });
            if fire_dura {
                // the single pass of an F row's duration clip
                if let Some(last) = phases.back_mut() {
                    last.cycle = 0.0;
                }
            } else {
                phases.push_back(Phase {
                    model,
                    length: gad_length(rm, &name, "cess").unwrap_or(DEFAULT_CESSATION),
                    birth: false,
                    sound: phase_sound(&row.sound_cessation),
                    curves: phase_curves(rm, &name, "cess"),
                    anim: phase_animation(rm, &name, "cess"),
                    bursts: phase_bursts(rm, &name, "cess"),
                    cycle: 0.0,
                    clip_offset: 0.0,
                    clip_speed: 1.0,
                });
            }
        }

        let remote = remote_spec.map(|spec| EffectRemote {
            alpha: spec.alpha,
            falloff: spec.falloff,
            tint: spec.tint,
            spec,
            loaded: false,
            decal: None,
        });
        self.next_id = self.next_id.wrapping_add(1);
        self.effects.push(Effect {
            id: self.next_id,
            attach,
            row: id,
            worn: false,
            weapon_slot: None,
            wait,
            phases,
            current: None,
            left: 0.0,
            lights: Vec::new(),
            meshes: Vec::new(),
            splats: Vec::new(),
            flight: None,
            landing_anchor: None,
            landing_phase: None,
            remote,
            tint: row.tint.unwrap_or([1.0; 4]),
        });
    }

    /// Start a projectile from `from` to `to` over `length` seconds, its model the guess for the
    /// conjure row `conjure`'s element. Nothing starts if that model does not exist.
    fn start_flight(
        &mut self,
        rm: &ResMan,
        projectile: &str,
        from: ObjectId,
        to: ObjectId,
        length: f32,
        wait: f32,
        arrow: Option<Arrow>,
    ) {
        if self.effects.len() >= MAX_EFFECTS {
            return;
        }
        let Some(model) = self.model(rm, projectile) else {
            vlog!("flight: projectile model {projectile} did not load");
            return;
        };
        vlog!("flight: {projectile} from {from:?} to {to:?} over {length:.2}s");
        let mut phases = VecDeque::new();
        phases.push_back(Phase {
            model: model.clone(),
            length,
            birth: true,
            sound: None,
            curves: phase_curves(rm, projectile, "dura"),
            anim: phase_animation(rm, projectile, "dura"),
            bursts: phase_bursts(rm, projectile, "dura"),
            cycle: gad_length(rm, projectile, "dura").unwrap_or(0.0),
            clip_offset: 0.0,
            clip_speed: 1.0,
        });
        let landing_phase = gad_length(rm, projectile, "cess")
            .filter(|&v| v > 0.0)
            .map(|length| Phase {
                model,
                length,
                birth: true,
                sound: None,
                curves: phase_curves(rm, projectile, "cess"),
                anim: phase_animation(rm, projectile, "cess"),
                bursts: phase_bursts(rm, projectile, "cess"),
                cycle: 0.0,
                clip_offset: 0.0,
                clip_speed: 1.0,
            });
        self.next_id = self.next_id.wrapping_add(1);
        self.effects.push(Effect {
            id: self.next_id,
            attach: from,
            row: 0,
            worn: false,
            weapon_slot: None,
            wait,
            phases,
            current: None,
            left: 0.0,
            lights: Vec::new(),
            meshes: Vec::new(),
            splats: Vec::new(),
            flight: Some(Flight {
                to,
                length,
                elapsed: 0.0,
                arrow,
            }),
            landing_anchor: None,
            landing_phase,
            remote: None,
            // The projectile's model is the `PRJ_base` row's, not a visual row's: no tint
            tint: [1.0; 4],
        });
    }

    /// Advance effect `index` by `dt`, beginning its phases as they come due. False when it has
    /// no phase left.
    fn step_effect(&mut self, index: usize, dt: f32, rm: &ResMan, live: &Live<'_>) -> bool {
        if self.effects[index].wait > 0.0 {
            self.effects[index].wait -= dt;
            return true;
        }
        if let Some(flight) = &mut self.effects[index].flight {
            flight.elapsed += dt;
        }
        self.effects[index].left -= dt;
        loop {
            if self.effects[index].current.is_some() && self.effects[index].left > 0.0 {
                return true;
            }
            // The running phase is over: its emitters stop making particles, and its lights go.
            let id = self.effects[index].id;
            self.stop(id);
            self.effects[index].lights.clear();
            self.effects[index].meshes.clear();
            self.effects[index].splats.clear();
            self.effects[index].current = None;
            let Some(next) = self.effects[index].phases.pop_front() else {
                return false;
            };
            if let Some(sound) = &next.sound {
                if self.sounds.len() < MAX_SIMS {
                    self.sounds
                        .push((self.effects[index].attach, sound.clone()));
                }
            }
            self.effects[index].left += next.length;
            if next.birth {
                self.begin(index, &next, rm, live);
            }
            self.effects[index].current = Some(next);
        }
    }

    /// Start the emitters and the lights of a birthing phase of effect `index`.
    fn begin(&mut self, index: usize, phase: &Phase, rm: &ResMan, live: &Live<'_>) {
        let id = self.effects[index].id;
        let attach = self.effects[index].attach;
        // The phase's emitters: started, under a hook, and the ones that did not start, by reason
        let (mut started, mut hooked, mut distortion, mut capped) = (0, 0, 0, 0);
        for (path, hook_index, node) in emitter_paths(&phase.model.roots) {
            // Model-only cutscene actors have no creature skeleton. Their entire node path is
            // relative to the authored actor transform, even when a node is named like a hook.
            let hook_index = if attach == ObjectId::INVALID {
                None
            } else {
                hook_index
            };
            let world = path_product(&path, None, 0.0);
            // Placed from its hook (the hook's own transform is the creature's node), or from the
            // model's root
            let weapon_slot = self.effects[index].weapon_slot;
            let hook_name = hook_index.map(|i| HookRef {
                name: path[i].name.clone(),
                part: path[i].part,
                slot: weapon_slot,
            });
            let chain = match hook_index {
                Some(i) => path[i..].to_vec(),
                None => path.clone(),
            };
            if let Some(light) = &node.light {
                let seed = node.name.bytes().fold(id.max(1), |hash, b| {
                    hash.wrapping_mul(16_777_619) ^ u32::from(b)
                });
                self.effects[index].lights.push(EffectLight {
                    chain: chain.clone(),
                    hook: hook_name.clone(),
                    anim: phase.anim.clone(),
                    light: light.clone(),
                    name: node.name.to_ascii_lowercase(),
                    flicker: viewer::scene::LightFlicker::new(seed),
                });
            }
            if let Some(mesh) = node.mesh {
                let name = phase.model.meshes[mesh].material_name.clone();
                if let Some((texture, blend, _)) = self.material(rm, live, &name, "", false) {
                    let distortion = if matches!(blend, particles::ParticleBlend::Distortion(_)) {
                        None
                    } else {
                        self.mesh_distortion(rm, live, &name)
                    };
                    let scroll = self.scroll_speed(rm, &name, "");
                    self.effects[index].meshes.push(EffectMesh {
                        model: phase.model.clone(),
                        mesh,
                        chain: chain.clone(),
                        hook: hook_name.clone(),
                        anim: phase.anim.clone(),
                        texture,
                        blend,
                        scroll,
                        distortion,
                    });
                    vlog!("effect {id}: mesh {} (material {name}) started", node.name);
                } else {
                    vlog!(
                        "effect {id}: mesh {} material {name} has no usable distortion map",
                        node.name
                    );
                }
            }
            let Some(params) = &node.emitter else {
                continue;
            };
            // A splat emitter lays a decal on the ground; it makes no particles
            if params.splat[0] > 0.0 && viewer::assets::is_splat_material(rm, &params.material) {
                if let Some((texture, _, _)) =
                    self.material(rm, live, &params.material, &params.material_library, false)
                {
                    self.effects[index].splats.push(EffectSplat {
                        name: node.name.to_ascii_lowercase(),
                        texture,
                        size: params.splat,
                        colour: params.splat_colour,
                    });
                    vlog!(
                        "effect {id}: splat {} {:?} m started",
                        node.name,
                        params.splat
                    );
                }
                continue;
            }
            if self.sims.len() >= MAX_SIMS {
                capped += 1;
                continue;
            }
            // Harness: `DAO_VFX_NO_EMIT=ROta,Smoke_add` leaves these emitters out (to see what each one draws).
            if std::env::var("DAO_VFX_NO_EMIT").is_ok_and(|v| {
                v.split(',')
                    .any(|n| n.trim().eq_ignore_ascii_case(&node.name))
            }) {
                continue;
            }
            let Some((texture, blend, slices)) = self.material(
                rm,
                live,
                &params.material,
                &params.material_library,
                params.flipbook_type == 2,
            ) else {
                distortion += 1;
                vlog!(
                    "effect {id}: emitter {} material {} has no usable distortion map",
                    node.name,
                    params.material
                );
                continue;
            };
            started += 1;
            hooked += usize::from(hook_index.is_some());
            // The fields the phase's `.ani` animates, at the phase's start (the model's own birth
            // rate is often 0: the curve gives the birth)
            let curves: Vec<Curve> = phase
                .curves
                .iter()
                .filter(|(name, _)| *name == node.name.to_ascii_lowercase())
                .map(|(_, curve)| curve.clone())
                .collect();
            let mut params = params.clone();
            if slices > 1 {
                params.flipbook_rows = slices;
                params.flipbook_columns = 1;
                params.flipbook_type = 2;
            }
            for curve in &curves {
                curve.apply(&mut params, 0.0);
            }
            viewer::assets::configure_emitter_uv(rm, &mut params);
            vlog!(
                "effect {id}: emitter {} (material {}, texture {texture}, blend {blend:?}, birth {} (range {}, {} curves), life {:.2}, spread {:?}, scale {:.2}, colour {:?}, colour multiplier {:?}) at {:.2?}, under hook {:?}",
                node.name,
                params.material,
                params.birth_rate,
                params.birth_rate_range,
                curves.len(),
                params.life,
                params.spawn_spread,
                params.scale_range,
                params.age_map.get(params.age_map.len() / 2).map(|key| key.color),
                params.color_multiplier,
                world.transform_point3(Vec3::ZERO),
                hook_name,
            );
            let seed = self.seed();
            let mut emitter = particles::Emitter::new(params, Mat4::IDENTITY, texture, blend, seed);
            emitter.scroll_speed = self.scroll_speed(
                rm,
                &emitter.params.material,
                &emitter.params.material_library,
            );
            emitter.user_color = self.effects[index].tint;
            if !emitter.params.mesh_model.is_empty() {
                emitter.mesh = self.particle_mesh(rm, &emitter.params.mesh_model);
            }
            self.sims.push(Sim {
                owner: Some(id),
                hook: hook_name.map(|name| (attach, name)),
                local: Mat4::IDENTITY,
                chain,
                anim: phase.anim.clone(),
                emitter,
                age: phase.clip_offset,
                clip_speed: phase.clip_speed,
                curves,
                bursts: phase
                    .bursts
                    .iter()
                    .filter(|(_, name)| *name == node.name.to_ascii_lowercase())
                    .map(|(time, _)| *time)
                    .collect(),
                fired: 0,
                cycle: phase.cycle,
                pass: 0,
            });
        }
        vlog!(
            "effect {id}: phase begins, {started} emitters started ({hooked} under hooks), {distortion} missing distortion maps, {capped} over the cap; lights {}",
            self.effects[index].lights.len()
        );
    }

    /// Stop the emitters of effect `id` from making particles. Their live particles die out.
    fn stop(&mut self, id: u32) {
        self.aims.remove(&id);
        for sim in &mut self.sims {
            if sim.owner == Some(id) {
                sim.emitter.birthing = false;
            }
        }
    }

    fn scroll_speed(&mut self, rm: &ResMan, name: &str, library: &str) -> [f32; 2] {
        let key = (name.to_ascii_lowercase(), library.to_ascii_lowercase());
        *self
            .scroll_materials
            .entry(key)
            .or_insert_with(|| effect_material_scroll(rm, name, library))
    }

    /// The effect texture and blend of an emitter's material. A missing distortion map is skipped;
    /// other materials that do not load fall back to additive white.
    fn material(
        &mut self,
        rm: &ResMan,
        live: &Live<'_>,
        name: &str,
        library: &str,
        volume: bool,
    ) -> Option<(usize, particles::ParticleBlend, u32)> {
        let key = (
            name.to_ascii_lowercase(),
            library.to_ascii_lowercase(),
            volume,
        );
        if let Some(cached) = self.materials.get(&key) {
            return *cached;
        }
        let result = match viewer::assets::particle_material_for_emitter(rm, name, library, volume)
        {
            Ok(None) => None,
            Ok(Some((texture, blend, slices))) => {
                Some((self.upload(live, &texture), blend, slices))
            }
            Err(e) => {
                eprintln!("warning: effect material {name}: {e:#}");
                let white = Texture {
                    name: "<white>".into(),
                    width: 1,
                    height: 1,
                    rgba: vec![255; 4],
                    compressed: None,
                };
                Some((
                    self.upload(live, &white),
                    particles::ParticleBlend::Additive,
                    1,
                ))
            }
        };
        self.materials.insert(key, result);
        result
    }

    fn mesh_distortion(
        &mut self,
        rm: &ResMan,
        live: &Live<'_>,
        name: &str,
    ) -> Option<(usize, particles::ParticleBlend)> {
        let key = name.to_ascii_lowercase();
        if let Some(cached) = self.mesh_distortions.get(&key) {
            return *cached;
        }
        let result = viewer::assets::distortion_material(rm, name)
            .ok()
            .flatten()
            .map(|(texture, blend)| (self.upload(live, &texture), blend));
        self.mesh_distortions.insert(key, result);
        result
    }

    /// The effect texture of `texture`, uploaded the first time it is seen.
    fn upload(&mut self, live: &Live<'_>, texture: &Texture) -> usize {
        if let Some(&index) = self.textures.get(&texture.name) {
            return index;
        }
        let index = live.effect_texture(texture);
        self.textures.insert(texture.name.clone(), index);
        index
    }

    /// The model `name`, read once. None if it does not load.
    fn model(&mut self, rm: &ResMan, name: &str) -> Option<Arc<ModelData>> {
        if let Some(model) = self.models.get(name) {
            return model.clone();
        }
        let model = match aurora::filetype::from_extension("mmh").map(|mmh| rm.get(name, mmh)) {
            Some(Ok(bytes)) => match parse_effect_model(rm, &bytes) {
                Ok(model) => Some(Arc::new(model)),
                Err(e) => {
                    vlog!("model {name}: parse failed: {e:#}");
                    None
                }
            },
            Some(Err(e)) => {
                vlog!("model {name}: not read: {e:#}");
                None
            }
            None => None,
        };
        self.models.insert(name.to_owned(), model.clone());
        model
    }

    /// The triangles of the first mesh of the model a mesh emitter's particles are (`fx_m_sphere`): position and uv of
    /// each corner. None if the model or its mesh is not there (the particles stay quads).
    fn particle_mesh(&mut self, rm: &ResMan, name: &str) -> Option<particles::ParticleMesh> {
        let model = self.model(rm, name.trim_end_matches(".mmh"))?;
        let mesh = model.meshes.first()?;
        let corners: Vec<_> = mesh
            .indices
            .iter()
            .filter_map(|&i| {
                let i = usize::from(i);
                Some((
                    *mesh.vertices.positions.get(i)?,
                    mesh.vertices.uv0.get(i).copied().unwrap_or([0.0; 2]),
                ))
            })
            .collect();
        (corners.len() >= 3).then(|| Arc::new(corners))
    }

    fn seed(&mut self) -> u32 {
        self.seeds = self.seeds.wrapping_add(1);
        self.seeds.wrapping_mul(2_654_435_761).max(1)
    }
}

/// The MMH's list of the MSH files its mesh nodes use (field 6306).
const F_MMH_MSH_LIST: u32 = 6306;

/// Parse an effect model with its meshes. The meshes come from the MSH the MMH names; a model whose
/// mesh nodes use a shared mesh (the aura's `fx_l_plane.msh`, listed in the MMH beside its own MSH)
/// takes the first of those MSH files that has the chunks it asks for.
fn parse_effect_model(rm: &ResMan, mmh: &[u8]) -> anyhow::Result<ModelData> {
    let msh_type = aurora::filetype::from_extension("msh");
    let get = |name: &str| msh_type.and_then(|t| rm.get(name.trim_end_matches(".msh"), t).ok());
    let own = render::model_dragonage::msh_name(mmh).ok();
    let own_bytes = own.as_deref().and_then(get);
    let model = ModelData::parse(mmh, own_bytes.as_deref())?;
    let wants_mesh = model.roots.iter().any(has_mesh_kind);
    if !model.meshes.is_empty() || !wants_mesh {
        return Ok(model);
    }
    // The other MSH files the MMH lists (`kGFF4ModelMeshFiles`, 6306)
    let others = aurora::gff4::Gff4::parse(mmh.to_vec())
        .ok()
        .and_then(|gff| {
            gff.top_level()
                .get_string_list(F_MMH_MSH_LIST)
                .ok()
                .flatten()
        })
        .unwrap_or_default();
    for word in others {
        let word = word.trim_end_matches('\0').to_string();
        if Some(word.as_str()) == own.as_deref() {
            continue;
        }
        if let Some(bytes) = get(&word) {
            if let Ok(other) = ModelData::parse(mmh, Some(&bytes)) {
                if !other.meshes.is_empty() {
                    return Ok(other);
                }
            }
        }
    }
    Ok(model)
}

/// Whether a node of the tree is a mesh node.
fn has_mesh_kind(node: &ModelNode) -> bool {
    node.kind == render::model_dragonage::NodeKind::Mesh || node.children.iter().any(has_mesh_kind)
}

/// The `AnimLength` of the `.gad` sidecar of phase `phase` of `model` (`impa`, `dura` or `cess`).
fn gad_length(rm: &ResMan, model: &str, phase: &str) -> Option<f32> {
    let gad = aurora::filetype::from_extension("gad")?;
    let bytes = rm.get(&format!("{model}.{phase}"), gad).ok()?;
    let gff = aurora::gff4::Gff4::parse(bytes).ok()?;
    gff.top_level().get_f32(F_ANIM_LENGTH).ok().flatten()
}

#[cfg(test)]
mod sweep;

/// Restrict optional receiver modulation to dark red stains; other splats retain their native blend.
fn is_dark_red_stain(colour: [f32; 4]) -> bool {
    colour[0] > 0.0 && colour[0] <= 0.5 && colour[1] == 0.0 && colour[2] == 0.0
}

/// Tessellate a ground splat and project it onto the nearby floor. A missing floor or a
/// vertical discontinuity drops the affected triangles, so a decal cannot span a chasm.
fn projected_splat(
    transform: Mat4,
    size: [f32; 2],
    colour: [f32; 4],
    uv_origin: [f32; 2],
    uv_size: f32,
    floor: impl Fn(Vec3) -> Option<f32>,
) -> Vec<particles::ParticleVertex> {
    const GRID: usize = 10;
    const MAX_DROP: f32 = 2.0;
    let mut grid = Vec::with_capacity((GRID + 1) * (GRID + 1));
    for y in 0..=GRID {
        for x in 0..=GRID {
            let (u, v) = (x as f32 / GRID as f32, y as f32 / GRID as f32);
            let p = transform.transform_point3(Vec3::new(
                (u - 0.5) * size[0],
                (v - 0.5) * size[1],
                0.0,
            ));
            let z = floor(p).filter(|z| z.is_finite() && (*z - p.z).abs() <= MAX_DROP);
            grid.push(z.map(|z| particles::ParticleVertex {
                position: [p.x, p.y, z + 0.03],
                uv: [
                    uv_origin[0] + u * uv_size,
                    uv_origin[1] + (1.0 - v) * uv_size,
                ],
                color: colour,
            }));
        }
    }
    let mut out = Vec::new();
    for y in 0..GRID {
        for x in 0..GRID {
            let a = y * (GRID + 1) + x;
            for indices in [[a, a + 1, a + GRID + 2], [a, a + GRID + 2, a + GRID + 1]] {
                if let [Some(a), Some(b), Some(c)] = indices.map(|i| grid[i]) {
                    let (min, max) = [a.position[2], b.position[2], c.position[2]]
                        .into_iter()
                        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), z| {
                            (lo.min(z), hi.max(z))
                        });
                    if max - min <= MAX_DROP {
                        out.extend([a, b, c]);
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod splat_projection_tests {
    use super::*;

    #[test]
    fn stain_enhancement_excludes_other_splat_colours() {
        assert!(is_dark_red_stain([0.4, 0.0, 0.0, 1.0]));
        assert!(!is_dark_red_stain([0.0, 0.4, 0.0, 1.0]));
        assert!(!is_dark_red_stain([1.0, 0.0, 0.0, 1.0]));
        assert!(!is_dark_red_stain([0.0; 4]));
    }

    #[test]
    fn follows_sloped_floor_and_drops_missing_or_distant_cells() {
        let make = |f: &dyn Fn(Vec3) -> Option<f32>| {
            projected_splat(Mat4::IDENTITY, [2.0, 2.0], [1.0; 4], [0.0; 2], 1.0, f)
        };
        let sloped = make(&|p| Some(p.x * 0.25));
        assert_eq!(sloped.len(), 600);
        for v in &sloped {
            assert!((v.position[2] - (v.position[0] * 0.25 + 0.03)).abs() < 1e-5);
        }
        let clipped = make(&|p| if p.x > 0.0 { None } else { Some(0.0) });
        assert!(clipped.len() < sloped.len() && !clipped.is_empty());
        assert!(make(&|_| Some(-10.0)).is_empty());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires an installed game in DAO_PATH"]
    fn repeated_tavern_emitters_share_staged_texture_data() {
        use std::collections::HashMap;
        use std::sync::Arc;
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let scene = viewer::assets::load_room_scene(&rm, "den020d").unwrap();
        let mut player = super::VfxPlay::default();
        player.enter_area(&scene);
        let mut unique = HashMap::new();
        let mut unshared_bytes = 0;
        for (source, texture) in &player.area_pending {
            let size = texture.rgba.len()
                + texture
                    .compressed
                    .as_ref()
                    .map_or(0, |c| c.mips.iter().map(Vec::len).sum());
            unshared_bytes += size;
            let (first, _) = unique.entry(source.texture).or_insert((texture, size));
            assert!(Arc::ptr_eq(first, texture));
        }
        let bytes: usize = unique.values().map(|(_, size)| size).sum();
        eprintln!("{} emitters, {} unique textures, {bytes} staged bytes, {unshared_bytes} with per-placement copies",
            player.area_pending.len(), unique.len());
        assert!(bytes > 0 && bytes < unshared_bytes);
    }
    use super::{
        decal_target, decal_tint, emitter_paths, gore_material, particle_size_scale, hooked_nodes,
        is_crust_hook, light_colour, parse_effect_model, path_product, path_transform,
        phase_animation, phase_curves, Curve, EmitterField, PathNode,
    };
    use glam::Vec3;
    use render::anim_dragonage::AnimData;
    use render::model_dragonage::{ModelData, ModelNode, NodeKind};

    #[test]
    fn chunky_scroll_uses_material_speed_and_shared_time() {
        let mut data = render::model_dragonage::MaterialData::default();
        data.material = "VFX.mat".into();
        data.vectors
            .insert("mml_vUVScrollSpeed".into(), [0.25, -0.5, 9.0, 9.0]);
        for semantic in ["ChunkyScroll", "ChunkyScrollBlend", "ChunkyScrollAddv"] {
            data.default_semantic = semantic.into();
            assert_eq!(super::scroll_from_material(&data), [0.25, -0.5]);
        }
        assert_eq!(super::scroll_offset([0.25, -0.5], 2.5), [0.625, 0.75]);
        data.default_semantic = "ChunkyBlend".into();
        assert_eq!(super::scroll_from_material(&data), [0.0; 2]);
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn shipped_effect_mesh_scrolls_by_its_material() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model = parse_effect_model(&rm, &rm.get("fxp_anora_door_c", mmh).unwrap()).unwrap();
        let mesh = model
            .meshes
            .iter()
            .find(|m| m.material_name.eq_ignore_ascii_case("fx_c_cloud_add"))
            .unwrap();
        let speed = super::effect_material_scroll(&rm, &mesh.material_name, "");
        assert_eq!(speed, [0.1, -0.3]);
        let mut batches = Vec::new();
        super::append_mesh_passes(
            mesh,
            glam::Mat4::IDENTITY,
            [1.0; 4],
            super::scroll_offset(speed, 0.5),
            [(0, viewer::particles::ParticleBlend::Additive)],
            &mut batches,
        );
        let first = usize::from(mesh.indices[0]);
        let uv = mesh.vertices.uv0[first];
        let actual = batches[0].vertices[0].uv;
        assert!((actual[0] - (uv[0] + 0.05)).abs() < 1e-5);
        assert!((actual[1] - (uv[1] + 0.85)).abs() < 1e-5);
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn shipped_emitter_uses_its_bound_scroll_material() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model = parse_effect_model(&rm, &rm.get("fxp_popf_p", mmh).unwrap()).unwrap();
        let emitter = emitter_paths(&model.roots)
            .into_iter()
            .filter_map(|(_, _, n)| n.emitter.as_ref())
            .find(|e| e.material.eq_ignore_ascii_case("fx_c_cloud_add"))
            .unwrap();
        assert_eq!(
            super::effect_material_scroll(&rm, &emitter.material, &emitter.material_library),
            [0.1, -0.3]
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn dual_pass_effect_mesh_shares_transformed_vertices_and_fade() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model = parse_effect_model(&rm, &rm.get("hro_brknwll_snow_0", mmh).unwrap()).unwrap();
        let mesh = model
            .meshes
            .iter()
            .find(|m| m.material_name.eq_ignore_ascii_case("PRP_Icicle"))
            .unwrap();
        let (_, blend) = viewer::assets::distortion_material(&rm, &mesh.material_name)
            .unwrap()
            .unwrap();
        assert!(matches!(
            blend,
            viewer::particles::ParticleBlend::Distortion(_)
        ));
        let transform = glam::Mat4::from_translation(Vec3::new(2.0, 3.0, 4.0))
            * glam::Mat4::from_rotation_z(0.7);
        let color = [0.7, 0.6, 0.5, 0.25];
        let mut batches = Vec::new();
        super::append_mesh_passes(
            mesh,
            transform,
            color,
            [0.0; 2],
            [(0, viewer::particles::ParticleBlend::Alpha), (1, blend)],
            &mut batches,
        );
        assert_eq!(batches.len(), 2);
        assert!(!batches[0].vertices.is_empty());
        assert_eq!(batches[0].vertices, batches[1].vertices);
        assert_eq!(batches[0].vertices[0].color, color);
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn shipped_candle_glow_keeps_its_anisotropic_axes() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model = parse_effect_model(&rm, &rm.get("fxe_fire_cnd_p", mmh).unwrap()).unwrap();
        let mut glow = emitter_paths(&model.roots)
            .into_iter()
            .find_map(|(_, _, n)| (n.name == "glow").then(|| n.emitter.clone()).flatten())
            .unwrap();
        assert_eq!(glow.orientation, 0);
        assert_eq!(glow.age_map[0].scale, [0.15, 0.12]);
        // Make a single particle without changing the authored size or rotation.
        glow.birth_rate = 10.0;
        glow.birth_rate_range = 0.0;
        let mut emitter = viewer::particles::Emitter::new(
            glow,
            glam::Mat4::IDENTITY,
            0,
            viewer::particles::ParticleBlend::Additive,
            5,
        );
        emitter.update(0.1, glam::Mat4::IDENTITY);
        let (right, up) = viewer::particles::billboard_basis(Vec3::Y);
        let mut vertices = Vec::new();
        emitter.quads(right, up, &mut vertices);
        let extent = |axis: Vec3| {
            let project = |v: &viewer::particles::ParticleVertex| Vec3::from(v.position).dot(axis);
            vertices
                .iter()
                .map(project)
                .fold(f32::NEG_INFINITY, f32::max)
                - vertices.iter().map(project).fold(f32::INFINITY, f32::min)
        };
        assert!((extent(right) / extent(up) - 0.12 / 0.15).abs() < 1e-4);
        assert!(emitter_paths(&model.roots)
            .iter()
            .any(|(_, _, n)| n.name == "Flame01"
                && n.emitter.as_ref().is_some_and(|e| e.orientation == 3)));
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn placed_candle_starts_with_live_particles_but_bursts_do_not() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model = parse_effect_model(&rm, &rm.get("fxe_fire_cnd_p", mmh).unwrap()).unwrap();
        let source = emitter_paths(&model.roots)
            .into_iter()
            .find_map(|(_, _, node)| {
                (node.name == "Flame01")
                    .then(|| node.emitter.clone())
                    .flatten()
            })
            .unwrap();
        let make = |params| {
            viewer::particles::Emitter::new(
                params,
                glam::Mat4::IDENTITY,
                0,
                viewer::particles::ParticleBlend::Additive,
                1,
            )
        };
        let mut candle = make(source.clone());
        super::prewarm_area_emitter(&mut candle, None, 0.0);
        assert!(!candle.is_empty());
        let mut burst = make(render::model_dragonage::Emitter {
            burst: true,
            ..source
        });
        super::prewarm_area_emitter(&mut burst, None, 0.0);
        assert!(burst.is_empty());
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_installed_gore_volume_has_four_increasing_density_levels() {
        let path = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&path).unwrap();
        let texture = super::gore_texture(&rm).expect("decode the installed gore volume");
        assert_eq!((texture.width, texture.height), (512, 512));
        let stained: [usize; 4] = std::array::from_fn(|layer| {
            texture.rgba.chunks_exact(4).filter(|pixel| pixel[layer] > 127).count()
        });
        assert!(stained.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(gore_material(-1.0, 0).alpha, 0.0);
        assert_eq!(gore_material(2.0, 0).alpha, 1.0);
    }

    /// Pass 324: an emitter on a creature's hook takes the square of the hook's scale (the owner's scale
    /// factor is applied twice by the quad builder, `FUN_00550860`); a hook with no scale, and none, leave it.
    #[test]
    fn a_hook_with_a_model_scale_shrinks_its_emitters_quads_by_the_square() {
        let dwarf = glam::Mat4::from_scale(Vec3::splat(0.73))
            * glam::Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0));
        assert!((particle_size_scale(dwarf) - 0.5329).abs() < 1e-3);
        assert!((particle_size_scale(glam::Mat4::from_translation(Vec3::X)) - 1.0).abs() < 1e-6);
        assert_eq!(particle_size_scale(glam::Mat4::ZERO), 1.0);
    }

    /// Pass 292: the decal's colour is the record's tint times the effect's user colour (the row's `Tint`), as
    /// `FUN_004f8f50` fills `mml_vRMPSettings`; a row with no tint (white) leaves the record's tint alone.
    #[test]
    fn a_decals_tint_is_the_records_times_the_effects_user_colour() {
        assert_eq!(
            decal_tint([0.7, 0.7, 0.75, 1.0], [1.0; 4]),
            [0.7, 0.7, 0.75, 1.0]
        );
        let t = decal_tint([1.0, 0.5, 1.0, 0.9], [0.8, 0.3, 0.1, 1.0]);
        assert!(
            (t[0] - 0.8).abs() < 1e-6 && (t[1] - 0.15).abs() < 1e-6 && (t[2] - 0.1).abs() < 1e-6
        );
        assert_eq!(t[3], 0.9);
    }

    /// Pass 265: a light whose model sets field 6340 takes the effect's tint, as the exe's `FUN_0053cd90` has it
    /// (the flaming weapon's (2, 2, 2) lights are the row's orange); another light keeps its colour.
    #[test]
    fn an_effects_light_takes_the_rows_tint_when_its_model_says_so() {
        let tint = [0.8, 0.3, 0.1, 1.0];
        assert_eq!(
            light_colour(Vec3::splat(2.0), tint, true),
            Vec3::new(1.6, 0.6, 0.2)
        );
        assert_eq!(
            light_colour(Vec3::splat(2.0), tint, false),
            Vec3::splat(2.0)
        );
    }

    #[test]
    fn effect_light_flicker_is_smooth_bounded_and_reproducible() {
        let light = render::model_dragonage::PointLight {
            color: [2.0; 3],
            radius: 2.0,
            is_static: false,
            affect_domain: 1,
            color_alpha: 1.0,
            intensity_variation: 0.143,
            intensity_period: 0.053,
            intensity_period_delta: 0.0056,
            owner_colour: true,
            group_id: -1,
            restricted: false,
            priority: 0,
        };
        let mut a = viewer::scene::LightFlicker::new(12345);
        let mut b = viewer::scene::LightFlicker::new(12345);
        assert_eq!(a.update(0.0, (&light).into()), 1.0);
        let one = a.update(0.025, (&light).into());
        b.update(0.010, (&light).into());
        let split = b.update(0.015, (&light).into());
        assert!((one - split).abs() < 1e-6);
        assert_ne!(one, 1.0);
        for _ in 0..500 {
            let value = a.update(0.016, (&light).into());
            assert!(
                (1.0 - light.intensity_variation..=1.0 + light.intensity_variation)
                    .contains(&value)
            );
        }
        let mut steady = light.clone();
        steady.intensity_variation = 0.0;
        assert_eq!(a.update(0.016, (&steady).into()), 1.0);
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn flaming_weapon_tint_and_steady_light_curves_match_installed_data() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let gda = aurora::filetype::from_extension("gda").unwrap();
        let rows = dragonage::vfx::parse_visual_effects(&rm.get("vfx_base", gda).unwrap()).unwrap();
        let tint = dragonage::vfx::find_effect(&rows, 1067)
            .unwrap()
            .tint
            .unwrap();
        assert_eq!(tint, [204.0 / 255.0, 76.0 / 255.0, 25.0 / 255.0, 1.0]);
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model = parse_effect_model(&rm, &rm.get("fxa_fire_swrd_c", mmh).unwrap()).unwrap();
        // The actual authored light nodes are attached under the weapon crust hook. Moving
        // that hook moves each source by the same amount, including non-character Light_l.
        for (path, hook, node) in emitter_paths(&model.roots) {
            let Some(light) = &node.light else { continue };
            let hook = hook.expect("weapon light must have a crust hook");
            assert_eq!(path[hook].part, Some(1));
            assert_eq!(light.radius, 2.0);
            let local = path_product(&path[hook..], None, 0.0);
            let displacement = Vec3::new(3.0, -2.0, 1.0);
            let a = local.transform_point3(Vec3::ZERO);
            let b =
                (glam::Mat4::from_translation(displacement) * local).transform_point3(Vec3::ZERO);
            assert!((b - a - displacement).length() < 1e-5);
        }
        let mut lights = emitter_paths(&model.roots)
            .into_iter()
            .filter_map(|(_, _, node)| {
                node.light
                    .as_ref()
                    .map(|light| (node.name.to_ascii_lowercase(), light))
            })
            .collect::<Vec<_>>();
        lights.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            lights
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            ["light_c", "light_l"]
        );
        for (name, light) in lights {
            assert!(light.owner_colour);
            assert_eq!(light.color, [2.0; 3]);
            assert!((light.intensity_variation - 0.143).abs() < 1e-3);
            for phase in ["dura", "cess"] {
                let curves = phase_curves(&rm, "fxa_fire_swrd_c", phase);
                let curve = curves
                    .iter()
                    .find(|(node, c)| node == &name && c.field == EmitterField::LightColor)
                    .unwrap();
                assert!(!curve.1.keys.is_empty());
                eprintln!("{name} {phase}: {:?}", curve.1.keys);
                if phase == "cess" {
                    assert_eq!(curve.1.keys[0].1, [2.0, 2.0, 2.0, 1.0]);
                    assert_eq!(curve.1.keys.last().unwrap().1, [0.0, 0.0, 0.0, 1.0]);
                    assert!(curve.1.keys[1].0 < 0.07);
                }
                for (_, value) in &curve.1.keys {
                    if phase == "cess" {
                        continue;
                    }
                    assert_eq!(*value, [2.0, 2.0, 2.0, 1.0]);
                    let actual = light_colour(
                        Vec3::new(value[0], value[1], value[2]),
                        tint,
                        light.owner_colour,
                    );
                    assert!((actual - Vec3::new(1.6, 152.0 / 255.0, 50.0 / 255.0)).length() < 1e-6);
                }
            }
        }
    }

    #[test]
    fn a_curve_interpolates_between_its_keys_and_holds_outside_them() {
        let curve = Curve {
            field: EmitterField::BirthRate,
            keys: vec![
                (0.0, [0.0; 4]),
                (0.5, [10.0, 0.0, 0.0, 0.0]),
                (1.0, [30.0, 0.0, 0.0, 0.0]),
            ],
        };
        assert_eq!(curve.at(-1.0), 0.0);
        assert!((curve.at(0.25) - 5.0).abs() < 1e-5);
        assert!((curve.at(0.75) - 20.0).abs() < 1e-5);
        assert_eq!(curve.at(2.0), 30.0);
    }

    /// The fire crust's impact `.ani` drives its emitters' birth rates (the model's own are 0):
    /// `embers_11_15_birthrate` is 0 until two thirds of the 0.5 s impact, then 25 at its end.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_fire_crust_impact_animates_its_emitters_birth_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let curves = phase_curves(&rm, "fxa_fire_crust_c", "impa");
        let embers = curves
            .iter()
            .find(|(node, c)| node == "embers_11_15" && c.field == EmitterField::BirthRate)
            .map(|(_, c)| c)
            .expect("the impact animates the embers' birth rate");
        assert!(embers.at(0.0).abs() < 1e-5);
        assert!(embers.at(0.25).abs() < 1e-3);
        assert!((embers.at(0.5) - 25.0).abs() < 1e-3);
        assert!(phase_curves(&rm, "fxa_fire_crust_c", "nothing").is_empty());
    }

    /// Pass 216: run every emitter of the fire crust over its impact (0.5 s) and duration (1 s)
    /// phases with its hook fixed, birth rates from the `.ani` curves, and measure how far the
    /// particles get from their emitters. The embers' first particle was 7 m away before the
    /// movement spread was read as degrees (it had been a velocity in m/s); now every particle of
    /// the crust stays within what its speed and life allow (the embers about 0.9 m, the rest well under
    /// half a metre).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_fire_crust_particles_stay_near_their_hooks_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model = render::model_dragonage::ModelData::parse(
            &rm.get("fxa_fire_crust_c", mmh).expect("the crust model"),
            None,
        )
        .expect("parse");
        let mut worst = ("", 0.0f32);
        let mut over = Vec::new();
        let mut born = 0;
        for (phase, length) in [("impa", 0.5f32), ("dura", 1.0)] {
            let curves = phase_curves(&rm, "fxa_fire_crust_c", phase);
            for (world, _hook, node) in hooked_nodes(&model.roots) {
                let Some(params) = &node.emitter else {
                    continue;
                };
                // The smoke drifts away over its 1.5 s to 2.5 s life: it is not a body effect
                if node.name == "Smoke" {
                    continue;
                }
                let mine: Vec<Curve> = curves
                    .iter()
                    .filter(|(n, _)| *n == node.name.to_ascii_lowercase())
                    .map(|(_, c)| c.clone())
                    .collect();
                let mut emitter = viewer::particles::Emitter::new(
                    params.clone(),
                    world,
                    0,
                    viewer::particles::ParticleBlend::Additive,
                    7,
                );
                let origin = world.transform_point3(Vec3::ZERO);
                let mut t = 0.0;
                while t < length + 1.0 {
                    for c in &mine {
                        c.apply(&mut emitter.params, t.min(length));
                    }
                    emitter.birthing = t < length;
                    emitter.update(1.0 / 60.0, world);
                    for p in emitter.positions() {
                        born += 1;
                        let d = (p - origin).length();
                        if d > worst.1 {
                            worst = (node.name.as_str(), d);
                        }
                        // The most the emitter's own numbers allow: the fastest speed for the
                        // longest life, plus the world acceleration over that life
                        let (speed, life) = (
                            params.initial_speed + params.initial_speed_range,
                            params.life + params.life_range,
                        );
                        let lift = params.world_acceleration[2].abs() * life * life * 0.5;
                        if d > (speed * life + lift) * 1.1 + 0.05 {
                            over.push((node.name.clone(), d));
                        }
                    }
                    t += 1.0 / 60.0;
                }
            }
        }
        eprintln!("fire crust: {born} particle samples, farthest {worst:?}");
        assert!(born > 100, "{born}");
        assert!(
            over.is_empty(),
            "farther than the emitter's speed and life allow: {over:?}"
        );
        // The rings and the flame stay on the body; the embers fly about a metre
        assert!(worst.1 < 1.0, "{worst:?}");
    }

    /// Pass 231: the stun crust's stars are the emitter `NewEmitter_4`, 0.3 m out from its node
    /// `dazz_spin` (bind 0.45 m out from the hook), and the duration `.ani` turns that node about its
    /// X axis. Over the phase the star must stay 0.3 m from the node's centre and move; with no
    /// animation it stays put. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_stun_stars_turn_on_their_spin_node_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model = render::model_dragonage::ModelData::parse(
            &rm.get("fxa_stun_crust_c", mmh).expect("the stun crust"),
            None,
        )
        .expect("parses");
        let anim = phase_animation(&rm, "fxa_stun_crust_c", "dura").expect("the duration animates");
        let (path, hook, _) = emitter_paths(&model.roots)
            .into_iter()
            .find(|(_, _, node)| node.name == "NewEmitter_4")
            .expect("the star emitter");
        let chain = &path[hook.expect("the stars hang from a hook")..];
        let star = |t: f32| path_product(chain, Some(&anim), t).transform_point3(Vec3::ZERO);

        let still = path_product(chain, None, 0.0).transform_point3(Vec3::ZERO);
        assert!(
            (still - Vec3::new(0.45, 0.0, 0.3)).length() < 1e-4,
            "{still:?}"
        );
        let mut moved = 0.0f32;
        let mut previous = star(0.0);
        for step in 1..=60 {
            let p = star(step as f32 * 0.1);
            // The node's centre is at 0.45 m from the hook, and the star is 0.3 m from it
            assert!(
                ((p - Vec3::new(0.45, 0.0, 0.0)).length() - 0.3).abs() < 0.02,
                "{p:?}"
            );
            moved += (p - previous).length();
            previous = p;
        }
        assert!(moved > 1.0, "the star travels {moved} m over the phase");
    }

    /// An animation with one track on `bone`: a position channel (and a rotation when given) with
    /// two keys over a second.
    fn anim_with(
        bone: &str,
        positions: [[f32; 3]; 2],
        rotations: Option<[[f32; 4]; 2]>,
    ) -> AnimData {
        AnimData {
            additive: false,
            ignore_scale: false,
            name: "test".into(),
            duration: 1.0,
            tracks: vec![render::anim_dragonage::Track {
                bone: bone.into(),
                positions: vec![(0.0, positions[0]), (1.0, positions[1])],
                rotations: rotations
                    .map(|r| vec![(0.0, r[0]), (1.0, r[1])])
                    .unwrap_or_default(),
                scales: Vec::new(),
            }],
            skipped: Vec::new(),
            index: Default::default(),
        }
    }

    /// Pass 233: a node channel replaces the node's bind (the engine stores the sampled value in the
    /// node's property, `FUN_00544f30`), a part with no channel keeps its bind, and a node with no
    /// track keeps its whole bind.
    #[test]
    fn a_node_channel_replaces_the_bind_and_a_missing_one_keeps_it() {
        let dummy = PathNode {
            name: "NewDummy_10".into(),
            position: [-1.75, 0.0, 0.0],
            rotation: [
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
            ],
            part: None,
        };
        let other = PathNode {
            name: "Other".into(),
            position: [1.0, 2.0, 3.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            part: None,
        };
        let anim = anim_with("newdummy_10", [[0.0; 3], [2.25, 0.0, 0.0]], None);
        // The channel's value, not the bind plus it
        let at =
            |n: &PathNode, t: f32| path_transform(n, Some(&anim), t).transform_point3(Vec3::ZERO);
        assert!((at(&dummy, 0.0) - Vec3::ZERO).length() < 1e-5);
        assert!((at(&dummy, 1.0) - Vec3::new(2.25, 0.0, 0.0)).length() < 1e-5);
        assert!((at(&dummy, 0.5) - Vec3::new(1.125, 0.0, 0.0)).length() < 1e-5);
        // The rotation has no channel: it keeps the bind (X turned onto -Z by 90 degrees about Y)
        let turned = path_transform(&dummy, Some(&anim), 0.5).transform_vector3(Vec3::X);
        assert!(
            (turned - Vec3::new(0.0, 0.0, -1.0)).length() < 1e-4,
            "{turned:?}"
        );
        // A node with no track keeps its bind
        assert!((at(&other, 0.5) - Vec3::new(1.0, 2.0, 3.0)).length() < 1e-5);
    }

    /// Pass 233: the heal impact's dummy starts at its hook and rises 2.25 m along the hook's X, the
    /// entropy roots rise from the ground (bind 3 m below it) by 2.79 m, and both read the shared
    /// mesh of the aura. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn effect_nodes_follow_their_channels_and_shared_meshes_load_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let load = |name: &str| {
            parse_effect_model(&rm, &rm.get(name, mmh).expect("model")).expect("parses")
        };
        let place = |model: &ModelData, node: &str, phase_model: &str, phase: &str, t: f32| {
            let anim = phase_animation(&rm, phase_model, phase).expect("animates");
            let (path, hook, _) = emitter_paths(&model.roots)
                .into_iter()
                .find(|(path, _, _)| path.last().is_some_and(|n| n.name == node))
                .expect("the node");
            let chain = &path[hook.unwrap_or(0)..];
            path_product(chain, Some(&anim), t).transform_point3(Vec3::ZERO)
        };

        let heal = load("fxa_heal_impact_c");
        let start = place(&heal, "HI_cloud", "fxa_heal_impact_c", "impa", 0.0);
        let end = place(&heal, "HI_cloud", "fxa_heal_impact_c", "impa", 2.0);
        assert!(start.length() < 1e-4, "{start:?}");
        assert!((end - Vec3::new(2.25, 0.0, 0.0)).length() < 1e-3, "{end:?}");

        let roots = load("fxa_ent_rt_c");
        assert_eq!(roots.meshes.len(), 4, "the four root meshes");
        let ground = place(&roots, "Root_1_0", "fxa_ent_rt_c", "impa", 0.0);
        let risen = place(&roots, "Root_1_0", "fxa_ent_rt_c", "impa", 2.0);
        assert!(ground.z.abs() < 1e-4, "{ground:?}");
        assert!((risen.z - 2.79).abs() < 1e-3, "{risen:?}");

        let aura = load("fxa_aura_p");
        assert_eq!(
            aura.meshes.len(),
            2,
            "the aura's two rings come from fx_l_plane"
        );
        assert_eq!(aura.meshes[0].material_name, "fx_aura_circle");
    }

    /// The lightning flare has stale sheet dimensions, while the bolt's fire trail really
    /// uses a contact sheet. Both must follow their material's shader, not just the MMH fields.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn lightning_flare_uses_the_whole_texture_and_contact_sheets_stay_tiled() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        for (model_name, node_name, expected) in [
            ("fxa_lit_imp_c", "limpC_flare", (1, 1)),
            ("fxa_arc_bolt_p", "FireTrail", (4, 4)),
        ] {
            let model = super::parse_effect_model(&rm, &rm.get(model_name, mmh).unwrap()).unwrap();
            let mut emitter = super::emitter_paths(&model.roots)
                .into_iter()
                .find_map(|(_, _, node)| {
                    node.name
                        .eq_ignore_ascii_case(node_name)
                        .then(|| node.emitter.clone())
                        .flatten()
                })
                .expect("the authored emitter");
            assert_eq!((emitter.flipbook_rows, emitter.flipbook_columns), (4, 4));
            viewer::assets::configure_emitter_uv(&rm, &mut emitter);
            assert_eq!((emitter.flipbook_rows, emitter.flipbook_columns), expected);
        }
    }

    /// Print the node tree of the model in env `DAO_VFX_MODEL` (default the heal impact): names,
    /// local positions, rotations, kinds, and what hangs on each node. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dump_the_node_tree_of_a_model_on_real_data() {
        fn show(node: &ModelNode, depth: usize) {
            eprintln!(
                "{}{} {:?} pos {:.3?} rot {:.3?}{}{}{}",
                "  ".repeat(depth),
                node.name,
                node.kind,
                node.position,
                node.rotation,
                if node.emitter.is_some() {
                    " EMITTER"
                } else {
                    ""
                },
                if node.light.is_some() { " LIGHT" } else { "" },
                node.mesh.map_or(String::new(), |m| format!(" MESH {m}")),
            );
            if let (Some(e), Ok(_)) = (&node.emitter, std::env::var("DAO_VFX_EMITTER")) {
                eprintln!("{}  {e:?}", "  ".repeat(depth));
            }
            for c in &node.children {
                show(c, depth + 1);
            }
        }
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let name = std::env::var("DAO_VFX_MODEL").unwrap_or("fxa_heal_impact_c".into());
        let model = super::parse_effect_model(&rm, &rm.get(&name, mmh).unwrap()).expect("parses");
        eprintln!("{} meshes", model.meshes.len());
        for root in &model.roots {
            show(root, 0);
        }
    }

    #[test]
    fn arrow_follows_the_draw_then_detaches_at_the_interpolated_release() {
        use super::{Arrow, Vec3};
        let mut arrow = Arrow::new(3., 0.5, 1.);
        let nock = Vec3::Z * 1.5;
        let target = nock + Vec3::Y * 10.;
        let grip = nock + Vec3::Y * 0.6 - Vec3::Z * 0.07;
        let hands = Some((nock, grip));
        assert!(arrow.transform(0.4, 1., hands, Vec3::ZERO, target).is_none());
        let draw = arrow.transform(0.9, 1., hands, Vec3::ZERO, target).unwrap();
        assert_eq!(draw.w_axis.truncate(), nock);
        assert!(draw.y_axis.truncate().abs_diff_eq(Vec3::Y, 1e-5));
        let next = Some((nock + Vec3::Y * 0.2, grip));
        arrow.transform(1.1, 1., next, Vec3::ZERO, target).unwrap();
        let flying = arrow.transform(1.5, 1., None, Vec3::ZERO, target).unwrap();
        assert!(flying.w_axis.truncate().abs_diff_eq(nock + Vec3::Y * 5.05, 1e-5));
    }

    /// Pass 739: the arrow a bow shot flies (`W_ARR_LA01a_0`, the `PRJ_base` Arrow row) is an arrow-sized mesh. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_arrow_projectile_mesh_is_arrow_sized() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model =
            super::parse_effect_model(&rm, &rm.get("W_ARR_LA01a_0", mmh).unwrap()).expect("parses");
        for m in &model.meshes {
            let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
            for p in &m.vertices.positions {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
            eprintln!(
                "{}: {} verts, {lo:?} to {hi:?}",
                m.material_name,
                m.vertices.positions.len()
            );
        }
        fn show(n: &super::ModelNode, d: usize) {
            eprintln!(
                "{}{} pos {:?} rot {:?}",
                "  ".repeat(d),
                n.name,
                n.position,
                n.rotation
            );
            for c in &n.children {
                show(c, d + 1);
            }
        }
        for r in &model.roots {
            show(r, 0);
        }
    }

    /// Pass 233 census of the meshes inside effect models: per model, the mesh nodes and their
    /// materials, and how many models also carry emitters. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn census_of_the_meshes_in_effect_models_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let (mut models, mut with_mesh, mut mesh_and_emitter) = (0, 0, 0);
        let mut materials = std::collections::BTreeMap::<String, u32>::new();
        for (name, ty) in &names {
            if *ty != mmh || !name.starts_with("fx") {
                continue;
            }
            let Ok(bytes) = rm.get(name, mmh) else {
                continue;
            };
            let Ok(model) = super::parse_effect_model(&rm, &bytes) else {
                continue;
            };
            models += 1;
            if model.meshes.is_empty() {
                continue;
            }
            with_mesh += 1;
            if super::count_emitters(&model.roots) > 0 {
                mesh_and_emitter += 1;
            }
            for m in &model.meshes {
                *materials.entry(m.material_name.clone()).or_default() += 1;
            }
            if with_mesh <= 40 {
                eprintln!(
                    "{name}: {} meshes ({} verts), emitters {}, lights {}",
                    model.meshes.len(),
                    model
                        .meshes
                        .iter()
                        .map(|m| m.vertices.positions.len())
                        .sum::<usize>(),
                    super::count_emitters(&model.roots),
                    super::count_lights(&model.roots)
                );
            }
        }
        eprintln!("{models} effect models, {with_mesh} with meshes, {mesh_and_emitter} also emit");
        for (m, c) in materials.iter().take(60) {
            eprintln!("  material {m} x{c}");
        }
    }

    /// Pass 646: every controller of the phases of the model in env `DAO_VFX_MODEL` (default the small
    /// blood pool), by name, with its keys, read or not. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dump_the_controllers_of_a_model_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let ani = aurora::filetype::from_extension("ani").unwrap();
        let model = std::env::var("DAO_VFX_MODEL").unwrap_or("fxa_bl_pool_s_p".into());
        for phase in ["impa", "dura", "cess"] {
            let Ok(bytes) = rm.get(&format!("{model}.{phase}"), ani) else {
                continue;
            };
            let gff = aurora::gff4::Gff4::parse(bytes).unwrap();
            let length = gff
                .top_level()
                .get_f32(super::F_ANI_LENGTH_ANI)
                .ok()
                .flatten();
            eprintln!("{phase}: length {length:?}");
            let Ok(Some(controllers)) = gff.top_level().get_struct_list(super::F_ANI_CONTROLLERS)
            else {
                continue;
            };
            for c in controllers.into_iter().flatten() {
                let name = c
                    .get_string(super::F_ANI_NAME)
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                let keys = c
                    .get_generic(super::F_ANI_KEYS)
                    .ok()
                    .flatten()
                    .and_then(|h| h.get_struct(0).ok().flatten())
                    .and_then(|k| k.get_struct_list(super::F_ANI_KEYS).ok().flatten())
                    .map(|list| {
                        list.into_iter()
                            .flatten()
                            .map(|k| {
                                (
                                    k.get_uint(super::F_ANI_KEY_TIME).ok().flatten(),
                                    super::F_ANI_KEY_VALUES.map(|l| k.get_f32(l).ok().flatten()),
                                )
                            })
                            .collect::<Vec<_>>()
                    });
                eprintln!("  {name}: {keys:?}");
            }
        }
    }

    /// Pass 649: every string parameter of every `.evt` clip of the install that names a shake, rumble, quake or
    /// screen effect (the screen-shake rows' possible senders). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn census_of_the_evt_strings_that_name_a_shake_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let evt = aurora::filetype::from_extension("evt").unwrap();
        let (mut clips, mut events, mut hits) = (0, 0, 0);
        for (name, ty) in &names {
            if *ty != evt {
                continue;
            }
            let Ok(bytes) = rm.get(name, evt) else {
                continue;
            };
            let Ok(gff) = aurora::gff4::Gff4::parse(bytes) else {
                continue;
            };
            let Ok(Some(list)) = gff.top_level().get_struct_list(4020) else {
                continue;
            };
            clips += 1;
            for event in list.into_iter().flatten() {
                events += 1;
                let text = event.get_string(4019).ok().flatten().unwrap_or_default();
                let lower = text.to_ascii_lowercase();
                if ["shake", "rumble", "quake", "screen"]
                    .iter()
                    .any(|w| lower.contains(w))
                {
                    hits += 1;
                    eprintln!(
                        "{name}: id {:?} {text:?}",
                        event.get_sint(4017).ok().flatten()
                    );
                }
            }
        }
        eprintln!("{clips} clips, {events} events, {hits} naming a shake");
    }

    /// Pass 646: the blood pool models are splat emitters (`ContactSheetBlendSplat`), 7, 3 and 1.5 m wide for the
    /// large, medium and small pool (the `NodeEmitSplatParams` width, which confirms the `BloodPool` 3, 2, 1 mapping),
    /// with the dark red of their own colour map.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_blood_pools_are_splat_emitters_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        for (name, width) in [("l", 7.0), ("m", 3.0), ("s", 1.5)] {
            let model = format!("fxa_bl_pool_{name}_p");
            let data = parse_effect_model(&rm, &rm.get(&model, mmh).unwrap()).unwrap();
            let (_, _, node) = emitter_paths(&data.roots).into_iter().next().unwrap();
            let emitter = node.emitter.as_ref().expect("the pool's emitter");
            assert_eq!(emitter.splat, [width, width], "{model}");
            assert_eq!(emitter.splat_colour, [0.4, 0.0, 0.0, 1.0], "{model}");
            assert!(viewer::assets::is_splat_material(&rm, &emitter.material));
        }
        // A flame is not a splat
        let heal = parse_effect_model(&rm, &rm.get("fxa_heal_impact_c", mmh).unwrap()).unwrap();
        assert!(emitter_paths(&heal.roots)
            .iter()
            .filter_map(|(_, _, n)| n.emitter.as_ref())
            .all(|e| e.splat == [0.0; 2]));
    }

    /// Pass 646: the alpha and colour at the centre of each row of the blood pools' contact sheet. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dump_the_blood_sheet_rows_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let t = viewer::assets::decode_texture(&rm, "blood_b").unwrap();
        let px = t.pixels();
        let cell = t.width as usize / 16;
        eprintln!("{}x{}", t.width, t.height);
        for row in 0..16 {
            let (x, y) = (cell / 2, row * cell + cell / 2);
            let at = (y * t.width as usize + x) * 4;
            eprintln!("row {row}: {:?}", &px[at..at + 4]);
        }
    }

    /// Pass 646 census: the controllers of the effect `.ani` files that no [`FIELD_SUFFIXES`] entry
    /// reads, by the part of the name after the last underscore, with the count and one example.
    /// Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn census_of_the_controllers_no_suffix_reads_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let ani = aurora::filetype::from_extension("ani").unwrap();
        let mut unread = std::collections::BTreeMap::<String, (u32, String)>::new();
        for (name, ty) in &names {
            if *ty != ani || !name.starts_with("fx") {
                continue;
            }
            let Ok(bytes) = rm.get(name, ani) else {
                continue;
            };
            let Ok(gff) = aurora::gff4::Gff4::parse(bytes) else {
                continue;
            };
            let Ok(Some(controllers)) = gff.top_level().get_struct_list(super::F_ANI_CONTROLLERS)
            else {
                continue;
            };
            for controller in controllers.into_iter().flatten() {
                let Ok(Some(c)) = controller.get_string(super::F_ANI_NAME) else {
                    continue;
                };
                let c = c.to_ascii_lowercase();
                if super::FIELD_SUFFIXES.iter().any(|(s, _)| c.ends_with(s)) {
                    continue;
                }
                let kind = c.rsplit('_').next().unwrap_or(&c).to_string();
                let entry = unread.entry(kind).or_insert((0, format!("{name}: {c}")));
                entry.0 += 1;
            }
        }
        for (kind, (count, example)) in &unread {
            eprintln!("{kind}: {count} (e.g. {example})");
        }
    }

    /// Pass 233 census of the material alpha and the light controllers: per field, the count and
    /// examples with the model's content (emitters, meshes, lights). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn census_of_the_alpha_and_light_controllers_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let ani = aurora::filetype::from_extension("ani").unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let mut seen = std::collections::BTreeMap::<String, u32>::new();
        for (name, ty) in &names {
            if *ty != ani || !name.starts_with("fx") {
                continue;
            }
            let Some((model, phase)) = name.rsplit_once('.') else {
                continue;
            };
            let Some(data) = rm
                .get(model, mmh)
                .ok()
                .and_then(|b| render::model_dragonage::ModelData::parse(&b, None).ok())
            else {
                continue;
            };
            for (node, curve) in phase_curves(&rm, model, phase) {
                let kind = match curve.field {
                    EmitterField::MaterialAlpha => "alpha",
                    EmitterField::LightColor => "light colour",
                    EmitterField::LightRadius => "light radius",
                    _ => continue,
                };
                let count = seen.entry(kind.to_string()).or_default();
                *count += 1;
                if *count <= 14 {
                    let first = curve.keys.first().unwrap();
                    let last = curve.keys.last().unwrap();
                    eprintln!(
                        "{kind}: {name} node {node}: {:.2?} -> {:.2?} over {:.2} s (model emitters {}, meshes {}, lights {})",
                        first.1,
                        last.1,
                        last.0,
                        super::count_emitters(&data.roots),
                        data.meshes.len(),
                        super::count_lights(&data.roots)
                    );
                }
            }
        }
        eprintln!("{seen:?}");
    }

    /// Pass 233 census: how the node channels of the effect `.ani` files relate to the bind of the
    /// node they move. A channel whose first key equals the node's bind is an absolute pose (the
    /// creature path's replace); one whose first key is the identity or zero is a delta. Prints the
    /// counts. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn census_of_the_node_channels_against_the_bind_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let ani = aurora::filetype::from_extension("ani").unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        // (kind, absolute, delta, other)
        let mut counts = std::collections::BTreeMap::<&str, [u32; 4]>::new();
        let mut shown = 0;
        for (name, ty) in &names {
            if *ty != ani || !name.starts_with("fx") {
                continue;
            }
            let Some((model, phase)) = name.rsplit_once('.') else {
                continue;
            };
            let Some(data) = rm
                .get(model, mmh)
                .ok()
                .and_then(|b| render::model_dragonage::ModelData::parse(&b, None).ok())
            else {
                continue;
            };
            let Some(anim) = phase_animation(&rm, model, phase) else {
                continue;
            };
            for (path, _, _) in emitter_paths(&data.roots) {
                for n in &path {
                    let Some(c) = anim.sample_channels(&n.name, 0.0) else {
                        continue;
                    };
                    if let Some(r) = c.rotation {
                        let q = r;
                        let dot_bind: f32 = q.iter().zip(n.rotation).map(|(a, b)| a * b).sum();
                        let dot_id = q[3].abs();
                        let kind = if dot_bind.abs() > 0.999 && dot_id < 0.999 {
                            0
                        } else if dot_id > 0.999 && dot_bind.abs() < 0.999 {
                            1
                        } else if dot_id > 0.999 {
                            3
                        } else {
                            2
                        };
                        counts.entry("rotation").or_default()[kind] += 1;
                    }
                    if let Some(p) = c.position {
                        let bind = Vec3::from(n.position);
                        let p = Vec3::from(p);
                        let kind = if (p - bind).length() < 1e-3 && bind.length() > 1e-3 {
                            0
                        } else if p.length() < 1e-3 && bind.length() > 1e-3 {
                            1
                        } else if bind.length() <= 1e-3 {
                            3
                        } else {
                            2
                        };
                        counts.entry("translation").or_default()[kind] += 1;
                        if kind == 2 && shown < 12 {
                            shown += 1;
                            eprintln!("{name}: {} bind {bind:?} key0 {p:?}", n.name);
                        }
                    }
                }
            }
        }
        for (kind, c) in &counts {
            eprintln!(
                "{kind}: key0 == bind {} / key0 == identity {} / other {} / bind is identity (undecided) {}",
                c[0], c[1], c[2], c[3]
            );
        }
    }

    fn node(name: &str, position: [f32; 3], children: Vec<ModelNode>) -> ModelNode {
        ModelNode {
            name: name.into(),
            kind: NodeKind::Node,
            position,
            rotation: [0.0, 0.0, 0.0, 1.0],
            bone: None,
            crust_part: None,
            mesh: None,
            light: None,
            emitter: None,
            probe: None,
            trail: None,
            sound_material: 0,
            children,
        }
    }

    #[test]
    fn a_worn_items_visual_puts_its_decal_on_its_weapon_not_on_the_wearer() {
        assert_eq!(
            decal_target(true, false, None),
            Some(None),
            "an ice crust's decal is on the body"
        );
        assert_eq!(
            decal_target(true, true, Some(0)),
            Some(Some(0)),
            "a worn staff's is on the staff"
        );
        assert_eq!(
            decal_target(true, true, None),
            None,
            "a worn visual of no weapon has none"
        );
        assert_eq!(decal_target(false, false, None), None);
    }

    #[test]
    fn crust_hooks_are_named_by_their_number() {
        assert!(is_crust_hook("CrustHook1"));
        assert!(is_crust_hook("crusthook18"));
        assert!(!is_crust_hook("CrustHook"));
        assert!(!is_crust_hook("Crust"));
        assert!(!is_crust_hook("GOB"));
        assert!(!is_crust_hook("Fire_RUpArm"));
    }

    #[test]
    fn an_emitter_under_a_crust_hook_is_placed_from_the_hook() {
        let roots = vec![node(
            "GOB",
            [0.0; 3],
            vec![
                node(
                    "CrustHook7",
                    [1.0, 0.0, 0.0],
                    vec![node("Fire_RUpArm", [0.0, 2.0, 0.0], vec![])],
                ),
                node("Other", [0.0, 0.0, 5.0], vec![]),
            ],
        )];
        let nodes = hooked_nodes(&roots);
        let (world, hook, _) = nodes
            .iter()
            .find(|(_, _, n)| n.name == "Fire_RUpArm")
            .expect("the emitter is listed");
        let (name, at) = hook.expect("the emitter hangs from the hook");
        assert_eq!(name, "CrustHook7");
        // The hook is at x = 1, the emitter 2 m up from it: relative to the hook it is at (0, 2, 0)
        let local = at.inverse() * *world;
        assert!((local.transform_point3(Vec3::ZERO) - Vec3::Y * 2.0).length() < 1e-5);
        let (_, other_hook, _) = nodes
            .iter()
            .find(|(_, _, n)| n.name == "Other")
            .expect("the other node is listed");
        assert!(other_hook.is_none());
    }

    /// Pass 291: the cast hooks (`CrustHook2`, `CrustHook3`: body parts "Right Cast" and "Left Cast" of `crusts.gda`)
    /// are in the gloves' models under no bone, so their node is the hand in the bind pose (arms out, 0.5 m to the
    /// side). The ice sword's emitters are on `CrustHook3`: they must follow the hand bone instead.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_cast_hooks_of_the_gloves_hang_from_no_bone_and_the_wrist_bones_exist_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let gloves = viewer::assets::load_skeleton(&rm, "hm_glv_masc")
            .expect("the gloves load")
            .expect("the gloves have bones");
        let hook = crate::creature_model::attach_point(&gloves, "CrustHook3")
            .expect("hook 3 is on the gloves");
        assert!(hook.bone.is_none(), "the glove's hook 3 hangs from no bone");
        let armour = viewer::assets::load_skeleton(&rm, "hm_arm_hvya_0")
            .expect("the armour loads")
            .expect("the armour has bones");
        for hand in ["LeftWrist", "RightWrist"] {
            assert!(
                armour
                    .nodes
                    .iter()
                    .any(|n| n.name == hand && n.bone.is_some()),
                "{hand} is a bone of the armour"
            );
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn arcane_bolt_projectile_retains_authored_impact_bursts() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&game).unwrap();
        let mut visual = super::VfxPlay::default();
        visual.start_flight(
            &rm,
            "fxa_arc_bolt_p",
            nwscript::ObjectId(10),
            nwscript::ObjectId(10),
            10.0,
            0.0,
            None,
        );
        let effect = visual.effects.first().expect("installed projectile model");
        let landing = effect.landing_phase.as_ref().expect("authored cessation");
        for name in ["firebase_impact", "glow_impact", "shockwave_impact"] {
            assert!(
                landing
                    .bursts
                    .iter()
                    .any(|(_, node)| node.eq_ignore_ascii_case(name)),
                "missing {name}"
            );
        }
        assert!(effect.phases.front().unwrap().bursts.is_empty());
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn cutscene_model_tracks_use_authored_phase_and_timing() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&game).unwrap();
        let cue = crate::cutscene_play::CutsceneModelCue {
            owner: 1,
            actor: 1,
            track: Some(2),
            target: Some(nwscript::ObjectId(42)),
            model: "fxm_mercury_c",
            animation: Some("fxm_mercury_c.impa__1"),
            clip_time: 0.0,
            speed: 0.0724635,
            remaining: Some(2.3),
            position: [1.0, 2.0, 3.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
            scale: 1.0,
        };
        let mut visual = super::VfxPlay::default();
        visual.cutscene_models(&rm, std::slice::from_ref(&cue));
        assert_eq!(visual.effects.len(), 1);
        let effect = &visual.effects[0];
        assert_eq!(effect.attach, nwscript::ObjectId(42), "the cut's target owns crust hooks");
        let phase = effect.phases.front().unwrap();
        assert!(
            phase.anim.is_some(),
            "the installed impact animation was found"
        );
        assert!((phase.clip_time(2.3) - 1.0 / 6.0).abs() < 0.0001);
        let id = effect.id;
        visual.cutscene_models(&rm, std::slice::from_ref(&cue));
        assert_eq!(visual.effects.len(), 1);
        assert_eq!(visual.effects[0].id, id);
        let replacement = crate::cutscene_play::CutsceneModelCue { owner: 2, ..cue };
        visual.cutscene_models(&rm, std::slice::from_ref(&replacement));
        assert!(visual.effects[0].phases.is_empty());
        assert_eq!(visual.effects.len(), 2);
        assert_ne!(visual.effects[1].id, id);
        visual.cutscene_models(&rm, &[]);
        assert!(visual.effects[1].phases.is_empty());
    }

    #[test]
    fn permanent_script_visual_keeps_its_duration_phase() {
        let rm = std::sync::Arc::new(aurora::resman::ResMan::new(aurora::hash::HashAlgo::Djb2));
        let mut world = dragonage::world::World::new(rm.clone());
        let target = world.create_fake_pc();
        let mut visual = super::VfxPlay::default();
        let request = dragonage::effects_visual::VisualRequest {
            target, vfx: 1117, duration: 0.0, duration_type: 3, worn: false,
        };
        visual.script_visuals(&world, &rm, vec![request]);
        assert!(matches!(visual.requests.as_slice(), [super::Request::Visual { duration, .. }] if *duration == super::WORN_VISUAL_SECONDS));
        visual.requests.clear();
        visual.script_visuals(&world, &rm, vec![dragonage::effects_visual::VisualRequest { duration_type: 2, duration: 3.0, ..request }]);
        assert!(matches!(visual.requests.as_slice(), [super::Request::Visual { duration, .. }] if *duration == 3.0));
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn script_requested_wisp_crust_follows_actor_activity() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&game).unwrap();
        let rm = std::sync::Arc::new(rm);
        let mut world = dragonage::world::World::new(rm.clone());
        world.set_resource_names(&names);
        let actor = world.create_fake_pc();
        world.object_mut(actor).unwrap().resref = "bhm600cr_wispwraith".into();
        let request = dragonage::effects_visual::VisualRequest {
            target: actor,
            vfx: 3006,
            duration: 0.0,
            duration_type: 5,
            worn: false,
        };
        let mut visual = super::VfxPlay::default();
        let other_row = dragonage::effects_visual::VisualRequest {
            vfx: 3007,
            ..request
        };
        visual.script_visuals(&world, &rm, vec![other_row]);
        assert!(
            !visual.appearance_requests.contains_key(&actor),
            "only the authored appearance row persists"
        );
        assert_eq!(
            visual.requests.len(),
            1,
            "other visual keeps its normal request"
        );
        visual.requests.clear();
        visual.script_visuals(&world, &rm, vec![request]);
        assert_eq!(visual.effects.len(), 1);
        assert_eq!(visual.effects[0].row, 3006);
        let first = visual.effects[0].id;
        visual.script_visuals(&world, &rm, vec![request]);
        assert_eq!(visual.effects.len(), 1, "repeat request does not duplicate");
        let scene = viewer::scene::Scene::new(Vec::new(), Vec::new());
        visual.rebuild_area_scene(&scene);
        assert_eq!(
            visual.effects[0].id, first,
            "same-area scene rebuild keeps running effects"
        );
        assert_eq!(visual.appearance_requests[&actor].2, Some(first));
        world.object_mut(actor).unwrap().active = false;
        visual.script_visuals(&world, &rm, vec![]);
        assert!(visual.effects[0].phases.is_empty());
        assert_eq!(visual.appearance_requests[&actor].2, None);
        visual.rebuild_area_scene(&scene);
        assert_eq!(
            visual.appearance_requests[&actor].2, None,
            "inactive appearance requests survive a rebuild"
        );
        world.object_mut(actor).unwrap().active = true;
        visual.script_visuals(&world, &rm, vec![]);
        assert_ne!(visual.appearance_requests[&actor].2, Some(first));
        assert_eq!(visual.effects.last().unwrap().row, 3006);
        assert!(world.kill_creature(actor, actor));
        visual.script_visuals(&world, &rm, vec![]);
        assert!(!visual.appearance_requests.contains_key(&actor));
        let death = visual.effects.last().unwrap();
        assert_eq!(death.phases.len(), 1, "only cessation remains");
        let cessation = death.phases.front().unwrap();
        assert!(cessation.birth);
        assert!(cessation
            .bursts
            .iter()
            .any(|(_, name)| name.eq_ignore_ascii_case("expiration")));
        visual.script_visuals(&world, &rm, vec![]);
        assert!(
            !visual.appearance_requests.contains_key(&actor),
            "corpse does not restart the glow"
        );
    }

    /// The real crust's hooks bind to the armour's skeleton: `CrustHook7` hangs from the right
    /// clavicle (`RightCollar`), `CrustHook8` from the right upper arm (`RightShoulder`), and the
    /// crust's own hooks are the names the skeleton has.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_crust_hooks_hang_from_the_body_part_bones_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let skeleton = viewer::assets::load_skeleton(&rm, "hm_arm_hvya_0")
            .expect("the armour loads")
            .expect("the armour has bones");
        let bone_name = |hook: &str| {
            let point = crate::creature_model::attach_point(&skeleton, hook)
                .unwrap_or_else(|| panic!("{hook} is on the armour"));
            let bone = point.bone.expect("the hook hangs from a bone");
            let index = skeleton
                .nodes
                .iter()
                .position(|n| n.bone == Some(bone))
                .expect("the bone has a node");
            skeleton.nodes[index].name.clone()
        };
        assert_eq!(bone_name("CrustHook7"), "RightCollar");
        assert_eq!(bone_name("CrustHook8"), "RightShoulder");
        assert_eq!(bone_name("CrustHook11"), "LeftCollar");
        assert_eq!(bone_name("CrustHook12"), "LeftShoulder");
        assert_eq!(bone_name("CrustHook15"), "RightHip");
        assert_eq!(bone_name("CrustHook18"), "LeftHip");
        // The crust's hooks: one of them is named in the armour (the fire crust's CrustHook8)
        let mmh = rm
            .get(
                "fxa_fire_crust_c",
                aurora::filetype::from_extension("mmh").unwrap(),
            )
            .expect("the fire crust is in the install");
        let crust = render::model_dragonage::ModelData::parse(&mmh, None).expect("parses");
        let hooks: Vec<&str> = hooked_nodes(&crust.roots)
            .iter()
            .filter_map(|(_, _, n)| is_crust_hook(&n.name).then_some(n.name.as_str()))
            .collect();
        assert!(
            hooks.contains(&"CrustHook8"),
            "the crust's hooks: {hooks:?}"
        );
    }

    /// `creature_model::crust_hook_bone` names the bone each hook hangs from on the humanoid armour:
    /// checked on the naked human arm and the dwarf's light armour, which both carry the hooks.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_crust_hook_table_names_the_bones_of_the_humanoid_armour_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        for model in ["hm_arm_nuda_0", "df_arm_lgtd_0"] {
            let skeleton = viewer::assets::load_skeleton(&rm, model)
                .expect("the model loads")
                .expect("the model has bones");
            let mut checked = 0;
            for hook in skeleton.nodes.iter().filter(|n| is_crust_hook(&n.name)) {
                // Root hangs from no bone; every other hook from the bone above it
                let Some(point) = crate::creature_model::attach_point(&skeleton, &hook.name) else {
                    continue;
                };
                let Some(bone) = point.bone else {
                    continue;
                };
                let node = skeleton
                    .nodes
                    .iter()
                    .find(|n| n.bone == Some(bone))
                    .expect("the bone has a node")
                    .name
                    .as_str();
                assert_eq!(
                    crate::creature_model::crust_hook_bone(&hook.name),
                    Some(node),
                    "{model}: {}",
                    hook.name
                );
                checked += 1;
            }
            assert!(checked >= 8, "{model}: {checked} hooks hang from bones");
        }
    }

    /// Pass 275: the census of the player abilities' visuals (`gaps/ability-fx-census.md`). For every spell, talent
    /// and skill of `abi_base`, each slot its row names (the conjure, the two impacts, the projectile) is started
    /// the way the window starts it, and one TSV line per ability is written to `$ABIL_CENSUS_OUT`. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH; writes the census to $ABIL_CENSUS_OUT"]
    fn ability_fx_census_on_real_data() {
        use super::{count_emitters, count_lights, VfxPlay};
        use aurora::gda::Table;
        use dragonage::world::World;
        use nwscript::ObjectId;
        use std::fmt::Write as _;
        use std::sync::Arc;

        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let out = std::env::var("ABIL_CENSUS_OUT").expect("set ABIL_CENSUS_OUT");
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let gda = aurora::filetype::from_extension("gda").expect("gda");
        let abi = Table::from_gda(&rm.get("abi_base", gda).expect("abi_base")).expect("abi_base");
        let prj = Table::from_gda(&rm.get("prj_base", gda).expect("prj_base")).expect("prj_base");
        let rm = Arc::new(rm);
        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        let visuals_table = world.visual_effects();
        let mut vp = VfxPlay::default();
        let target = ObjectId(2);

        // Whether the row starts: its effect is queued with a phase, and the model's emitters, lights and meshes
        let start = |vp: &mut VfxPlay, world: &World, id: i32, cap: Option<f32>| -> String {
            if id == 0 {
                return "-".to_owned();
            }
            vp.effects.clear();
            vp.start_row(world, &rm, id, target, 0.0, cap, 0.0);
            match vp.effects.last() {
                Some(e) if e.row == id && !e.phases.is_empty() => {
                    let m = &e.phases[0].model;
                    format!(
                        "yes({}e,{}l,{}m)",
                        count_emitters(&m.roots),
                        count_lights(&m.roots),
                        m.meshes.len()
                    )
                }
                _ => "no".to_owned(),
            }
        };

        let mut tsv = String::from(
            "id\tlabel\tscript\taoe\ttarget\tconjure\tconjure_sounds\timpact0\timpact1\tprojectile\tprj_table_model\tport_projectile_model\tport_projectile_plays\tprj_table_loads\taoe_secondary\n",
        );
        let mut counts = std::collections::BTreeMap::<&str, usize>::new();
        for i in 0..abi.row_count() {
            let Some(row) = abi.row(i) else { continue };
            let script = row.string("SpellScript").to_owned();
            if !(script.starts_with("spell_")
                || script.starts_with("talent_")
                || script.starts_with("skill_"))
            {
                continue;
            }
            let id = row.int("ID");
            let conjure = row.float("ConjureVFX") as i32;
            let impacts = [
                row.float("VFX_Impact0") as i32,
                row.float("VFX_Impact1") as i32,
            ];
            let projectile = row.float("Projectile") as i32;
            let aoe = row.float("AOE_Type") != 0.0;
            *counts.entry("abilities").or_default() += 1;

            // The conjure is capped at the impact as the window caps it (`take_requests`, 0.8 s)
            let conj_result = start(&mut vp, &world, conjure, Some(0.8));
            let conj_sounds = visuals_table
                .iter()
                .find(|e| e.id == conjure)
                .map(|e| {
                    [&e.sound_impact, &e.sound_duration, &e.sound_cessation]
                        .iter()
                        .filter(|s| !s.is_empty())
                        .count()
                })
                .unwrap_or(0);
            let impact_results: Vec<String> = impacts
                .iter()
                .map(|&v| start(&mut vp, &world, v, None))
                .collect();

            // The projectile, as the window flies it: the model of its `PRJ_base` row (`take_requests`)
            let port_model = world.ability_projectile_model(id);
            let port_plays = port_model
                .as_deref()
                .is_some_and(|m| vp.model(&rm, m).is_some());
            let prj_model = prj
                .find_row("ID", &projectile.to_string())
                .map(|r| r.string("ModelName").to_owned())
                .unwrap_or_default();
            let table_plays = !prj_model.is_empty() && vp.model(&rm, &prj_model).is_some();
            if projectile != 0 {
                *counts.entry("abilities with a projectile").or_default() += 1;
            }
            if projectile != 0 && port_plays {
                *counts.entry("projectile plays (port)").or_default() += 1;
            }
            if projectile != 0 && table_plays {
                *counts.entry("projectile table model loads").or_default() += 1;
            }
            // The area's impacts on the other creatures it hits. Only the scripts that queue per-creature impacts
            // (`spell_aoe_instant` and `spell_cone` call `SetIndividualImpactAOEEvent`) have them, and the port
            // plays the rows on each of those creatures (`World::individual_impact_rows`).
            let queues_individual =
                matches!(script.as_str(), "spell_aoe_instant.ncs" | "spell_cone.ncs");
            let aoe_secondary = if queues_individual && !world.individual_impact_rows(id).is_empty()
            {
                "yes"
            } else if aoe && impacts.iter().any(|&v| v != 0) {
                "no"
            } else {
                "-"
            };
            if aoe && impacts.iter().any(|&v| v != 0) {
                *counts.entry("area abilities with impacts").or_default() += 1;
            }
            if aoe_secondary == "yes" {
                *counts
                    .entry("area impacts on each creature hit")
                    .or_default() += 1;
            }
            writeln!(
                tsv,
                "{id}\t{}\t{script}\t{}\t{}\tconjure {conjure} {conj_result}\t{conj_sounds}\timpact0 {} {}\timpact1 {} {}\t{projectile}\t{prj_model}\t{}\t{port_plays}\t{table_plays}\t{aoe_secondary}",
                row.string("Label"),
                row.float("AOE_Type") != 0.0,
                row.float("TargetType") as i32,
                impacts[0],
                impact_results[0],
                impacts[1],
                impact_results[1],
                port_model.as_deref().unwrap_or("-"),
            )
            .expect("write");
        }
        std::fs::write(&out, &tsv).expect("write the census");
        eprintln!("census {counts:?}");
    }

    /// Pass 240: the ice crust's root names a remote material (the decal over the creature's body),
    /// and the install has 46 effect models that do (the census in `NOTES.md`).
    #[test]
    #[ignore = "needs the game install (DAO_PATH)"]
    fn the_remote_materials_of_the_effect_models_read_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let ice = parse_effect_model(&rm, &rm.get("fxa_ice_crust_c", mmh).unwrap()).unwrap();
        let remote = ice.remote_material.expect("the ice crust has a decal");
        assert_eq!(remote.decal, "ice_shard_body");
        assert!((remote.falloff - 0.65).abs() < 1e-6);
        assert!(remote.invert);
        assert_eq!(remote.alpha, 0.0);
        assert_eq!(remote.tint, [1.0; 4]);
        // The fire crust's decal is a rim (not inverted)
        let fire = parse_effect_model(&rm, &rm.get("fxa_fire_crust_c", mmh).unwrap()).unwrap();
        let remote = fire.remote_material.expect("the fire crust has a decal");
        assert_eq!(remote.decal, "fx_firetwister1");
        assert!(!remote.invert);
        // A model with no decal has none
        let heal = parse_effect_model(&rm, &rm.get("fxa_heal_impact_c", mmh).unwrap()).unwrap();
        assert!(heal.remote_material.is_none());
    }

    /// Pass 646: the remote material's fresnel falloff and tint colour controllers are read (17 in the install,
    /// `fxa_arm_glow_c.impa` and `fxa_levelup_c.impa` among them), by the same suffix rule as the alpha's.
    #[test]
    fn the_remote_material_controllers_have_their_own_fields() {
        let field = |name: &str| {
            super::FIELD_SUFFIXES
                .iter()
                .find_map(|(suffix, field)| name.ends_with(suffix).then_some(*field))
        };
        assert_eq!(
            field("gob_remotematerialalpha"),
            Some(EmitterField::MaterialAlpha)
        );
        assert_eq!(
            field("gob_remotematerialfresnelfalloff"),
            Some(EmitterField::RemoteFalloff)
        );
        assert_eq!(
            field("gob_remotematerialtintcolor"),
            Some(EmitterField::RemoteTint)
        );
    }

    /// Pass 666: `<emitter>_initialrotationspeed` (18 controllers, `fxa_bottle_exp_p.impa` among them) is read as the
    /// emitter's `rotation_speed` (`apply`), and the `...range` one beside it still reaches `rotation_speed_range`.
    #[test]
    fn the_initial_rotation_speed_controller_sets_the_emitters_spin() {
        let field = |name: &str| {
            super::FIELD_SUFFIXES
                .iter()
                .find_map(|(suffix, field)| name.ends_with(suffix).then_some(*field))
        };
        assert_eq!(
            field("newemitter_8_initialrotationspeed"),
            Some(EmitterField::RotationSpeed)
        );
        assert_eq!(
            field("newemitter_8_initialrotationspeedrange"),
            Some(EmitterField::RotationSpeedRange)
        );
    }

    /// Pass 666: what the three blood pool models' phases key (the splat colour over each phase), to read the pool's life
    /// from the data instead of `death::BLOOD_POOL_SECONDS` alone. Needs DAO_PATH.
    #[test]
    #[ignore = "needs the game install (DAO_PATH)"]
    fn the_blood_pool_phases_key_the_splat_colour_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        for model in ["fxa_bl_pool_l_p", "fxa_bl_pool_m_p", "fxa_bl_pool_s_p"] {
            for phase in ["impa", "dura", "cess"] {
                for (node, curve) in phase_curves(&rm, model, phase) {
                    let (first, last) = (curve.keys.first().unwrap(), curve.keys.last().unwrap());
                    eprintln!(
                        "{model}.{phase} {node} {:?}: {} keys, {:.2?} at {:.2} s -> {:.2?} at {:.2} s",
                        curve.field,
                        curve.keys.len(),
                        first.1,
                        first.0,
                        last.1,
                        last.0
                    );
                }
            }
        }
    }

    /// Pass 646: the install's phases that key the falloff and the tint (data, not a frame).
    #[test]
    #[ignore = "needs the game install (DAO_PATH)"]
    fn the_levelup_and_arm_glow_phases_key_the_remote_material_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let tint = phase_curves(&rm, "fxa_levelup_c", "impa");
        let tint = tint
            .iter()
            .find(|(_, c)| c.field == EmitterField::RemoteTint)
            .expect("the level-up glow keys a tint colour");
        eprintln!("levelup tint {:?}", tint.1.keys);
        let model = rm
            .get(
                "fxa_levelup_c",
                aurora::filetype::from_extension("mmh").unwrap(),
            )
            .unwrap();
        let model = parse_effect_model(&rm, &model).unwrap();
        let remote = model
            .remote_material
            .expect("the level-up glow has a decal");
        eprintln!("levelup record {remote:?}");
        let glow = phase_curves(&rm, "fxa_arm_glow_c", "impa");
        let falloff = glow
            .iter()
            .find(|(_, c)| c.field == EmitterField::RemoteFalloff)
            .expect("the armour glow keys a falloff");
        eprintln!("arm glow falloff {:?}", falloff.1.keys);
    }

    /// Pass 265: both point lights of the flaming weapon's model set field 6340 (they take the owner's colour) and
    /// are not static (field 6009 is 0); their domains are 1 and 2.
    #[test]
    #[ignore = "needs the game install (DAO_PATH)"]
    fn the_flaming_weapons_lights_take_the_owners_colour_on_real_data() {
        fn lights<'a>(
            nodes: &'a [ModelNode],
            out: &mut Vec<&'a render::model_dragonage::PointLight>,
        ) {
            for n in nodes {
                out.extend(n.light.iter());
                lights(&n.children, out);
            }
        }
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model = parse_effect_model(&rm, &rm.get("fxa_fire_swrd_c", mmh).unwrap()).unwrap();
        let mut found = Vec::new();
        lights(&model.roots, &mut found);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|l| l.owner_colour && !l.is_static));
        let mut domains: Vec<i32> = found.iter().map(|l| l.affect_domain).collect();
        domains.sort_unstable();
        assert_eq!(domains, [1, 2]);
    }
}
