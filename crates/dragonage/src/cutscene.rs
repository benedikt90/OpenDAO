//! Dragon Age: Origins cutscenes (`.cut`, GFF4 "CUT " V1.0), and the cutscene a DLG line embeds.
//!
//! The field IDs are the `kGFF4Cutscene*` constants of `src/aurora/gff4fields.h`. A cutscene has
//! a run time, a list of actors and the names of its resources. Each actor has an action queue:
//! a list of tracks, one per action. A track has a type, a start and stop time (in seconds of
//! the cutscene), and curves of keyframes. The type says what the track does (see [`Action`]).
//!
//! The type-to-class map is the switch of the track factory at `bin_ship/DAOrigins.exe` 0x7ddaa0
//! (verified: the case values are the GFF track types, and each case builds its
//! `Cutscene::EC::Actor::Action*` class). The parameters of each class are inferred from the
//! install's data. Types outside the switch are kept as [`Action::Unknown`] with their raw number.
//!
//! Not in the data: script events within a cutscene, plot-flag tests (`kGFF4CutscenePlot*`) and
//! fades. The only script is the cutscene's `EndScript`.

use aurora::gff4::{Gff4, Struct};
use aurora::Result;

use crate::plot::{structs, sub, talk, text, TalkText};

pub mod stage;

pub use stage::{Stage, StageCamera, StagePlace};

// Cutscene fields.
const CUT_AREA: u32 = 3010;
pub(crate) const CUT_RUN_TIME: u32 = 5000;
const CUT_END_SCRIPT: u32 = 5001;
const CUT_BLENDTREE: u32 = 5007;
const CUT_ANIMATIC: u32 = 5008;
const CUT_ANIM_SOUND_EVENTS: u32 = 5012;
const CUT_ENABLE_LEVEL_FBES: u32 = 5013;
const CUT_FPS: u32 = 5016;
const CUT_STAGE: u32 = 5017;
const CUT_PLAY_UNTIL_VO: u32 = 5018;
const CUT_AREA_REQUIRED: u32 = 5019;
const CUT_SHADOW_RADIUS: u32 = 5020;
const CUT_LIGHT_OCCLUSION: u32 = 5021;
const CUT_HENCHMAN_TAG: u32 = 5050;
const CUT_RESOURCES: u32 = 5100;
const CUT_ACTORS: u32 = 5200;

// Actor fields.
/// The generic name field, label 2 of `kGFF4Name`.
const ACTOR_NAME: u32 = 2;
const ACTOR_ID: u32 = 5201;
const ACTOR_MODEL: u32 = 5202;
/// The action queue: a generic whose entries are the tracks, labelled by index.
const ACTOR_ACTION_QUEUE: u32 = 5206;
const ACTOR_CREATURE: u32 = 5208;
const ACTOR_CAMERA_TARGET: u32 = 5209;
const ACTOR_BASE_POSE: u32 = 5211;
const ACTOR_POSE_SPEED: u32 = 5212;
const ACTOR_CRUST_TARGET: u32 = 5640;
const ACTOR_ORIGIN_POS: u32 = 5214;
const ACTOR_ORIGIN_ORI: u32 = 5215;
const ACTOR_MAPPING_TAG: u32 = 5216;
const ACTOR_FINAL_POS: u32 = 5221;
const ACTOR_FINAL_ORI: u32 = 5222;
const ACTOR_MODEL_SCALE: u32 = 5226;

// Track fields.
const TRACK_TYPE: u32 = 5300;
const TRACK_START: u32 = 5301;
const TRACK_STOP: u32 = 5302;
const TRACK_CURVES: u32 = 5303;
const TRACK_CATEGORY: u32 = 5304;

// Curve fields.
const CURVE_BASE: u32 = 5350;
const CURVE_KEYS: u32 = 5351;
const CURVE_TRANSITIONS: u32 = 5352;
const KEY_TIME: u32 = 5370;
const KEY_VALUE: u32 = 5371;
const TRANSITION_TYPE: u32 = 5380;
const TRANSITION_CONTROL1: u32 = 5381;
const TRANSITION_CONTROL2: u32 = 5382;

/// The generic name field of a track's parameter struct.
const PARAM_NAME: u32 = 1;
/// The talk string (strref and text) of a line.
const LINE_TALK: u32 = 22;
/// The fog of a set-fog track (type 46): its colour, density and cap. The labels are the area's `AtmoData` fog
/// fields (`viewer::assets`, `AtmoFogColor` 22529, `AtmoFogIntensity` 22530, `AtmoFogCap` 22531); the track's
/// fourth value, label 22532 (`FFogZenith` in `fog.gda`), is not read (pass 600).
const FOG_COLOUR: u32 = 22529;
const FOG_INTENSITY: u32 = 22530;
const FOG_CAP: u32 = 22531;

/// Stop times at or above this mean "until the end of the cutscene".
const UNBOUNDED: f32 = 1.0e9;

/// The GFF4 type tag of a `.cut` file.
const CUT_TYPE: u32 = u32::from_be_bytes(*b"CUT ");

/// A keyframe: a time in seconds of the cutscene, and a value.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Key {
    pub time: f32,
    pub value: f32,
}

/// A segment's kind: a cubic Bezier between the two keys, the controls being the transition's
/// `control1` and `control2` (time, value). Verified (0x7d2440, 0x7ccdf0, 0x7ccef0).
pub const TRANSITION_BEZIER: u8 = 0;
/// A segment's kind: linear between the two keys (verified 0x7d2440).
pub const TRANSITION_LINEAR: u8 = 1;
/// A segment's kind: holds the earlier key's value until the next key (verified 0x7d2440).
pub const TRANSITION_HOLD: u8 = 2;

/// The segment after a keyframe. Its `kind` is raw, see [`TRANSITION_BEZIER`] and the others.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Transition {
    pub kind: u8,
    pub control1: Key,
    pub control2: Key,
}

/// One value of a track over time. Without keyframes the value is `base` at all times.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Curve {
    pub base: f32,
    pub keys: Vec<Key>,
    pub transitions: Vec<Transition>,
}

impl Curve {
    /// The value at `time` (verified 0x7d2440). Before the first key and after the last the value
    /// is held. A key within 1e-4 of `time` gives its value. Otherwise the segment after the key
    /// before `time` is evaluated by its kind: a Bezier, linear, or held. A segment without a
    /// transition is linear, and an unknown kind gives the base value.
    pub fn value_at(&self, time: f32) -> f32 {
        let (Some(first), Some(last)) = (self.keys.first(), self.keys.last()) else {
            return self.base;
        };
        if time <= first.time {
            return first.value;
        }
        if time >= last.time {
            return last.value;
        }
        let Some(seg) = self.segment_at(time) else {
            return last.value;
        };
        if let Some(k) = self
            .keys
            .iter()
            .skip(1)
            .find(|k| time - 1e-4 < k.time && k.time < time + 1e-4)
        {
            return k.value;
        }
        let (a, b) = (self.keys[seg], self.keys[seg + 1]);
        match self
            .transitions
            .get(seg)
            .map_or(TRANSITION_LINEAR, |t| t.kind)
        {
            TRANSITION_BEZIER => {
                let (xs, ys) = self.bezier_controls(seg);
                bezier_value(xs, ys, time)
            }
            TRANSITION_LINEAR => {
                let span = b.time - a.time;
                if span <= 0.0 {
                    return b.value;
                }
                a.value + (b.value - a.value) * (time - a.time) / span
            }
            TRANSITION_HOLD => a.value,
            _ => self.base,
        }
    }

    /// The slope of the value at `time` (verified 0x7d2760, the curve's derivative, which the
    /// binary stores as a velocity). `time` is held to the keys' range, so the end segments give
    /// their slope. A curve with fewer than two keys, or a segment of no length, has slope 0.
    /// For a Bezier segment the binary divides `dy/ds` by the segment's time span, which is the
    /// same as `dy/dx` when the controls are evenly spaced in time.
    pub fn slope_at(&self, time: f32) -> f32 {
        let (Some(first), Some(last)) = (self.keys.first(), self.keys.last()) else {
            return 0.0;
        };
        if self.keys.len() < 2 {
            return 0.0;
        }
        let time = time.clamp(first.time, last.time);
        let Some(seg) = self.segment_at(time) else {
            return 0.0;
        };
        let (a, b) = (self.keys[seg], self.keys[seg + 1]);
        let span = b.time - a.time;
        if span <= 1e-6 {
            return 0.0;
        }
        match self
            .transitions
            .get(seg)
            .map_or(TRANSITION_LINEAR, |t| t.kind)
        {
            TRANSITION_BEZIER => {
                let (xs, ys) = self.bezier_controls(seg);
                bezier_slope(xs, ys, time) / span
            }
            TRANSITION_LINEAR => (b.value - a.value) / span,
            _ => 0.0,
        }
    }

    /// The index of the segment that holds `time`: the key before it, when `time` lies between the
    /// first and the last key. None when there is no segment.
    fn segment_at(&self, time: f32) -> Option<usize> {
        let next = self.keys.partition_point(|k| k.time <= time);
        if next == 0 || next >= self.keys.len() {
            return None;
        }
        Some(next - 1)
    }

    /// The x (time) and y (value) of the four Bezier points of segment `seg`: the two keys and the
    /// transition's controls.
    fn bezier_controls(&self, seg: usize) -> ([f32; 4], [f32; 4]) {
        let (a, b) = (self.keys[seg], self.keys[seg + 1]);
        let t = self.transitions.get(seg).copied().unwrap_or_default();
        (
            [a.time, t.control1.time, t.control2.time, b.time],
            [a.value, t.control1.value, t.control2.value, b.value],
        )
    }
}

/// One Bernstein polynomial of four control values at parameter `s`.
fn bernstein(p: [f32; 4], s: f32) -> f32 {
    let u = 1.0 - s;
    u * u * u * p[0] + 3.0 * s * u * u * p[1] + 3.0 * s * s * u * p[2] + s * s * s * p[3]
}

/// The derivative of [`bernstein`] with respect to `s`.
fn bernstein_slope(p: [f32; 4], s: f32) -> f32 {
    let u = 1.0 - s;
    3.0 * (u * u * (p[1] - p[0]) + 2.0 * s * u * (p[2] - p[1]) + s * s * (p[3] - p[2]))
}

/// The parameter `s` in [0, 1] at which the Bezier's time is `x` (verified 0x7ccdf0): a bisection
/// of at most 20 steps, stopping once the time is within 1e-5 of `x`.
fn bezier_param(xs: [f32; 4], x: f32) -> f32 {
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    let mut mid = 0.0_f32;
    for _ in 0..20 {
        mid = (hi - lo) * 0.5 + lo;
        let f = bernstein(xs, mid) - x;
        if f.abs() <= 1e-5 {
            break;
        }
        if f > 0.0 {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    mid
}

/// The value of a Bezier segment at `time` (verified 0x7ccef0).
fn bezier_value(xs: [f32; 4], ys: [f32; 4], time: f32) -> f32 {
    bernstein(ys, bezier_param(xs, time))
}

/// The value slope of a Bezier segment at `time`, `dy/ds` (verified 0x7ccf90).
fn bezier_slope(xs: [f32; 4], ys: [f32; 4], time: f32) -> f32 {
    bernstein_slope(ys, bezier_param(xs, time))
}

/// One parameter of a frame buffer effect. The indexes are -1 when unused.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EffectParam {
    pub name: String,
    pub value: f32,
    pub curve_index: i64,
    pub vector_index: i64,
}

/// An animation played on the actor (type 4).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Animation {
    /// Animation name, e.g. `mh.po_body_02__1`.
    pub name: String,
    /// Blend tree (`.cub`) the animation is played through, if any.
    pub blendtree: String,
    pub speed: f32,
    pub start_offset: f32,
    pub play_gad: bool,
    pub link_to_movement: f32,
    /// Authored movement phase sampled every .033333 seconds (CUT field 5412).
    pub movement_phase: Vec<f32>,
    /// Authored scene-space movement keys, as time followed by XYZ (CUT field 5408).
    pub gad_positions: Vec<(f32, [f32; 3])>,
    /// Authored scene-space rotation keys, as time followed by XYZW (CUT field 5409).
    pub gad_rotations: Vec<(f32, [f32; 4])>,
    pub blend_gad: bool,
    pub extend_gad: bool,
    pub apply_future_gads: bool,
}

impl Animation {
    /// Sample the authored movement at clip time. Rotation is normalized linear interpolation
    /// along the short arc; missing channels use zero translation or identity rotation.
    pub fn gad_at(&self, time: f32) -> Option<([f32; 3], [f32; 4])> {
        fn sample<const N: usize>(
            keys: &[(f32, [f32; N])],
            time: f32,
            shortest: bool,
        ) -> Option<[f32; N]> {
            let first = keys.first()?;
            if time <= first.0 {
                return Some(first.1);
            }
            let last = keys.last()?;
            if time >= last.0 {
                return Some(last.1);
            }
            let next = keys.partition_point(|key| key.0 <= time);
            let (a, b) = (keys[next - 1], keys[next]);
            let f = if b.0 > a.0 {
                (time - a.0) / (b.0 - a.0)
            } else {
                0.0
            };
            let sign = if shortest && (0..N).map(|i| a.1[i] * b.1[i]).sum::<f32>() < 0.0 {
                -1.0
            } else {
                1.0
            };
            Some(std::array::from_fn(|i| {
                a.1[i] + (b.1[i] * sign - a.1[i]) * f
            }))
        }
        if self.gad_positions.is_empty() && self.gad_rotations.is_empty() {
            return None;
        }
        let position = sample(&self.gad_positions, time, false).unwrap_or([0.0; 3]);
        let mut rotation = sample(&self.gad_rotations, time, true).unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let length = rotation.iter().map(|v| v * v).sum::<f32>().sqrt();
        if length > 1e-8 && length.is_finite() {
            rotation.iter_mut().for_each(|v| *v /= length);
        } else {
            rotation = [0.0, 0.0, 0.0, 1.0];
        }
        Some((position, rotation))
    }
}

/// Camera shake (type 20).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shake {
    pub shake_type: i64,
    pub seed: u64,
    pub frequency: f32,
    pub noise_type: i64,
    pub correlated: bool,
    pub roughness: f32,
    pub ramp_in: f32,
    pub ramp_out: f32,
}

/// A spoken line with voice-over (type 23).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpokenLine {
    /// The voice-over resref, which is also the line's lipsync set.
    pub vo_resref: String,
    /// The voice-over bank the resref is in.
    pub vobank: String,
    /// The line's talk-table reference and text.
    pub text: TalkText,
    pub fa_head_move: i64,
    pub no_vo_ingame: bool,
}

impl SpokenLine {
    /// The bank and talk string identifying the statement's voice and FaceFX.
    pub fn voice(&self) -> Option<(&str, u32)> {
        (!self.no_vo_ingame && self.text.strref != u32::MAX && !self.vobank.is_empty())
            .then_some((self.vobank.as_str(), self.text.strref))
    }
}

/// What a track does. The variant follows the track type.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Type 4: play an animation.
    Animation(Animation),
    /// Type 11: make the actor the active camera.
    ActiveCamera { actor_id: i64 },
    /// Type 13: the camera's field of view, in degrees. Curve 0.
    Fov,
    /// Type 17: `ActionMoveSpline` (verified 0x7d32f0). Curves 0, 1 and 2 are a vector, rotated by
    /// the actor's current orientation and added to its base offset (inferred: the base is not
    /// yet named, so the move is not known to be absolute).
    MoveSpline,
    /// Type 18: `ActionRotate` (verified 0x7d3460). Curves 0, 1 and 2 are Euler angles in degrees
    /// about Z, X and Y, applied after the actor's origin orientation: the orientation is
    /// `origin_ori * Rz(curve 0) * Rx(curve 1) * Ry(curve 2)` (verified on the install: it equals the
    /// stored `final_ori` of all 109 rotating actors of `bdccs_intro` and `arl100cs_redcliffe_end`; no
    /// other axis assignment, order or side matches). The forward axis is +Y, so curve 1 is the pitch.
    Rotate,
    /// Type 19: frame buffer (screen) effect, named as in the `.ffx.xml` resources.
    FrameBufferEffect {
        effect: String,
        params: Vec<EffectParam>,
    },
    /// Type 20: camera shake.
    Shake(Shake),
    /// Type 23: spoken line with voice-over.
    SpokenLine(SpokenLine),
    /// Type 24: cut to a camera of the stage.
    JumpToCamera {
        camera: String,
        default_camera: bool,
        henchman_camera: bool,
    },
    /// Type 25: place the actor at a place of the stage and look at a target.
    JumpToPlace { place: String, look_at: String },
    /// Type 27: link the actor to another actor's node.
    LinkToActor {
        target_id: i64,
        node_id: i64,
        target_is_crust: bool,
        use_offset: bool,
    },
    /// Type 28: head tracking.
    Headtrack {
        target_id: u64,
        speed: f32,
        realign_start: bool,
        realign_cont: bool,
    },
    /// Type 31: play a sound. `name` is the FEV event path, e.g.
    /// `glo_fly_mv/leather_armor/med_move`.
    Sound { name: String },
    /// Type 32: show or hide the actor.
    ChangeVisibility { visible: bool },
    /// Type 41: draw or holster the weapons.
    DrawWeapon { main: bool, off: bool },
    /// Type 42: play a movie by name.
    PlayMovie { name: String },
    /// Type 44: `ActionAnimateFace` (verified 0x7ddaa0). Its fields are inferred: the talk string
    /// and the head move.
    AnimateFace { text: TalkText, fa_head_move: i64 },
    /// A type the binary names but the port does not play. `class` is its RTTI class name without
    /// the `Action` prefix (verified: the factory at 0x7ddaa0 maps the type to its constructor).
    Other { raw: u8, class: &'static str },
    /// Type 45: blood and gore amount.
    SetGore { amount: f32 },
    /// Type 46: the area's fog from the track's start on (see [`Fog`]).
    SetFog(Fog),
    /// A type the install's data does not identify. Carries the raw type.
    Unknown(u8),
}

/// The fog a set-fog track gives: the colour (RGB), the density (`AtmoFogIntensity`) and the cap
/// (`AtmoFogCap`), as the area's own fog fields (see `viewer::assets`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Fog {
    pub colour: [f32; 3],
    pub intensity: f32,
    pub cap: f32,
}

/// One track of an actor's action queue.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    /// The raw type number, see [`Action`].
    pub raw_type: u8,
    pub action: Action,
    /// Seconds into the cutscene the track starts.
    pub start: f32,
    /// Seconds into the cutscene the track stops. Values of 1e9 or more mean the track holds
    /// until the end.
    pub stop: f32,
    pub category: u8,
    /// The curves, in order. Their keyframe times are seconds into the cutscene.
    pub curves: Vec<Curve>,
}

/// What an animation track asks of the animation player at one moment: how strongly the clip
/// counts, and where in the clip it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimationSample {
    /// The blend weight, 0 to 1.
    pub weight: f32,
    /// Seconds into the clip.
    pub clip_time: f32,
}

impl Track {
    /// The state of an animation track (type 4) at `cut_time` seconds of the cutscene, or `None`
    /// for another kind of track. Read off `ActionPlayAnimation::apply` (verified 0x7db400, the
    /// vtable slot 1 of 0xb23240):
    /// * the weight is curve 0 divided by 100 and held to 0..1 (the install's values run from 0 to
    ///   120, 52,730 keys);
    /// * the local time is `cut_time - start`, held to the track's length less 0.001 s (and not
    ///   below 0);
    /// * the clip time is `speed * local + start_offset` (the fields at +0x60 and +0x64);
    /// * when `link_to_movement` (+0x6c) is above 0 the clip time is instead
    ///   `link_to_movement * phase + start_offset`, where `phase` is read from a table
    ///   (+0xc8, field 5412) at the fractional track-local frame, with linear interpolation.
    pub fn animation_at(&self, cut_time: f32) -> Option<AnimationSample> {
        let Action::Animation(anim) = &self.action else {
            return None;
        };
        let weight = self
            .curves
            .first()
            .map_or(1.0, |c| c.value_at(cut_time) / 100.0)
            .clamp(0.0, 1.0);
        let length = (self.stop - self.start).min(UNBOUNDED);
        let local = (cut_time - self.start).min(length - 0.001).max(0.0);
        let phase = if anim.link_to_movement > 0.0 && !anim.movement_phase.is_empty() {
            const MOVEMENT_SAMPLE_SECONDS: f32 = 0.033333;
            let frame = ((cut_time - self.start).max(0.0) / MOVEMENT_SAMPLE_SECONDS)
                .min((anim.movement_phase.len() - 1) as f32);
            let a = frame.floor() as usize;
            let b = (a + 1).min(anim.movement_phase.len() - 1);
            let fraction = frame.fract();
            let phase = anim.movement_phase[a] * (1.0 - fraction)
                + anim.movement_phase[b] * fraction;
            phase * anim.link_to_movement
        } else {
            anim.speed * local
        };
        Some(AnimationSample {
            weight,
            clip_time: phase + anim.start_offset,
        })
    }
}

/// An actor of a cutscene: a creature, a placeable, a camera or a helper.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Actor {
    /// The actor's name, e.g. `MASTER`, `Primary Camera`, `HENCHMAN 1`.
    pub name: String,
    pub id: i64,
    /// Model resref.
    pub model: String,
    /// Creature template resref, if the actor is a creature.
    pub creature: String,
    pub mapping_tag: String,
    pub camera_target: i64,
    /// Initial pose index in the cutscene's CUB blend tree; -1 means no pose.
    pub base_pose: Option<i64>,
    /// Playback rate of the authored starting pose.
    pub pose_speed: f32,
    /// Actor ID to which this model's crust hooks attach, if supplied.
    pub crust_target: Option<i64>,
    pub model_scale: f32,
    pub origin_pos: [f32; 3],
    pub origin_ori: [f32; 4],
    pub final_pos: [f32; 3],
    pub final_ori: [f32; 4],
    /// The tracks, in action queue order.
    pub tracks: Vec<Track>,
}

/// Something that happens at a time in the cutscene. See [`Cutscene::events_at`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Event<'a> {
    /// Seconds into the cutscene.
    pub time: f32,
    pub actor: &'a Actor,
    pub track: &'a Track,
    pub kind: EventKind,
}

/// What an [`Event`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// The track starts.
    Start,
    /// The track stops.
    Stop,
    /// A keyframe of a curve. `curve` indexes [`Track::curves`], `index` indexes its keys.
    Key { curve: usize, index: usize },
}

/// A cutscene, from a `.cut` file or from a DLG line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cutscene {
    /// The area the cutscene is shot in.
    pub area: String,
    /// The run time in seconds.
    pub duration: f32,
    pub fps: i64,
    /// Script run when the cutscene ends.
    pub end_script: String,
    /// Blend tree (`.cub`) of the cutscene.
    pub blendtree: String,
    /// Animatic resref, if the cutscene has one.
    pub animatic: String,
    /// The stage (`.stg`) the cutscene's stage actions refer to, if any.
    pub stage: String,
    pub area_required: bool,
    pub play_until_vo_completes: bool,
    pub enable_level_fbes: bool,
    pub anim_sound_events: bool,
    pub shadow_radius: f32,
    pub light_occlusion: bool,
    pub henchman_tag: String,
    /// Resources the cutscene uses, such as `.cub` and `.ffx.xml` files.
    pub resources: Vec<String>,
    pub actors: Vec<Actor>,
}

impl Cutscene {
    /// Whether the timeline schedules this dialogue line's voice.
    pub fn voices_line(&self, bank: &str, str_ref: u32) -> bool {
        self.actors.iter().flat_map(|actor| &actor.tracks).any(|track| {
            matches!(&track.action, Action::SpokenLine(line)
                if line.voice().is_some_and(|(statement_bank, statement_ref)| {
                    statement_ref == str_ref && statement_bank.eq_ignore_ascii_case(bank)
                }))
        })
    }

    /// Parse a `.cut` file.
    pub fn parse(data: &[u8]) -> Result<Cutscene> {
        let gff = Gff4::parse(data.to_vec())?;
        if gff.type_id() != CUT_TYPE {
            return aurora::error::format_err("CUT: the file is not a cutscene");
        }
        Cutscene::from_struct(&gff.top_level())
    }

    /// Parse a cutscene from its top-level struct. A DLG line embeds one this way.
    pub fn from_struct(top: &Struct<'_>) -> Result<Cutscene> {
        let actors = structs(top, CUT_ACTORS)?
            .iter()
            .map(parse_actor)
            .collect::<Result<Vec<_>>>()?;
        Ok(Cutscene {
            area: text(top, CUT_AREA)?,
            duration: float(top, CUT_RUN_TIME)?,
            fps: num(top, CUT_FPS)?,
            end_script: text(top, CUT_END_SCRIPT)?,
            blendtree: text(top, CUT_BLENDTREE)?,
            animatic: text(top, CUT_ANIMATIC)?,
            stage: stage_resref(&text(top, CUT_STAGE)?),
            area_required: flag(top, CUT_AREA_REQUIRED)?,
            play_until_vo_completes: flag(top, CUT_PLAY_UNTIL_VO)?,
            enable_level_fbes: flag(top, CUT_ENABLE_LEVEL_FBES)?,
            anim_sound_events: flag(top, CUT_ANIM_SOUND_EVENTS)?,
            shadow_radius: float(top, CUT_SHADOW_RADIUS)?,
            light_occlusion: flag(top, CUT_LIGHT_OCCLUSION)?,
            henchman_tag: text(top, CUT_HENCHMAN_TAG)?,
            resources: top.get_string_list(CUT_RESOURCES)?.unwrap_or_default(),
            actors,
        })
    }

    /// The events whose time is in `t0..t1`, in time order. A track's start and stop are events,
    /// and so is each keyframe of each of its curves. Windows that follow each other without
    /// overlap (each `t0` is the previous `t1`) schedule playback with no event repeated or lost.
    pub fn events_at(&self, t0: f32, t1: f32) -> Vec<Event<'_>> {
        let mut out = Vec::new();
        for actor in &self.actors {
            for track in &actor.tracks {
                let mut push = |time: f32, kind: EventKind| {
                    out.push(Event {
                        time,
                        actor,
                        track,
                        kind,
                    });
                };
                if (t0..t1).contains(&track.start) {
                    push(track.start, EventKind::Start);
                }
                if track.stop < UNBOUNDED && (t0..t1).contains(&track.stop) {
                    push(track.stop, EventKind::Stop);
                }
                for (curve, c) in track.curves.iter().enumerate() {
                    for (index, key) in c.keys.iter().enumerate() {
                        if (t0..t1).contains(&key.time) {
                            push(key.time, EventKind::Key { curve, index });
                        }
                    }
                }
            }
        }
        out.sort_by(|a, b| a.time.total_cmp(&b.time));
        out
    }
}

/// The resource name of a stage as a `.cut` stores it. The cutscene stores `name.stg`, but a
/// resource is looked up by its name and the type is added by the loader, so the extension is
/// dropped (the lookup of `name.stg.stg` failed).
pub fn stage_resref(stored: &str) -> String {
    let split = stored.len().saturating_sub(4);
    if stored.len() >= 4
        && stored.is_char_boundary(split)
        && stored[split..].eq_ignore_ascii_case(".stg")
    {
        stored[..split].to_owned()
    } else {
        stored.to_owned()
    }
}

/// What a conversation line's embedded cut says of the shot at its start (see [`Cutscene::line_shot`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LineShot {
    /// The stage camera the active camera jumps to: `cam_wide`, `actor1`, `actor1_inverse`, `cam1_2_3`... Empty when
    /// the camera has no `JumpToCamera`.
    pub camera: String,
    /// The `da_dof` of the active camera: focus distance, focal radius, near fade, far fade and max blur (the
    /// parameters `viewer::dof` takes). None when the camera has no depth of field.
    pub dof: Option<[f32; 5]>,
    /// The authored place of the camera: where the camera actor stands at the end of its `JumpToCamera` (the stage
    /// camera's position and orientation, `Actor::final_pos` / `final_ori`; verified over the install: the actor's final
    /// place equals the stage camera's in all 12,805 line cuts whose camera the stage names) and the cut's stage. None
    /// when the camera has no `JumpToCamera`.
    pub place: Option<AuthoredCamera>,
}

/// The camera of a line cut in its stage's space (see [`LineShot::place`]): the camera's position and orientation
/// (a quaternion, x y z w; the camera looks along its +Y) and the stage (`.stg` resref) whose places `actor1` (the
/// hero) and `actor2` (the talk's NPC) carry it onto the speakers.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthoredCamera {
    pub position: [f32; 3],
    pub orientation: [f32; 4],
    pub stage: String,
}

impl Actor {
    fn depth_of_field(&self, time: f32) -> Option<[f32; 5]> {
        let (track, params) = self
            .tracks
            .iter()
            .filter_map(|track| match &track.action {
                Action::FrameBufferEffect { effect, params }
                    if effect == "da_dof"
                        && track.start <= time
                        && (track.stop >= UNBOUNDED || time < track.stop) =>
                {
                    Some((track, params))
                }
                _ => None,
            })
            .max_by(|(a, _), (b, _)| a.start.total_cmp(&b.start))?;
        let value = |name: &str, default: f32| {
            params
                .iter()
                .find(|param| param.name.eq_ignore_ascii_case(name))
                .map_or(default, |param| {
                    usize::try_from(param.curve_index)
                        .ok()
                        .and_then(|index| track.curves.get(index))
                        .map_or(param.value, |curve| curve.value_at(time))
                })
        };
        Some([
            value("FocusDistance", 1.0),
            value("FocalRadius", 0.0),
            value("NearFade", 1.0),
            value("FarFade", 1.0),
            value("MaxBlur", 1.0),
        ])
    }
}

impl Cutscene {
    /// The actor named by the latest camera activation at this cut time.
    pub fn active_camera(&self, time: f32) -> Option<&Actor> {
        let (_, actor_id) = self
            .actors
            .iter()
            .flat_map(|actor| &actor.tracks)
            .filter(|track| track.start <= time)
            .filter_map(|track| match track.action {
                Action::ActiveCamera { actor_id } => Some((track.start, actor_id)),
                _ => None,
            })
            .max_by(|(a, _), (b, _)| a.total_cmp(b))?;
        self.actors.iter().find(|actor| actor.id == actor_id)
    }

    /// The active camera's depth of field, or a scene-wide track on MASTER.
    pub fn depth_of_field(&self, camera: &Actor, time: f32) -> Option<[f32; 5]> {
        camera.depth_of_field(time).or_else(|| {
            self.actors
                .iter()
                .find(|actor| actor.name.eq_ignore_ascii_case("master"))?
                .depth_of_field(time)
        })
    }

    /// The shot a line cut asks for at its start. The active camera is the one the first `MakeActiveCamera` track
    /// (type 11, on `MASTER`) names, else the actor `Primary Camera`; its `JumpToCamera` and `da_dof` tracks give the
    /// shot. Both cameras of a line cut carry a depth of field with no keys (the curves hold the value), which is read
    /// at time 0. A cut that switches cameras later (the `MASTER`'s second `ActiveCamera`): see [`Self::line_shots`].
    pub fn line_shot(&self) -> LineShot {
        self.line_shots()
            .into_iter()
            .next()
            .map_or_else(LineShot::default, |(_, shot)| shot)
    }

    /// Every camera switch of a line cut, in time order: the start of each `MakeActiveCamera` track and the shot of
    /// the camera it names (so a line whose cut cuts to another camera at 3 s gives two). A cut with no such track
    /// gives the actor `Primary Camera` at 0 s, or nothing.
    pub fn line_shots(&self) -> Vec<(f32, LineShot)> {
        let mut named: Vec<(f32, &Actor)> = self
            .actors
            .iter()
            .flat_map(|a| &a.tracks)
            .filter_map(|t| match t.action {
                Action::ActiveCamera { actor_id } => self
                    .actors
                    .iter()
                    .find(|a| a.id == actor_id)
                    .map(|camera| (t.start, camera)),
                _ => None,
            })
            .collect();
        named.sort_by(|a, b| a.0.total_cmp(&b.0));
        if named.is_empty() {
            named.extend(
                self.actors
                    .iter()
                    .find(|a| a.name == "Primary Camera")
                    .map(|camera| (0.0, camera)),
            );
        }
        named
            .into_iter()
            .map(|(start, camera)| (start, self.camera_shot(camera, start)))
            .collect()
    }

    fn camera_shot(&self, camera: &Actor, time: f32) -> LineShot {
        let mut shot = LineShot {
            dof: self.depth_of_field(camera, time),
            ..LineShot::default()
        };
        for track in &camera.tracks {
            match &track.action {
                Action::JumpToCamera { camera: name, .. } if shot.camera.is_empty() => {
                    shot.camera.clone_from(name);
                    shot.place = Some(AuthoredCamera {
                        position: camera.final_pos,
                        orientation: camera.final_ori,
                        stage: stage_resref(&self.stage),
                    });
                }
                _ => {}
            }
        }
        shot
    }
}

/// The cutscenes embedded in a conversation's lines, in line order. A line that names a
/// cutscene without embedding one gives nothing.
pub fn embedded_cutscenes(gff: &Gff4) -> Result<Vec<Cutscene>> {
    Ok(embedded_line_cutscenes(gff)?
        .into_iter()
        .map(|(_, cut)| cut)
        .collect())
}

/// The cutscenes embedded in a conversation's lines with the index of the line each belongs to (the line's index in
/// `Conversation::nodes`: the generic's entries are labelled by line index).
pub fn embedded_line_cutscenes(gff: &Gff4) -> Result<Vec<(usize, Cutscene)>> {
    /// The line list of a conversation, and a line's embedded cut (`kGFF4ConversationCut`).
    const LINE_LIST: u32 = 12002;
    const LINE_CUT: u32 = 12211;

    let top = gff.top_level();
    let Some(list) = sub(&top, LINE_LIST)? else {
        return Ok(Vec::new());
    };
    let mut cuts = Vec::new();
    for field in list.fields()? {
        let Some(line) = sub(&list, field.label)? else {
            continue;
        };
        // The cut is a generic whose entry 0 is the cutscene. A null entry gives no cutscene, and
        // neither does an entry without a run time: 2249 entries hold only the line's cut resref.
        let Some(wrapper) = sub(&line, LINE_CUT)? else {
            continue;
        };
        if let Some(cut) = sub(&wrapper, 0)? {
            if cut.field(CUT_RUN_TIME)?.is_some() {
                cuts.push((field.label as usize, Cutscene::from_struct(&cut)?));
            }
        }
    }
    Ok(cuts)
}

fn num(s: &Struct<'_>, label: u32) -> Result<i64> {
    Ok(s.get_sint(label)?.unwrap_or(0))
}

fn flag(s: &Struct<'_>, label: u32) -> Result<bool> {
    Ok(num(s, label)? != 0)
}

fn float(s: &Struct<'_>, label: u32) -> Result<f32> {
    Ok(s.get_f32(label)?.unwrap_or(0.0))
}

fn key(s: &Struct<'_>) -> Result<Key> {
    Ok(Key {
        time: float(s, KEY_TIME)?,
        value: float(s, KEY_VALUE)?,
    })
}

/// A key held in a struct field. An absent field gives the zero key.
fn key_field(s: &Struct<'_>, label: u32) -> Result<Key> {
    match sub(s, label)? {
        Some(k) => key(&k),
        None => Ok(Key::default()),
    }
}

fn parse_actor(s: &Struct<'_>) -> Result<Actor> {
    let mut tracks = Vec::new();
    if let Some(queue) = sub(s, ACTOR_ACTION_QUEUE)? {
        let mut fields = queue.fields()?;
        fields.sort_by_key(|f| f.label);
        for f in fields {
            if let Some(track) = sub(&queue, f.label)? {
                tracks.push(parse_track(&track)?);
            }
        }
    }
    Ok(Actor {
        name: text(s, ACTOR_NAME)?,
        id: num(s, ACTOR_ID)?,
        model: text(s, ACTOR_MODEL)?,
        creature: text(s, ACTOR_CREATURE)?,
        mapping_tag: text(s, ACTOR_MAPPING_TAG)?,
        camera_target: num(s, ACTOR_CAMERA_TARGET)?,
        base_pose: s.get_sint(ACTOR_BASE_POSE)?.filter(|&id| id >= 0),
        pose_speed: s.get_f32(ACTOR_POSE_SPEED)?.unwrap_or(1.0),
        crust_target: s.get_sint(ACTOR_CRUST_TARGET)?.filter(|&id| id >= 0 && id != u32::MAX as i64),
        model_scale: float(s, ACTOR_MODEL_SCALE)?,
        origin_pos: s.get_vector3(ACTOR_ORIGIN_POS)?.unwrap_or_default(),
        origin_ori: s
            .get_vector4(ACTOR_ORIGIN_ORI)?
            .unwrap_or([0.0, 0.0, 0.0, 1.0]),
        final_pos: s.get_vector3(ACTOR_FINAL_POS)?.unwrap_or_default(),
        final_ori: s
            .get_vector4(ACTOR_FINAL_ORI)?
            .unwrap_or([0.0, 0.0, 0.0, 1.0]),
        tracks,
    })
}

fn parse_track(s: &Struct<'_>) -> Result<Track> {
    let raw_type = num(s, TRACK_TYPE)? as u8;
    let curves = structs(s, TRACK_CURVES)?
        .iter()
        .map(parse_curve)
        .collect::<Result<Vec<_>>>()?;
    Ok(Track {
        raw_type,
        action: parse_action(raw_type, s)?,
        start: float(s, TRACK_START)?,
        stop: float(s, TRACK_STOP)?,
        category: num(s, TRACK_CATEGORY)? as u8,
        curves,
    })
}

fn parse_curve(s: &Struct<'_>) -> Result<Curve> {
    let keys = structs(s, CURVE_KEYS)?
        .iter()
        .map(key)
        .collect::<Result<Vec<_>>>()?;
    let transitions = structs(s, CURVE_TRANSITIONS)?
        .iter()
        .map(|t| {
            Ok(Transition {
                kind: num(t, TRANSITION_TYPE)? as u8,
                control1: key_field(t, TRANSITION_CONTROL1)?,
                control2: key_field(t, TRANSITION_CONTROL2)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Curve {
        base: float(s, CURVE_BASE)?,
        keys,
        transitions,
    })
}

/// The parameters of a track of the given type. Each type has its own labels.
fn parse_action(raw: u8, s: &Struct<'_>) -> Result<Action> {
    Ok(match raw {
        4 => Action::Animation(Animation {
            name: text(s, 5400)?,
            blendtree: text(s, 5401)?,
            speed: float(s, 5402)?,
            start_offset: float(s, 5403)?,
            play_gad: flag(s, 5405)?,
            link_to_movement: float(s, 5407)?,
            movement_phase: s.get_f32_list(5412)?.unwrap_or_default(),
            gad_positions: s
                .get_f32_list(5408)?
                .unwrap_or_default()
                .chunks_exact(4)
                .map(|v| (v[0], [v[1], v[2], v[3]]))
                .collect(),
            gad_rotations: s
                .get_f32_list(5409)?
                .unwrap_or_default()
                .chunks_exact(5)
                .map(|v| (v[0], [v[1], v[2], v[3], v[4]]))
                .collect(),
            blend_gad: flag(s, 5410)?,
            extend_gad: flag(s, 5411)?,
            apply_future_gads: flag(s, 5413)?,
        }),
        11 => Action::ActiveCamera {
            actor_id: num(s, 5610)?,
        },
        13 => Action::Fov,
        17 => Action::MoveSpline,
        18 => Action::Rotate,
        19 => Action::FrameBufferEffect {
            effect: text(s, 5521)?,
            params: structs(s, 5522)?
                .iter()
                .map(|p| {
                    Ok(EffectParam {
                        name: text(p, 5523)?,
                        value: float(p, 5524)?,
                        curve_index: num(p, 5525)?,
                        vector_index: num(p, 5526)?,
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        },
        20 => Action::Shake(Shake {
            shake_type: num(s, 5600)?,
            seed: num(s, 5603)? as u64,
            frequency: float(s, 5604)?,
            noise_type: num(s, 5605)?,
            correlated: flag(s, 5606)?,
            roughness: float(s, 5607)?,
            ramp_in: float(s, 5608)?,
            ramp_out: float(s, 5609)?,
        }),
        23 => Action::SpokenLine(SpokenLine {
            vo_resref: text(s, 5562)?,
            vobank: text(s, 5563)?,
            text: talk(s, LINE_TALK)?,
            fa_head_move: num(s, 5564)?,
            no_vo_ingame: flag(s, 5565)?,
        }),
        24 => Action::JumpToCamera {
            camera: text(s, PARAM_NAME)?,
            default_camera: flag(s, 5570)?,
            henchman_camera: flag(s, 5571)?,
        },
        25 => Action::JumpToPlace {
            place: text(s, PARAM_NAME)?,
            look_at: text(s, 5580)?,
        },
        27 => Action::LinkToActor {
            target_id: num(s, 5630)?,
            node_id: num(s, 5631)?,
            target_is_crust: flag(s, 5636)?,
            use_offset: flag(s, 5637)?,
        },
        28 => Action::Headtrack {
            target_id: num(s, 5620)? as u64,
            speed: float(s, 5621)?,
            realign_start: flag(s, 5628)?,
            realign_cont: flag(s, 5629)?,
        },
        31 => Action::Sound {
            name: text(s, 5670)?,
        },
        32 => Action::ChangeVisibility {
            visible: num(s, 5680)? != 0,
        },
        41 => Action::DrawWeapon {
            main: flag(s, 5730)?,
            off: flag(s, 5731)?,
        },
        42 => Action::PlayMovie {
            name: text(s, 5740)?,
        },
        44 => Action::AnimateFace {
            text: talk(s, LINE_TALK)?,
            fa_head_move: num(s, 5564)?,
        },
        45 => Action::SetGore {
            amount: float(s, 5750)?,
        },
        33 => Action::Other {
            raw,
            class: "LightRadius",
        },
        34 => Action::Other {
            raw,
            class: "LightIntensity",
        },
        35 => Action::Other {
            raw,
            class: "LightColor",
        },
        36 => Action::Other {
            raw,
            class: "TogglePhysics",
        },
        38 => Action::Other {
            raw,
            class: "SnapToWalkmesh",
        },
        39 => Action::Other {
            raw,
            class: "OrientationFollowsCurve",
        },
        43 => Action::Other {
            raw,
            class: "AutoAdjustHeight",
        },
        46 => Action::SetFog(Fog {
            colour: s.get_vector3(FOG_COLOUR)?.unwrap_or_default(),
            intensity: float(s, FOG_INTENSITY)?,
            cap: float(s, FOG_CAP)?,
        }),
        47 => Action::Other {
            raw,
            class: "SkipMarker",
        },
        _ => Action::Unknown(raw),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plot::install::each_resource;

    #[test]
    fn a_stage_name_loses_its_extension_once() {
        assert_eq!(
            stage_resref("morrigan_main_outside_hut.stg"),
            "morrigan_main_outside_hut"
        );
        assert_eq!(stage_resref("cam.STG"), "cam");
        assert_eq!(stage_resref("plain"), "plain");
        assert_eq!(stage_resref(""), "");
        assert_eq!(stage_resref("x.stg.stg"), "x.stg");
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_cutscene_stage_loads() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir))
            .expect("indexing the install");
        let cut = aurora::filetype::from_extension("cut").expect("cut type");
        let stg = aurora::filetype::from_extension("stg").expect("stg type");
        let (mut referenced, mut places, mut cameras, mut failures) = (0, 0, 0, Vec::new());
        for (name, _) in names.iter().filter(|(_, t)| *t == cut) {
            let Ok(cutscene) = rm.get(name, cut).and_then(|d| Cutscene::parse(&d)) else {
                continue;
            };
            if cutscene.stage.is_empty() {
                continue;
            }
            referenced += 1;
            // The loader looks the stage up by this name, as the window does.
            match rm.get(&cutscene.stage, stg).and_then(|d| Stage::parse(&d)) {
                Ok(stage) => {
                    places += stage.places.len();
                    cameras += stage.cameras.len();
                }
                Err(e) => failures.push(format!("{name}: stage {}: {e:#}", cutscene.stage)),
            }
        }
        println!(
            "stages: {referenced} cutscenes name one; {places} places, {cameras} cameras; {} failed",
            failures.len()
        );
        for f in failures.iter().take(20) {
            println!("  failure: {f}");
        }
        assert!(referenced > 0, "no cutscene names a stage");
        assert!(failures.is_empty(), "stages that do not load: {failures:?}");
    }

    /// Every `.cut` of the install parses. Failures are grouped by their first error line, so a
    /// fault that many files share shows once with its count and the first file it hits.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_install_cutscene_parses() {
        let mut groups: std::collections::BTreeMap<String, (usize, String)> = Default::default();
        let mut total = 0;
        let Some(_) = each_resource("cut", |name, data| {
            total += 1;
            let parsed = data.and_then(|d| Cutscene::parse(&d));
            if let Err(e) = parsed {
                let line = format!("{e:#}");
                let line = line.lines().next().unwrap_or_default().to_string();
                let group = groups.entry(line).or_insert((0, name.to_string()));
                group.0 += 1;
            }
        }) else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let failed: usize = groups.values().map(|g| g.0).sum();
        println!(
            "cutscenes {total}: {failed} fail to parse, in {} kinds",
            groups.len()
        );
        for (kind, (count, first)) in &groups {
            println!("  {count} x {kind} (first: {first})");
        }
        assert!(failed == 0, "cutscenes that do not parse: {groups:?}");
    }

    /// The Tainted Mirror's cutscene, the one the mirror's plot starts mid-game, parses.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn tainted_mirror_cutscene_parses() {
        let mut found = None;
        each_resource("cut", |name, data| {
            if name.eq_ignore_ascii_case("bed110cs_tainted_mirror") {
                found = Some(data.and_then(|d| Cutscene::parse(&d)));
            }
        });
        let cut = found
            .expect("the install has bed110cs_tainted_mirror.cut")
            .expect("the cutscene parses");
        println!(
            "bed110cs_tainted_mirror: {:.1} s, {} actors, stage {:?}, end script {:?}",
            cut.duration,
            cut.actors.len(),
            cut.stage,
            cut.end_script
        );
        for actor in &cut.actors {
            println!(
                "  actor name {:?} mapping {:?} creature {:?} origin {:?} tracks {}",
                actor.name,
                actor.mapping_tag,
                actor.creature,
                actor.origin_pos,
                actor.tracks.len()
            );
        }
        assert!(!cut.actors.is_empty());
    }

    fn k(time: f32, value: f32) -> Key {
        Key { time, value }
    }

    fn track(action: Action, start: f32, stop: f32, keys: &[Key]) -> Track {
        Track {
            raw_type: 0,
            action,
            start,
            stop,
            category: 0,
            curves: vec![Curve {
                base: 0.0,
                keys: keys.to_vec(),
                transitions: Vec::new(),
            }],
        }
    }

    /// A camera whose FOV changes at 0.5 and 2.5 and which moves from 1 to 4, and an actor who
    /// animates from 1 to 2 and speaks from 2 until the end.
    fn sample() -> Cutscene {
        let camera = Actor {
            name: "Primary Camera".into(),
            tracks: vec![
                track(Action::Fov, 0.0, UNBOUNDED, &[k(0.5, 45.0), k(2.5, 30.0)]),
                track(Action::MoveSpline, 1.0, 4.0, &[]),
            ],
            ..Default::default()
        };
        let alistair = Actor {
            name: "gen00fl_alistair".into(),
            tracks: vec![
                track(
                    Action::Animation(Animation {
                        name: "mh.po_body_02__1".into(),
                        ..Default::default()
                    }),
                    1.0,
                    2.0,
                    &[],
                ),
                track(
                    Action::SpokenLine(SpokenLine {
                        vo_resref: "alistair_main".into(),
                        ..Default::default()
                    }),
                    2.0,
                    UNBOUNDED,
                    &[],
                ),
            ],
            ..Default::default()
        };
        Cutscene {
            duration: 5.0,
            actors: vec![camera, alistair],
            ..Default::default()
        }
    }

    fn summary(events: &[Event<'_>]) -> Vec<(f32, String, EventKind)> {
        events
            .iter()
            .map(|e| (e.time, e.actor.name.clone(), e.kind))
            .collect()
    }

    #[test]
    fn animation_track_maps_cut_time_to_weight_and_clip_time() {
        let anim = Action::Animation(Animation {
            speed: 2.0,
            start_offset: 0.5,
            ..Default::default()
        });
        // Weight curve: 0 at t=1 rising to 100 at t=3.
        let t = track(anim, 1.0, 3.0, &[k(1.0, 0.0), k(3.0, 100.0)]);
        let s = t.animation_at(2.0).unwrap();
        assert!((s.weight - 0.5).abs() < 1e-6);
        assert!((s.clip_time - (2.0 * 1.0 + 0.5)).abs() < 1e-6);
        // Past the end the local time stops 0.001 s short of the track's length.
        let end = t.animation_at(9.0).unwrap();
        assert_eq!(end.weight, 1.0);
        assert!((end.clip_time - (2.0 * 1.999 + 0.5)).abs() < 1e-5);
        // Before the start the clip is at its offset.
        assert!((t.animation_at(0.0).unwrap().clip_time - 0.5).abs() < 1e-6);
        assert!(track(Action::Fov, 0.0, 1.0, &[])
            .animation_at(0.5)
            .is_none());
    }

    #[test]
    fn linked_animation_uses_the_authored_movement_phase() {
        let anim = Action::Animation(Animation {
            speed: 9.0,
            start_offset: 0.5,
            link_to_movement: 2.0,
            movement_phase: vec![0.0, 0.75, 0.85],
            ..Default::default()
        });
        let track = track(anim, 1.0, 3.0, &[]);
        assert!((track.animation_at(1.0 + 0.033333 * 1.5).unwrap().clip_time - 2.1).abs() < 1e-5);
        assert!((track.animation_at(1.5).unwrap().clip_time - 2.2).abs() < 1e-5);
    }

    #[test]
    fn gad_samples_translation_and_the_short_rotation_arc() {
        let animation = Animation {
            gad_positions: vec![(0.0, [0.0; 3]), (2.0, [2.0, 4.0, 6.0])],
            gad_rotations: vec![(0.0, [0.0, 0.0, 0.0, 1.0]), (2.0, [0.0, 0.0, 0.0, -1.0])],
            ..Default::default()
        };
        let (position, rotation) = animation.gad_at(1.0).unwrap();
        assert_eq!(position, [1.0, 2.0, 3.0]);
        assert_eq!(rotation, [0.0, 0.0, 0.0, 1.0]);
        assert!(Animation::default().gad_at(1.0).is_none());
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn harrowing_hero_has_authored_gad_toward_the_bowl() {
        let path = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&path).unwrap();
        let ty = aurora::filetype::from_extension("cut").unwrap();
        let cut = Cutscene::parse(&rm.get("bhm500cs_harrowing", ty).unwrap()).unwrap();
        let actor = cut
            .actors
            .iter()
            .find(|a| a.mapping_tag == "PLAYER")
            .unwrap();
        let anim = actor
            .tracks
            .iter()
            .find_map(|t| match &t.action {
                Action::Animation(anim)
                    if anim.play_gad && anim.name.starts_with("cs_player.harrow") =>
                {
                    Some(anim)
                }
                _ => None,
            })
            .unwrap();
        let (start, _) = anim.gad_at(0.0).unwrap();
        let (toward_bowl, _) = anim.gad_at(44.0).unwrap();
        assert!(start.iter().all(|v| v.abs() < 0.01));
        assert!(toward_bowl[1] > 5.0, "{toward_bowl:?}");
    }

    #[test]
    fn curve_holds_before_and_after_keys_and_interpolates() {
        let c = Curve {
            base: 9.0,
            keys: vec![k(1.0, 10.0), k(3.0, 30.0)],
            transitions: Vec::new(),
        };
        assert_eq!(c.value_at(0.0), 10.0);
        assert_eq!(c.value_at(1.0), 10.0);
        assert_eq!(c.value_at(2.0), 20.0);
        assert_eq!(c.value_at(3.0), 30.0);
        assert_eq!(c.value_at(9.0), 30.0);
        let flat = Curve {
            base: 4.0,
            ..Default::default()
        };
        assert_eq!(flat.value_at(7.0), 4.0);
    }

    /// A segment from (0, 0) to (1, 1) of the given kind, with the controls as given.
    fn segment(kind: u8, c1: (f32, f32), c2: (f32, f32)) -> Curve {
        Curve {
            base: 0.0,
            keys: vec![k(0.0, 0.0), k(1.0, 1.0)],
            transitions: vec![Transition {
                kind,
                control1: Key {
                    time: c1.0,
                    value: c1.1,
                },
                control2: Key {
                    time: c2.0,
                    value: c2.1,
                },
            }],
        }
    }

    #[test]
    fn bezier_segment_is_eased_and_symmetric() {
        // Controls at (0.5, 0) and (0.5, 1): an S curve through (0.5, 0.5).
        let c = segment(TRANSITION_BEZIER, (0.5, 0.0), (0.5, 1.0));
        assert!((c.value_at(0.5) - 0.5).abs() < 1e-4);
        let (lo, hi) = (c.value_at(0.25), c.value_at(0.75));
        assert!(lo < 0.25 && hi > 0.75, "ease in and out: {lo} {hi}");
        assert!((lo + hi - 1.0).abs() < 1e-4);
        assert_eq!(c.value_at(0.0), 0.0);
        assert_eq!(c.value_at(1.0), 1.0);
    }

    #[test]
    fn bezier_value_is_the_curve_at_its_parameter() {
        // The curve point at s = 0.3, looked up by its time, gives back its value.
        let (c1, c2) = ((0.2, 0.0), (0.9, 1.0));
        let c = segment(TRANSITION_BEZIER, c1, c2);
        let xs = [0.0, c1.0, c2.0, 1.0];
        let ys = [0.0, c1.1, c2.1, 1.0];
        let s = 0.3_f32;
        let (x, y) = (bernstein(xs, s), bernstein(ys, s));
        assert!((c.value_at(x) - y).abs() < 1e-4, "{} vs {y}", c.value_at(x));
    }

    #[test]
    fn bezier_with_evenly_spaced_controls_is_linear_in_time() {
        // The controls at a third and two thirds of the time, with the values of a line.
        let c = segment(
            TRANSITION_BEZIER,
            (1.0 / 3.0, 1.0 / 3.0),
            (2.0 / 3.0, 2.0 / 3.0),
        );
        for t in [0.1_f32, 0.4, 0.5, 0.8] {
            assert!(
                (c.value_at(t) - t).abs() < 1e-4,
                "at {t}: {}",
                c.value_at(t)
            );
        }
    }

    #[test]
    fn slope_is_the_derivative_of_the_segment() {
        // Linear: the slope is the rise over the span.
        let lin = Curve {
            base: 0.0,
            keys: vec![k(1.0, 2.0), k(3.0, 10.0)],
            transitions: vec![Transition {
                kind: TRANSITION_LINEAR,
                ..Default::default()
            }],
        };
        assert!((lin.slope_at(2.0) - 4.0).abs() < 1e-5);
        assert!(
            (lin.slope_at(0.0) - 4.0).abs() < 1e-5,
            "held end segments keep their slope"
        );
        // Hold: no slope.
        let hold = Curve {
            transitions: vec![Transition {
                kind: TRANSITION_HOLD,
                ..Default::default()
            }],
            ..lin.clone()
        };
        assert_eq!(hold.slope_at(2.0), 0.0);
        // Bezier with evenly spaced controls: the slope is the finite difference of the value.
        let bez = segment(TRANSITION_BEZIER, (1.0 / 3.0, 0.0), (2.0 / 3.0, 1.0));
        let (t, h) = (0.4_f32, 1e-3_f32);
        let numeric = (bez.value_at(t + h) - bez.value_at(t - h)) / (2.0 * h);
        assert!(
            (bez.slope_at(t) - numeric).abs() < 1e-2,
            "{} vs {numeric}",
            bez.slope_at(t)
        );
        assert_eq!(Curve::default().slope_at(0.5), 0.0);
    }

    #[test]
    fn events_window_is_half_open_and_time_ordered() {
        let cut = sample();
        assert_eq!(
            summary(&cut.events_at(1.0, 2.0)),
            vec![
                (1.0, "Primary Camera".into(), EventKind::Start),
                (1.0, "gen00fl_alistair".into(), EventKind::Start),
            ]
        );
        // The animation stops at 2, which opens this window, and the speech starts there too.
        // The camera's move stops at 4, which is outside.
        assert_eq!(
            summary(&cut.events_at(2.0, 4.0)),
            vec![
                (2.0, "gen00fl_alistair".into(), EventKind::Stop),
                (2.0, "gen00fl_alistair".into(), EventKind::Start),
                (
                    2.5,
                    "Primary Camera".into(),
                    EventKind::Key { curve: 0, index: 1 }
                ),
            ]
        );
        // The move stops at 4, which opens this window.
        assert_eq!(
            summary(&cut.events_at(4.0, 4.5)),
            vec![(4.0, "Primary Camera".into(), EventKind::Stop)]
        );
    }

    #[test]
    fn consecutive_windows_cover_every_event_once() {
        let cut = sample();
        let all = cut.events_at(0.0, 10.0).len();
        let mut stitched = 0;
        let mut t = 0.0;
        while t < 10.0 {
            stitched += cut.events_at(t, t + 0.5).len();
            t += 0.5;
        }
        // Starts 0, 1, 2 and 1 (the move, the animation and the speech), keys 0.5 and 2.5, stops
        // at 2 (animation) and 4 (move). The FOV and the speech never stop.
        assert_eq!(all, 8);
        assert_eq!(stitched, all);
    }

    #[test]
    fn unbounded_stop_is_not_an_event() {
        let cut = sample();
        let stops: Vec<f32> = cut
            .events_at(0.0, 1.0e10)
            .iter()
            .filter(|e| e.kind == EventKind::Stop)
            .map(|e| e.time)
            .collect();
        assert_eq!(stops, vec![2.0, 4.0]);
    }

    fn describe(name: &str, cut: &Cutscene) -> String {
        let mut out = format!(
            "{name}: area {:?}, {:.2}s, {} actors, {} resources\n",
            cut.area,
            cut.duration,
            cut.actors.len(),
            cut.resources.len()
        );
        for actor in cut.actors.iter().take(3) {
            out.push_str(&format!(
                "  actor {:?} model {:?} creature {:?}, {} tracks\n",
                actor.name,
                actor.model,
                actor.creature,
                actor.tracks.len()
            ));
            for t in actor.tracks.iter().take(4) {
                out.push_str(&format!(
                    "    {} {:?} {:.2}..{:.2} curves {} keys {}\n",
                    t.raw_type,
                    t.action,
                    t.start,
                    t.stop,
                    t.curves.len(),
                    t.curves.iter().map(|c| c.keys.len()).sum::<usize>()
                ));
            }
        }
        out
    }

    /// Per track type: the number of tracks, of curves and of keys.
    #[derive(Default)]
    struct Histogram(std::collections::BTreeMap<u8, (usize, usize, usize)>);

    impl Histogram {
        fn add(&mut self, cut: &Cutscene) {
            for actor in &cut.actors {
                for t in &actor.tracks {
                    let e = self.0.entry(t.raw_type).or_default();
                    e.0 += 1;
                    e.1 += t.curves.len();
                    e.2 += t.curves.iter().map(|c| c.keys.len()).sum::<usize>();
                }
            }
        }
    }

    /// The frame buffer effects (type 19) the install's `.cut` files use, by name (pass 78 census of what is played).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn frame_buffer_effects_in_install() {
        let mut names: std::collections::BTreeMap<String, usize> = Default::default();
        // The cuts with the rarer colour and motion effects (pass 670: where `da_hsvmatrix` is played)
        let mut rare: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        each_resource("cut", |name, data| {
            let cut = Cutscene::parse(&data.unwrap()).unwrap();
            for t in cut.actors.iter().flat_map(|a| &a.tracks) {
                if let Action::FrameBufferEffect { effect, .. } = &t.action {
                    *names.entry(effect.clone()).or_default() += 1;
                    if effect == "da_hsvmatrix" || effect == "da_motionblur" {
                        let at = rare.entry(effect.clone()).or_default();
                        if !at.iter().any(|n| n == name) {
                            at.push(name.to_string());
                        }
                    }
                }
            }
        });
        println!("frame buffer effects in .cut files: {names:?}");
        println!("cuts with da_hsvmatrix / da_motionblur: {rare:?}");
    }

    /// Pass 771: the nodes the link tracks (type 27) name, and how many use the offset, across the install's `.cut` files.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn link_nodes_in_install() {
        let mut nodes: std::collections::BTreeMap<(i64, bool, bool), usize> = Default::default();
        each_resource("cut", |_, data| {
            for actor in data
                .and_then(|d| Cutscene::parse(&d))
                .unwrap_or_default()
                .actors
            {
                for track in actor.tracks {
                    if let Action::LinkToActor {
                        node_id,
                        use_offset,
                        target_is_crust,
                        ..
                    } = track.action
                    {
                        *nodes
                            .entry((node_id, use_offset, target_is_crust))
                            .or_default() += 1;
                    }
                }
            }
        });
        println!("link nodes (node, use_offset, target_is_crust): {nodes:?}");
    }

    /// Pass 771: for each embedded line cut, whether its stage (`Cutscene::stage`, `stage_resref`) loads and has the stage
    /// camera its active camera jumps to; and the stage names the line cuts use.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn line_cut_stage_cameras_resolve_in_install() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).expect("index");
        let stg = aurora::filetype::from_extension("stg").expect("stg type");
        let mut stages: std::collections::BTreeMap<String, (usize, bool)> = Default::default();
        let (mut lines, mut no_stage, mut found, mut missing, mut no_jump) = (0, 0, 0, 0, 0);
        let (mut same, mut no_places) = (0, 0);
        let mut missed: std::collections::BTreeMap<String, usize> = Default::default();
        each_resource("dlg", |_, data| {
            let cuts = data.and_then(|d| embedded_line_cutscenes(&Gff4::parse(d)?));
            for (_, cut) in cuts.unwrap_or_default() {
                lines += 1;
                if cut.stage.is_empty() {
                    no_stage += 1;
                    continue;
                }
                let stage = rm
                    .get(&stage_resref(&cut.stage), stg)
                    .and_then(|d| crate::cutscene::stage::Stage::parse(&d))
                    .ok();
                let entry = stages.entry(cut.stage.clone()).or_default();
                entry.0 += 1;
                entry.1 = stage.is_some();
                let shot = cut.line_shot();
                if shot.camera.is_empty() {
                    no_jump += 1;
                    continue;
                }
                // The stage camera by its name, else the camera the place of that name carries (`StagePlace::tag`)
                let resolved = stage.as_ref().and_then(|s| {
                    s.camera(&shot.camera).or_else(|| {
                        let tag = &s
                            .places
                            .iter()
                            .find(|p| p.name.eq_ignore_ascii_case(&shot.camera))?
                            .tag;
                        s.camera(tag)
                    })
                });
                match (resolved, shot.place.as_ref()) {
                    (Some(c), Some(place)) => {
                        found += 1;
                        let d = (0..3)
                            .map(|i| (c.position[i] - place.position[i]).abs())
                            .fold(0.0, f32::max);
                        if d < 1e-3 {
                            same += 1;
                        }
                    }
                    (None, _) => {
                        missing += 1;
                        *missed
                            .entry(format!("{}:{}", cut.stage, shot.camera))
                            .or_default() += 1;
                    }
                    (_, None) => no_places += 1,
                }
            }
        });
        println!("line cuts {lines}: no stage {no_stage}, camera found {found} (final place equals the stage camera: {same}), missing {missing}, no jump {no_jump}, no speaker places {no_places}");
        let mut by_count: Vec<_> = stages.iter().collect();
        by_count.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
        for (name, (n, loads)) in by_count.iter().take(12) {
            println!("stage {name}: {n} cuts, loads {loads}");
        }
        let mut m: Vec<_> = missed.iter().collect();
        m.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        for (k, n) in m.iter().take(12) {
            println!("missing {k}: {n}");
        }
    }

    /// The stage cameras the embedded line cuts name (`LineShot::camera`), by name (pass 78 census).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn line_cut_camera_names_in_install() {
        let mut names: std::collections::BTreeMap<String, usize> = Default::default();
        each_resource("dlg", |_, data| {
            let cuts = data.and_then(|d| embedded_cutscenes(&Gff4::parse(d)?));
            for cut in cuts.unwrap_or_default() {
                *names.entry(cut.line_shot().camera).or_default() += 1;
            }
        });
        println!("line cut cameras: {names:?}");
    }

    /// The depth of field the embedded line cuts ask for (`LineShot::dof`): how many, and the narrowest focal ranges
    /// (focus - radius .. focus + radius) with the conversation and line (pass 78 census).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn line_cut_depth_of_field_in_install() {
        let mut all: Vec<(f32, [f32; 5], String, usize)> = Vec::new();
        let mut lines = 0;
        each_resource("dlg", |name, data| {
            let cuts = data.and_then(|d| embedded_line_cutscenes(&Gff4::parse(d)?));
            for (line, cut) in cuts.unwrap_or_default() {
                lines += 1;
                if let Some(d) = cut.line_shot().dof {
                    all.push((d[1], d, name.to_string(), line));
                }
            }
        });
        all.sort_by(|a, b| a.0.total_cmp(&b.0));
        println!("line cuts {lines}, with dof {}", all.len());
        for (_, d, name, line) in all.iter().take(12) {
            println!("narrow: {name} line {line}: {d:?}");
        }
        let narrow = all.iter().filter(|a| a.0 < 2.0).count();
        println!("focal radius under 2 m: {narrow}");
    }

    /// Pass 666: how many line cuts switch cameras while the line plays (`Cutscene::line_shots` of more than one), and
    /// the first few with their times and cameras.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn line_cuts_that_switch_cameras_in_install() {
        let (mut lines, mut switching, mut differ) = (0, 0, 0);
        each_resource("dlg", |name, data| {
            let cuts = data.and_then(|d| embedded_line_cutscenes(&Gff4::parse(d)?));
            for (line, cut) in cuts.unwrap_or_default() {
                lines += 1;
                let shots = cut.line_shots();
                if shots.len() > 1 {
                    switching += 1;
                    if shots[1].1 != shots[0].1 {
                        differ += 1;
                    }
                    if switching <= 8 {
                        let at: Vec<_> =
                            shots.iter().map(|(t, s)| (*t, s.camera.as_str())).collect();
                        println!("{name} line {line}: {at:?}");
                    }
                }
            }
        });
        println!(
            "line cuts {lines}, switching cameras {switching}, the second shot differs {differ}"
        );
    }

    /// Cutscenes whose last spoken line starts within `LATE` seconds of the run time, so that its voice-over (a few
    /// seconds) outlasts the cut (pass 78: the exe holds the end for it, `0x7cd290`).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn cutscenes_whose_last_line_is_near_the_end_in_install() {
        const LATE: f32 = 1.5;
        let (mut total, mut late) = (0, Vec::new());
        each_resource("cut", |name, data| {
            let cut = Cutscene::parse(&data.unwrap()).unwrap();
            let last = cut
                .actors
                .iter()
                .flat_map(|a| &a.tracks)
                .filter(|t| matches!(&t.action, Action::SpokenLine(l) if !l.no_vo_ingame && !l.vobank.is_empty()))
                .map(|t| t.start)
                .fold(None, |m: Option<f32>, s| Some(m.map_or(s, |m| m.max(s))));
            if let Some(last) = last {
                total += 1;
                if cut.duration - last < LATE {
                    late.push(format!("{name} {:.1}/{:.1}", last, cut.duration));
                }
            }
        });
        println!(
            "cuts with a voiced line {total}, last line within {LATE} s of the end {}",
            late.len()
        );
        for l in late.iter().take(50) {
            println!("late: {l}");
        }
    }

    /// Value ranges of the FOV, light and shake tracks, and the animation names, over the install.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn track_value_ranges_in_install() {
        let mut ranges: std::collections::BTreeMap<u8, (f32, f32, usize)> = Default::default();
        let (mut anims, mut suffixed, mut zero_speed, mut offsets) = (0, 0, 0, 0);
        let mut speeds = (f32::MAX, f32::MIN);
        let mut stop_before_start = 0;
        let mut names = std::collections::BTreeSet::new();
        each_resource("cut", |_, data| {
            let cut = Cutscene::parse(&data.unwrap()).unwrap();
            for t in cut.actors.iter().flat_map(|a| &a.tracks) {
                if t.stop < t.start {
                    stop_before_start += 1;
                }
                if let Action::Animation(a) = &t.action {
                    anims += 1;
                    suffixed += usize::from(a.name.contains("__"));
                    zero_speed += usize::from(a.speed == 0.0);
                    offsets += usize::from(a.start_offset != 0.0);
                    speeds = (speeds.0.min(a.speed), speeds.1.max(a.speed));
                }
                if let Action::Animation(a) = &t.action {
                    names.insert(a.name.to_ascii_lowercase());
                }
                if matches!(t.raw_type, 4 | 13 | 33 | 34 | 35 | 46 | 20) {
                    let e = ranges.entry(t.raw_type).or_insert((f32::MAX, f32::MIN, 0));
                    for k in t.curves.iter().flat_map(|c| &c.keys) {
                        e.0 = e.0.min(k.value);
                        e.1 = e.1.max(k.value);
                        e.2 += 1;
                    }
                }
            }
        });
        let mut anis = std::collections::BTreeSet::new();
        each_resource("ani", |name, _| {
            anis.insert(name.to_ascii_lowercase());
        });
        let exact = names.iter().filter(|n| anis.contains(*n)).count();
        let stripped = names
            .iter()
            .filter(|n| !anis.contains(*n))
            .filter(|n| n.rsplit_once("__").is_some_and(|(b, _)| anis.contains(b)))
            .count();
        println!(
            "distinct animation names {}: {exact} exist as .ani as written, {stripped} only without \
             the `__N` suffix, {} neither",
            names.len(),
            names.len() - exact - stripped
        );
        println!("track value ranges (type: min, max, keys): {ranges:?}");
        println!(
            "animations {anims}: {suffixed} with `__`, {zero_speed} speed 0, {offsets} with a start \
             offset, speed range {speeds:?}; tracks with stop < start: {stop_before_start}"
        );
    }

    /// Voice-over banks named by the cutscenes' spoken lines.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn spoken_line_banks_in_install() {
        let mut banks: std::collections::BTreeMap<String, (usize, String, u32)> =
            Default::default();
        let (mut lines, mut empty_bank, mut empty_resref) = (0, 0, 0);
        each_resource("cut", |name, data| {
            let cut = Cutscene::parse(&data.unwrap()).unwrap();
            for t in cut.actors.iter().flat_map(|a| &a.tracks) {
                if let Action::SpokenLine(l) = &t.action {
                    lines += 1;
                    empty_bank += usize::from(l.vobank.is_empty());
                    empty_resref += usize::from(l.vo_resref.is_empty());
                    let e = banks.entry(l.vobank.clone()).or_insert((
                        0,
                        format!("{name}:{}", l.vo_resref),
                        l.text.strref,
                    ));
                    e.0 += 1;
                }
            }
        });
        println!(
            "spoken lines {lines}: {empty_bank} without a bank, {empty_resref} without a resref"
        );
        for (bank, (n, example, strref)) in banks.iter().take(400) {
            println!("bank {bank:?}: {n} lines, e.g. {example} strref {strref}");
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn parse_every_cutscene_in_install() {
        let (mut files, mut actors, mut tracks, mut failures) = (0, 0, 0, Vec::new());
        let mut hist = Histogram::default();
        let mut examples = String::new();
        let total = each_resource("cut", |name, data| {
            match data.and_then(|d| Cutscene::parse(&d)) {
                Ok(cut) => {
                    files += 1;
                    actors += cut.actors.len();
                    tracks += cut.actors.iter().map(|a| a.tracks.len()).sum::<usize>();
                    hist.add(&cut);
                    if matches!(
                        name,
                        "100082_morrigan_enters" | "den600cs_landsmeet_opening"
                    ) {
                        examples.push_str(&describe(name, &cut));
                    }
                }
                Err(e) => failures.push(format!("{name}: {e}")),
            }
        });
        let Some(total) = total else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        println!(
            "CUT: {total} resources, {files} parsed, {} failed; {actors} actors, {tracks} tracks",
            failures.len()
        );
        for f in failures.iter().take(20) {
            println!("  failure: {f}");
        }
        println!("track types: type (tracks, curves, keys) name");
        for (ty, (n, c, k)) in &hist.0 {
            println!("  {ty:>3} ({n}, {c}, {k})");
        }
        print!("examples:\n{examples}");

        let (mut dlg_files, mut dlg_cuts, mut dlg_failures) = (0, 0, Vec::new());
        let mut dlg_hist = Histogram::default();
        each_resource("dlg", |name, data| {
            let parsed = data.and_then(|d| embedded_cutscenes(&Gff4::parse(d)?));
            match parsed {
                Ok(cuts) => {
                    dlg_files += usize::from(!cuts.is_empty());
                    dlg_cuts += cuts.len();
                    for cut in &cuts {
                        dlg_hist.add(cut);
                    }
                }
                Err(e) => dlg_failures.push(format!("{name}: {e}")),
            }
        });
        println!(
            "DLG embedded: {dlg_cuts} cutscenes in {dlg_files} conversations, {} failed",
            dlg_failures.len()
        );
        for f in dlg_failures.iter().take(20) {
            println!("  failure: {f}");
        }
        println!("embedded track types: type (tracks, curves, keys)");
        for (ty, (n, c, k)) in &dlg_hist.0 {
            println!("  {ty:>3} ({n}, {c}, {k})");
        }

        let (mut stages, mut stage_places, mut stage_cameras, mut stage_failures) =
            (0, 0, 0, Vec::new());
        each_resource("stg", |name, data| {
            match data.and_then(|d| Stage::parse(&d)) {
                Ok(stage) => {
                    stages += 1;
                    stage_places += stage.places.len();
                    stage_cameras += stage.cameras.len();
                }
                Err(e) => stage_failures.push(format!("{name}: {e}")),
            }
        });
        println!(
            "STG: {stages} stages parsed, {} failed; {stage_places} places, {stage_cameras} cameras",
            stage_failures.len()
        );
        for f in stage_failures.iter().take(20) {
            println!("  failure: {f}");
        }

        assert!(failures.is_empty());
        assert!(dlg_failures.is_empty());
        assert!(stage_failures.is_empty());
        assert!(files > 0);
    }

    /// A line cut's shot is its active camera's stage camera and `da_dof`, read at the cut's start.
    #[test]
    fn a_line_shot_is_the_active_cameras() {
        let camera = |id: i64, name: &str, stage: &str, focus: f32| Actor {
            name: name.to_owned(),
            id,
            tracks: vec![
                track(
                    Action::JumpToCamera {
                        camera: stage.to_owned(),
                        default_camera: false,
                        henchman_camera: false,
                    },
                    0.0,
                    0.0,
                    &[],
                ),
                track(
                    Action::FrameBufferEffect {
                        effect: "da_dof".to_owned(),
                        params: vec![
                            EffectParam {
                                name: "FocusDistance".to_owned(),
                                value: focus,
                                curve_index: -1,
                                vector_index: -1,
                            },
                            EffectParam {
                                name: "FocalRadius".to_owned(),
                                value: 0.1,
                                curve_index: -1,
                                vector_index: -1,
                            },
                        ],
                    },
                    0.0,
                    1e10,
                    &[],
                ),
            ],
            ..Actor::default()
        };
        let master = Actor {
            name: "MASTER".to_owned(),
            tracks: vec![
                track(Action::ActiveCamera { actor_id: 5 }, 3.1, 3.1, &[]),
                track(Action::ActiveCamera { actor_id: 6 }, 4.2, 4.2, &[]),
                track(Action::ActiveCamera { actor_id: 3 }, 0.0, 0.0, &[]),
            ],
            ..Actor::default()
        };
        let cut = Cutscene {
            actors: vec![
                master,
                camera(3, "Primary Camera", "cam_wide", 3.0),
                camera(5, "Secondary Camera", "actor1", 2.0),
                Actor {
                    id: 6,
                    name: "Wide Camera".to_owned(),
                    ..Actor::default()
                },
            ],
            ..Cutscene::default()
        };
        let shot = cut.line_shot();
        assert_eq!(shot.camera, "cam_wide");
        assert_eq!(shot.dof, Some([3.0, 0.1, 1.0, 1.0, 1.0]));
        assert_eq!(Cutscene::default().line_shot(), LineShot::default());
        // The second `ActiveCamera` (3.1 s) is the next shot, in time order
        let shots = cut.line_shots();
        assert_eq!(shots.len(), 3);
        assert_eq!((shots[0].0, shots[0].1.camera.as_str()), (0.0, "cam_wide"));
        assert_eq!((shots[1].0, shots[1].1.camera.as_str()), (3.1, "actor1"));
        assert_eq!(shots[1].1.dof, Some([2.0, 0.1, 1.0, 1.0, 1.0]));
        assert!(shots[2].1.dof.is_none());
        let active = cut.active_camera(4.2).unwrap();
        assert_eq!(active.id, 6);
        assert!(cut.depth_of_field(active, 4.2).is_none());
    }

    /// What a conversation line's embedded cut holds, for a few conversations of the install.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn embedded_line_cut_contents() {
        each_resource("dlg", |name, data| {
            if !matches!(name, "epi_guard" | "arl100cr_despmerch") {
                return;
            }
            let cuts = embedded_line_cutscenes(&Gff4::parse(data.unwrap()).unwrap()).unwrap();
            for (line, cut) in cuts.iter().take(3) {
                println!("line {line}: {}", describe(name, cut));
                for t in cut.actors.iter().flat_map(|a| &a.tracks) {
                    if let Action::FrameBufferEffect { effect, params } = &t.action {
                        println!(
                            "  fx {effect} {:.2}..{:.2} {params:?} curves {:?}",
                            t.start,
                            t.stop,
                            t.curves
                                .iter()
                                .map(|c| c
                                    .keys
                                    .iter()
                                    .map(|k| (k.time, k.value))
                                    .collect::<Vec<_>>())
                                .collect::<Vec<_>>()
                        );
                    }
                }
            }
            let mut hist = Histogram::default();
            for (_, cut) in &cuts {
                hist.add(cut);
            }
            println!("{name}: {} cuts, track types {:?}", cuts.len(), hist.0);
        });
    }
}
