//! Locomotion, poses and the animation of the models.
//!
//! `update_locomotion` moves the hero along its walk and run stride and blends the idle into them.
//! `move_models` places the objects' models at their transforms, `pose_models` poses every creature
//! each frame (combat stances, ambient idles, speaking faces, the layers over the idle), and
//! `layered_palette` builds the skin palette of a creature's layers. `animate_placeables` plays the
//! placeables' open and close animations and keeps their boxes that block walks and sight
//! (`set_placeable_boxes`, `placeable_door`, `placeable_blocks`). `draw_weapons` sheathes and draws
//! the weapons of a creature.

use dragonage::det::HashMap;
use dragonage::physics::STEP_UP;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Arc, Mutex, OnceLock};

use dragonage::actions::Body;
use dragonage::facefx::{Actor, BoneDelta};
use dragonage::frame_effects::FrameEffect;
use dragonage::game_state::{PlayKind, SoundRequest};
use glam::{Mat4, Quat, Vec3};
use nwscript::ObjectId;
use render::anim_dragonage::{
    death_root_pose, locomotion_root_pose, stationary_root_pose, AnimData, Mat4 as Bone,
    RootPose, Skeleton, SkinPlan, MAT4_IDENTITY,
};
use viewer::assets;
use viewer::profile;
use viewer::scene::{node_local, Animation, Scene};
use viewer::window::Live;

use crate::anim_events;
use crate::area_scene::InstanceKind;
use crate::conversation_camera;

use super::{
    Acting, Gait, PlaceableBox, Play, Tracked, View, BLEND_SECONDS, MID_POSE, NEAR_POSE,
    RUN_STRIDE, WALK_STRIDE,
};

/// `value` moved towards `target` by at most `step`: how a blend weight follows its target over a
/// frame, with `step` the frame time over the blend time.
pub(super) fn approach(value: f32, target: f32, step: f32) -> f32 {
    value + (target - value).clamp(-step, step)
}

/// The acting of a creature that is dead when its area loads. It starts with its `die` already played out, so it is
/// in the `dieloop` (the same pose a creature that dies in play is left in); with no loop, the `die`'s last frame is held.
pub(super) fn dead_on_load_acting(
    now: f32,
    die: Arc<AnimData>,
    looped: Option<Arc<AnimData>>,
) -> Acting {
    let mut acting = Acting::new(now - die.duration, vec![(die, 1.0)]);
    acting.after = looped;
    acting.hold = true;
    acting.dying = true;
    acting
}

/// Frames between samples of a posed model at distance `metres` from the eye.
pub(super) fn pose_interval(metres: f32) -> u64 {
    if metres < NEAR_POSE {
        1
    } else if metres < MID_POSE {
        2
    } else {
        4
    }
}

/// Whether a pose last sampled at frame `posed_at` (None: never) is sampled again at `frame`, when
/// its distance sets an interval of `interval` frames. Each pose samples on its own phase of the
/// interval (`phase`, its creature's first pose), so the far poses spread over the frames rather than all falling on
/// every fourth one. A pose skipped while out of view keeps its old frame, so it is sampled on its
/// first frame back (twice the interval or more), at the clock of that frame.
pub(super) fn sampled_by_interval(
    posed_at: Option<u64>,
    frame: u64,
    interval: u64,
    phase: u64,
) -> bool {
    posed_at.is_none_or(|at| {
        let elapsed = frame.saturating_sub(at);
        elapsed >= 2 * interval || (elapsed >= 1 && (frame + phase).is_multiple_of(interval))
    })
}

/// `value` taken modulo the clip's `duration`, or zero for a clip with none.
pub(super) fn wrap(value: f32, duration: f32) -> f32 {
    if duration > 0.0 {
        value.rem_euclid(duration)
    } else {
        0.0
    }
}

/// The eyelid bones of a head skeleton (the human head's `eyeBlink_*` and `lowLid_*`).
const EYELID_BONES: [&str; 4] = [
    "eyeblink_left",
    "eyeblink_right",
    "lowlid_left",
    "lowlid_right",
];

/// Whether a skeleton has eyelid bones. The idle blink plays only on these.
pub(super) fn has_eyelids(skeleton: &Skeleton) -> bool {
    skeleton
        .nodes
        .iter()
        .any(|n| EYELID_BONES.iter().any(|b| n.name.eq_ignore_ascii_case(b)))
}

/// The clip time the harness forces on every blink (`ORIGINS_BLINK_AT` held, `ORIGINS_BLINK_PLAY`
/// running from that time with `elapsed`), if either is set.
fn harness_blink_time(elapsed: f32) -> Option<f32> {
    static AT: OnceLock<(Option<f32>, Option<f32>)> = OnceLock::new();
    let (held, play) = *AT.get_or_init(|| {
        let read = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<f32>().ok());
        (read("ORIGINS_BLINK_AT"), read("ORIGINS_BLINK_PLAY"))
    });
    held.or(play.map(|from| from + elapsed))
}

/// The layer of the idle blink (`mh_o.eyelids`) for `object` at `elapsed`: a full-weight overlay
/// on the eyelid bones only (the clip has tracks for those bones and no others). Each creature
/// starts at its own point in the loop, so the blinks of a crowd do not run in step.
// ponytail: inferred rule, no ANB names mh_o.eyelids (the scan of every ANB is the check); it
// blinks always-on like the FaceFX Blink curves do in dialogue.
pub(super) fn blink_layer(
    clip: &AnimData,
    object: ObjectId,
    elapsed: f32,
) -> (&AnimData, f32, f32) {
    // A golden-ratio hash of the id spreads the phases over the loop
    let fraction = object.0.wrapping_mul(0x9E37_79B9) as f32 / u32::MAX as f32;
    let mut t = wrap(elapsed + fraction * clip.duration, clip.duration);
    // Harness: `ORIGINS_BLINK_AT=SECONDS` holds every creature at that time of the clip (the blink
    // peaks at 3.2 s), and `ORIGINS_BLINK_PLAY=SECONDS` plays the clip from that time, in step, for a
    // frame sequence of one blink.
    if let Some(at) = harness_blink_time(elapsed) {
        t = wrap(at, clip.duration);
    }
    (clip, t, 1.0)
}

/// Metres from the eye within which a creature's blink is posed. Past it the blink layer is left out (the
/// lids are a few pixels in the frame there, see `gaps/perf-census.md`, pass 305).
const BLINK_RANGE: f32 = 8.0;

/// Metres a creature moves between two frames only by a placement (a teleport or an area change); a gait moves it a
/// fraction of a stride.
const TELEPORT_MOVE: f32 = 2.0;

/// Grow the palette mirror to `palette_len` matrices and the posed-at table to `poses` entries. The mirror
/// holds the scene's palette, which is what the GPU buffer was made with, so every pose's range is in it. A
/// new entry is the bind pose, never sampled. (Before this, a range past the mirror's end was skipped and the
/// GPU kept the old content: pass 305.)
pub(super) fn grow_mirror(
    mirror: &mut Vec<Bone>,
    posed_at: &mut Vec<Option<u64>>,
    palette_len: usize,
    poses: usize,
) {
    if mirror.len() < palette_len {
        mirror.resize(palette_len, MAT4_IDENTITY);
    }
    if posed_at.len() < poses {
        posed_at.resize(poses, None);
    }
}

/// The palette of `anim` with its ambient clip `playing` taken over from the idle by its weight, with `plan`
/// the plan of that clip. A node the clip has no track for stays on the idle. The blend this replaced
/// (`skin_palette_blend`) pulled such a node to its bind pose, so a creature whose ambient clip animates
/// only some of its bones was drawn partly in the bind pose (pass 305).
pub(super) fn ambient_palette(
    anim: &Animation,
    plan: &SkinPlan,
    idle_t: f32,
    playing: &crate::ambient_play::Playing,
    world: &mut Vec<Bone>,
) -> Vec<Bone> {
    let layers: [(&AnimData, f32, f32); 2] = [
        (&anim.clip, idle_t, 1.0),
        (&playing.clip, playing.time, playing.weight),
    ];
    let root_pose = if playing.presentation_root { death_root_pose } else { stationary_root_pose };
    let root = root_pose(
        &anim.skeleton,
        &anim.clip,
        &playing.clip,
        playing.time,
        playing.weight,
    );
    render::anim_dragonage::skin_palette_layers_in(
        &anim.skeleton,
        &[anim.plan(), plan],
        &layers,
        layers.len(),
        root.as_ref(),
        |_, local| local,
        world,
    )
}

/// The layers of one creature's palette, owned, so that the blend can run on a worker thread (see
/// [`layered_palettes`]). A layer with no clip is the idle of the pose (`anim.clip`), at its time and
/// weight. The layers are in the order of the blend, the idle first.
pub(super) struct LayerJob {
    anim: Arc<Animation>,
    layers: Vec<(Option<Arc<AnimData>>, f32, f32)>,
    /// The layers from this index on are additive overlays (the blink), not poses.
    additive_from: usize,
    /// The lying pose of a death in play, from its root (see [`death_root_pose`]).
    root: Option<RootPose>,
    /// The track plan of each layer (see [`SkinPlan`]): `None` for the idle, which is the animation's own.
    plans: Vec<Option<Arc<SkinPlan>>>,
    face: Option<crate::face::NodeDeltas>,
    gaze_eligible: bool,
    gaze_head_eligible: bool,
    gaze: Vec<(usize, Quat)>,
    lid_follow: Vec<(usize, Quat)>,
}

impl LayerJob {
    /// The skin palette of this job (see [`skin_palette_layers_additive`]), with the plans of its layers.
    pub(super) fn palette(&self) -> Vec<Bone> {
        self.palette_in(&mut Vec::new())
    }

    fn palette_in(&self, world: &mut Vec<Bone>) -> Vec<Bone> {
        let layers: Vec<(&AnimData, f32, f32)> = self
            .layers
            .iter()
            .map(|(clip, t, weight)| (clip.as_deref().unwrap_or(&self.anim.clip), *t, *weight))
            .collect();
        let plans: Vec<&SkinPlan> = self
            .plans
            .iter()
            .map(|plan| plan.as_deref().unwrap_or_else(|| self.anim.plan()))
            .collect();
        let palette = render::anim_dragonage::skin_palette_layers_in(
            &self.anim.skeleton,
            &plans,
            &layers,
            self.additive_from,
            self.root.as_ref(),
            |node, mut local| {
                if let Some(deltas) = &self.face {
                    local = crate::face::apply_delta(deltas, node, local);
                }
                if let Some((_, swing)) = self.gaze.iter().find(|(i, _)| *i == node) {
                    local.rotation = (*swing * Quat::from_array(local.rotation))
                        .normalize()
                        .to_array();
                }
                if let Some((_, follow)) = self.lid_follow.iter().find(|(i, _)| *i == node) {
                    local.rotation = (Quat::from_array(local.rotation) * *follow)
                        .normalize()
                        .to_array();
                }
                local
            },
            world,
        );
        if blink_log() {
            if let Some(bone) = self
                .anim
                .skeleton
                .nodes
                .iter()
                .find(|n| n.name.eq_ignore_ascii_case("eyeBlink_Left"))
                .and_then(|n| n.bone)
            {
                let m = &palette[bone];
                eprintln!(
                    "[blink] idle {} has eyeBlink track {} lowLid track {} palette eyeBlink_Left bone {bone} layers {} additive_from {} trace {:.4} t {:?}",
                    self.anim.clip.name,
                    self.anim.clip.track("eyeBlink_Left").is_some(),
                    self.anim.clip.track("lowLid_Left").is_some(),
                    layers.len(),
                    self.additive_from,
                    m[0] + m[5] + m[10],
                    m[12..15].to_vec()
                );
            }
        }
        palette
    }
}

/// Whether the blink log is on (`ORIGINS_BLINK_LOG`). Read once: the palettes ask every frame, for
/// every posed creature, and an environment lookup each time took the environment's lock.
fn blink_log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ORIGINS_BLINK_LOG").is_some())
}

/// The worker threads of the pose palettes: `ORIGINS_POSE_THREADS` if set (1 runs them on the
/// frame's thread), else the cores, at most four.
fn pose_threads() -> usize {
    static THREADS: OnceLock<usize> = OnceLock::new();
    *THREADS.get_or_init(|| {
        std::env::var("ORIGINS_POSE_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map_or(1, |n| n.get())
                    .min(4)
            })
            .max(1)
    })
}

/// One palette of a frame's posing, as a job for a worker thread (see [`pose_palettes`]). Each is a pure function of
/// its job: the skeletons and clips are shared and only read.
enum PoseJob {
    /// A creature's layers over its idle (see [`LayerJob`]).
    Layered(LayerJob),
    /// An ambient clip playing over the idle (see [`ambient_palette`]).
    Ambient {
        anim: Arc<Animation>,
        plan: Arc<SkinPlan>,
        idle_t: f32,
        playing: crate::ambient_play::Playing,
    },
    /// A pose's own clip at time `t` (see [`Animation::palette_into`]).
    Plain { anim: Arc<Animation>, t: f32 },
}

impl PoseJob {
    /// The palette of this job, with reusable scratch space for the skeleton transforms.
    fn palette(&self, world: &mut Vec<Bone>) -> Vec<Bone> {
        match self {
            PoseJob::Layered(job) => job.palette_in(world),
            PoseJob::Ambient {
                anim,
                plan,
                idle_t,
                playing,
            } => ambient_palette(anim, plan, *idle_t, playing, world),
            PoseJob::Plain { anim, t } => {
                let mut out = vec![MAT4_IDENTITY; anim.skeleton.bone_count()];
                anim.palette_into(*t, world, &mut out);
                out
            }
        }
    }
}

/// What a due pose of a frame takes from the palettes of its jobs (see `pose_models`).
enum Step {
    /// A speaker's palette, from its face, on the frame's thread (the index of the speaker).
    Speaker(usize),
    /// The next palette of the jobs, in order.
    Job,
    /// The palette an earlier pose of the frame sampled, at this mirror base.
    Copy(usize),
}

/// Recover eye centres and axes from a gaze-free skin palette. The bind pose chooses the
/// local optical axis closest to the head's forward direction; unsupported rigs are skipped.
pub(super) fn posed_eyes(
    skeleton: &Skeleton,
    palette: &[Bone],
    model: Mat4,
) -> Vec<(usize, super::talk_look::PosedEye)> {
    let Some(head) = skeleton
        .nodes
        .iter()
        .find(|n| n.name.eq_ignore_ascii_case("head"))
    else {
        return Vec::new();
    };
    let Some(hbone) = head.bone else {
        return Vec::new();
    };
    let (Some(hinv), Some(head_skin)) = (skeleton.inverse_bind.get(hbone), palette.get(hbone)) else {
        return Vec::new();
    };
    let hbind = Mat4::from_cols_array(hinv).inverse();
    let head_forward = -hbind.y_axis.truncate().normalize_or_zero();
    let posed_head = model * Mat4::from_cols_array(head_skin);
    let neutral_forward = posed_head.transform_vector3(head_forward);
    let up = posed_head.transform_vector3(Vec3::Z);
    let mut result = Vec::new();
    for (index, node) in skeleton.nodes.iter().enumerate().filter(|(_, n)| {
        n.name.eq_ignore_ascii_case("eye_left") || n.name.eq_ignore_ascii_case("eye_right")
    }) {
        let Some(bone) = node.bone else { continue };
        let (Some(inv), Some(skin)) = (skeleton.inverse_bind.get(bone), palette.get(bone)) else {
            continue;
        };
        let bind = Mat4::from_cols_array(inv).inverse();
        let axes = [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z];
        let Some((axis, score)) = axes
            .into_iter()
            .map(|axis| {
                (
                    axis,
                    bind.transform_vector3(axis)
                        .normalize_or_zero()
                        .dot(head_forward),
                )
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
        else {
            continue;
        };
        if score < 0.98 {
            continue;
        }
        let current = model * Mat4::from_cols_array(skin) * bind;
        let (_, rotation, position) = current.to_scale_rotation_translation();
        let Some(parent) = node.parent.and_then(|i| skeleton.nodes[i].bone) else { continue };
        let (Some(parent_skin), Some(parent_inv)) = (palette.get(parent), skeleton.inverse_bind.get(parent)) else { continue };
        let (_, parent_rotation, _) = (model * Mat4::from_cols_array(parent_skin)
            * Mat4::from_cols_array(parent_inv).inverse()).to_scale_rotation_translation();
        result.push((
            index,
            super::talk_look::PosedEye {
                position,
                forward: rotation * axis,
                neutral_forward,
                up,
                parent_rotation,
            },
        ));
    }
    result
}

type PoseReply = (usize, std::thread::Result<Vec<Vec<Bone>>>);

struct PoseRequest {
    jobs: Arc<Vec<PoseJob>>,
    start: usize,
    end: usize,
    index: usize,
    reply: mpsc::Sender<PoseReply>,
}

/// Keep the threads between frames, with one reusable matrix scratch buffer per worker.
fn start_pose_worker(index: usize) -> mpsc::Sender<PoseRequest> {
    let (send, requests) = mpsc::channel::<PoseRequest>();
    std::thread::Builder::new()
        .name(format!("pose-{index}"))
        .spawn(move || {
            let mut world = Vec::new();
            while let Ok(PoseRequest {
                jobs, start, end, index, reply,
            }) = requests.recv()
            {
                let palettes = catch_unwind(AssertUnwindSafe(|| {
                    palettes_in_order(&jobs[start..end], &mut world)
                }));
                // The caller needs its jobs back to apply the final dialogue gaze.
                drop(jobs);
                let _ = reply.send((index, palettes));
            }
        })
        .expect("start pose worker");
    send
}

/// Each palette is a pure function of its job. Join a frame's batch in input order so its
/// results match serial sampling bit for bit. Small batches stay on the frame's thread.
fn pose_palettes(jobs: &mut Vec<PoseJob>) -> Vec<Vec<Bone>> {
    const MIN_PER_THREAD: usize = 16;
    let threads = pose_threads().min(jobs.len() / MIN_PER_THREAD).max(1);
    pose_palettes_with_threads(jobs, threads)
}

fn pose_palettes_with_threads(jobs: &mut Vec<PoseJob>, threads: usize) -> Vec<Vec<Bone>> {
    if threads == 1 {
        return palettes_in_order(jobs, &mut Vec::new());
    }

    static WORKERS: Mutex<Vec<mpsc::Sender<PoseRequest>>> = Mutex::new(Vec::new());
    let len = jobs.len();
    let chunk = len.div_ceil(threads);
    let count = len.div_ceil(chunk);
    let shared = Arc::new(std::mem::take(jobs));
    let (reply, results) = mpsc::channel();

    {
        let mut workers = WORKERS.lock().expect("pose worker pool");
        while workers.len() < count {
            let worker = start_pose_worker(workers.len());
            workers.push(worker);
        }
        for (index, worker) in workers[..count].iter().enumerate() {
            let start = index * chunk;
            worker
                .send(PoseRequest {
                    jobs: Arc::clone(&shared),
                    start,
                    end: (start + chunk).min(len),
                    index,
                    reply: reply.clone(),
                })
                .expect("send pose job");
        }
    }
    // Results may arrive in any order. Wait for the whole batch before returning the jobs
    // or propagating a panic from a worker.
    drop(reply);
    let mut replies: Vec<_> = results.into_iter().collect();
    assert_eq!(replies.len(), count, "receive pose results");
    replies.sort_unstable_by_key(|(index, _)| *index);
    *jobs = Arc::into_inner(shared).expect("pose workers released their jobs");
    replies
        .into_iter()
        .flat_map(|(_, result)| result.unwrap_or_else(|error| resume_unwind(error)))
        .collect()
}

fn palettes_in_order(jobs: &[PoseJob], world: &mut Vec<Bone>) -> Vec<Vec<Bone>> {
    jobs.iter().map(|job| job.palette(world)).collect()
}

/// The bloom the scripts set over the area's (or the effect file's defaults); a disabled `da_bloom` adds no glow.
/// None when they set nothing.
fn script_bloom(
    world: &dragonage::world::World,
    area: Option<viewer::bloom::BloomParams>,
) -> Option<viewer::bloom::BloomParams> {
    let fx = world.frame_effect("da_bloom")?;
    let mut p = area.unwrap_or_default();
    p.brightness = fx.value("Brightness").unwrap_or(p.brightness);
    p.contrast = fx.value("Contrast").unwrap_or(p.contrast);
    p.glow_intensity = fx.value("GlowIntensity").unwrap_or(p.glow_intensity);
    p.h_blur_width = fx.value("HBlurWidth").unwrap_or(p.h_blur_width);
    p.v_blur_width = fx.value("VBlurWidth").unwrap_or(p.v_blur_width);
    if fx.enabled == Some(false) {
        p.glow_intensity = 0.0;
    }
    Some(p)
}

/// Resolve the area's grading with the script's enable state and parameter overrides.
fn area_colour_matrix(
    fx: Option<&FrameEffect>,
    area: Option<viewer::gamma::ColourMatrix>,
) -> Option<viewer::gamma::ColourMatrix> {
    let Some(fx) = fx else {
        return area;
    };
    if fx.enabled == Some(false) {
        return None;
    }
    if fx.params.is_empty() {
        return area;
    }
    Some(viewer::gamma::hsl_matrix(
        fx.value("Hue").unwrap_or(0.0),
        fx.value("Saturation").unwrap_or(1.0),
        fx.value("Brightness").unwrap_or(1.0),
        fx.value("Contrast").unwrap_or(1.0),
    ))
}

impl Play {
    /// Write the transform of each object that moved, then cull and pose the models, and pose the
    /// hero.
    pub(super) fn move_models(
        &mut self,
        live: &Live<'_>,
        scene: &Scene,
        view: &View,
        elapsed: f32,
    ) {
        grow_mirror(
            &mut self.mirror,
            &mut self.posed_at,
            scene.palette.len(),
            scene.poses.len(),
        );
        let held_cut = self.talk.as_ref().and_then(|talk| talk.held_cut.as_ref())
            .filter(|_| self.cutscene.is_none());
        let fraction = self.movement_fraction();
        profile::time("transforms", || {
            for tracked in &mut self.tracked {
                if !tracked.moves() {
                    continue;
                }
                let Some(object) = self.world.object(tracked.object) else {
                    for &(draw, _) in &tracked.draws {
                        live.set_hidden(draw, true);
                    }
                    continue;
                };
                let model = held_cut
                    .and_then(|cut| cut.actor_transform(tracked.object))
                    .unwrap_or_else(|| {
                        let sample = tracked.loco.present(super::MovementSample::of(object), fraction);
                        node_local(sample.position, sample.orientation)
                    });
                if tracked.last == Some(model) {
                    continue;
                }
                for &(draw, ref local) in &tracked.draws {
                    live.set_transform(draw, model * *local);
                }
                tracked.last = Some(model);
            }
        });
        live.renderer.set_dialogue_lighting(self.talk.is_some());
        live.renderer
            .set_cinematic_lighting(self.cutscene.is_some() || self.talk.is_some());
        let presentation = self.cutscene.as_ref().or_else(|| self.talk.as_ref()?.held_cut.as_ref());
        let dof = match presentation.filter(|cut| cut.has_camera()) {
            Some(cut) => cut.dof(self.size),
            None => self.talk_dof(self.size),
        };
        live.renderer.set_dof(dof);
        live.renderer.set_point_override(
            self.cutscene
                .as_ref()
                .and_then(|c| c.point_lights(&scene.points)),
        );
        // What the scripts' `SetAtmosphere` calls wrote over the area's sky and fog (the cutscene's fog track below wins)
        let atmosphere: Vec<viewer::sky::AtmoEdit> = self
            .world
            .game()
            .atmosphere
            .iter()
            .map(|call| match *call {
                dragonage::game_state::Atmosphere::Value { kind, amount } => {
                    viewer::sky::AtmoEdit::Value { kind, amount }
                }
                dragonage::game_state::Atmosphere::Rgb { kind, rgb } => {
                    viewer::sky::AtmoEdit::Rgb { kind, rgb }
                }
            })
            .collect();
        live.renderer.set_atmosphere(&atmosphere);
        live.renderer
            .set_fog_override(self.cutscene.as_ref().and_then(|c| c.fog()));
        // A cutscene's tracks win; else what the area's scripts set with `FB_SetEffectResource` / `FB_SetEffectEnabled`.
        live.renderer.set_bloom_override(
            self.cutscene
                .as_ref()
                .and_then(|c| c.bloom())
                .or_else(|| script_bloom(&self.world, scene.lighting.bloom)),
        );
        live.renderer.set_colour_matrix(
            self.cutscene
                .as_ref()
                .and_then(|c| c.colour_matrix())
                .or_else(|| {
                    area_colour_matrix(self.world.frame_effect("da_hsvmatrix"), scene.lighting.grade)
                }),
        );
        live.renderer
            .set_motion_blur(self.cutscene.as_ref().and_then(|c| c.motion_blur()));
        let mut contacts = Vec::new();
        let lead = self.lead();
        let contact_focus = self.world.object(lead)
            .map_or(view.eye, |actor| Vec3::from(actor.position));
        let candidates: Vec<(u32, ObjectId, Vec3, f32)> = if live.renderer.actor_contacts_enabled() {
            self.tracked.iter().enumerate().filter(|(_, tracked)| {
                matches!(tracked.kind, InstanceKind::Hero | InstanceKind::Follower(_) | InstanceKind::Creature(_))
                    && !tracked.draws.is_empty() && !tracked.poses.is_empty()
                    && !self.world.is_cutscene_hidden(tracked.object)
                    && !presentation.is_some_and(|cut| cut.actor_hidden(tracked.object))
                    && !self.world.is_dead(tracked.object)
                    && self.world.creature_alpha(tracked.object) > 0.0
                    && !self.acting.get(&tracked.object).is_some_and(|a| a.dying)
            }).filter_map(|(index, tracked)| tracked.last.map(|m| {
                let size = tracked.poses.iter().filter_map(|&i| scene.poses.get(i))
                    .map(|pose| pose.radius).fold(0.0, f32::max);
                if std::env::var_os("ORIGINS_ACTOR_CONTACT_LOG").is_some() {
                    let tag = self.world.object(tracked.object).map(|o| o.tag.as_str()).unwrap_or("");
                    let casts = tracked.draws.iter().filter(|(i, _)| scene.draws.get(*i).is_some_and(|d| d.cast_shadow)).count();
                    eprintln!("actor identity: {tag}, object {:?}, kind {:?}, position {:?}, cast draws {casts}/{}", tracked.object, tracked.kind, m.transform_point3(Vec3::ZERO), tracked.draws.len());
                }
                (index as u32 + 1, tracked.object, m.transform_point3(Vec3::ZERO), (size * m.x_axis.length() * 0.18).clamp(0.2, 0.7))
            })).filter(|&(_, object, p, _)| {
                object == lead || view.frustum.intersects_sphere(p, 4.0)
            }).collect()
        } else { Vec::new() };
        if let Some(collision) = if candidates.is_empty() { None } else { self.world.area_collision() } {
            for (id, object, p, radius) in candidates {
                let floor = collision.floor_height(p.x, p.y, p.z + 0.1);
                if std::env::var_os("ORIGINS_ACTOR_CONTACT_LOG").is_some() {
                    eprintln!("actor contact candidate: {p:?}, floor {floor:?}, radius {radius}");
                }
                let Some(z) = floor else { continue; };
                // Only actors close to collision ground can make contact. This is an
                // approximation of the footprint, not a posed-foot or visibility test.
                if (p.z - z).abs() <= 0.15 {
                    contacts.push((object != lead, p.distance_squared(contact_focus), (id, [p.x, p.y, z, radius])));
                }
            }
        }
        contacts.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        if std::env::var_os("ORIGINS_ACTOR_CONTACT_LOG").is_some() {
            eprintln!("actor contacts: {:?}", contacts);
        }
        live.renderer.set_actor_contacts(contacts.into_iter().take(16).map(|(_, _, p)| p).collect());
        if scene.poses.is_empty() {
            return;
        }
        let driven = presentation.map(|cut| cut.driven_poses()).unwrap_or_default();
        self.pose_models(live, scene, view, elapsed, &driven);
        self.pose_census(scene);
        if let Some(cutscene) = self.cutscene.as_ref().or_else(|| self.talk.as_ref()?.held_cut.as_ref()) {
            profile::time("cutscene pose", || {
                let tracked = &self.tracked;
                cutscene.pose(live, scene, &mut self.mirror, |actor| {
                    tracked.iter().find(|t| t.object == actor)?.last
                });
            });
        }
        self.place_equipped_bowstrings(live, scene);
    }

    fn place_equipped_bowstrings(&self, live: &Live<'_>, scene: &Scene) {
        let draw_hand = crate::vfx_play::HookRef { name: "Prop01".into(), part: None, slot: None };
        let cut = self.cutscene.as_ref().or_else(|| self.talk.as_ref()?.held_cut.as_ref());
        for tracked in &self.tracked {
            for weapon in &tracked.weapon_hooks {
                let Some(string) = &weapon.bowstring else { continue };
                let placement = tracked.last.filter(|_| !live.renderer.is_hidden(live.scene, string.bow_draw))
                    .and_then(|actor| Some(actor * weapon_local(weapon, &self.mirror, scene)?));
                let nock = placement.filter(|_| !weapon.sheathed).and_then(|world| {
                    if let Some(cut) = cut {
                        cut.equipped_bow_nock(tracked.object, |nock| string.accepts_nock(world, nock))
                    } else {
                        let acting = self.acting.get(&tracked.object)?;
                        let release = acting.bow_string_release?;
                        if self.elapsed - acting.start >= release {
                            return None;
                        }
                        hook_world(&self.tracked, &self.mirror, scene, tracked.object, &draw_hand)
                            .map(|frame| frame.w_axis.truncate())
                    }
                });
                string.place(live, placement, nock);
            }
        }
    }

    /// Blend each creature from its idle into the walk or the run while it moves, and back when it
    /// stops. A creature runs when its command is a fast walk. Moving is judged over
    /// [`MOVE_GRACE`] seconds, since the position changes once per world step (see `Loco`).
    pub(super) fn update_locomotion(&mut self, dt: f32) {
        let step = dt / BLEND_SECONDS;
        let now = self.elapsed;
        for tracked in &mut self.tracked {
            if matches!(
                tracked.kind,
                InstanceKind::Waypoint(_) | InstanceKind::Placeable(_)
            ) || tracked.poses.is_empty()
            {
                continue;
            }
            // The combat stance blends in over the idle when a fight starts and out when it ends,
            // and its clip is dropped once it has faded out
            let target = if tracked.ready_on { 1.0 } else { 0.0 };
            tracked.stance = approach(tracked.stance, target, step);
            if !tracked.ready_on && tracked.stance <= 0.0 {
                tracked.ready = None;
            }
            let Some(object) = self.world.object(tracked.object) else {
                continue;
            };
            let (moved, moving) = tracked.loco.observe(Vec3::from(object.position), now);
            if (moving || self.world.playing_animation(tracked.object).is_some())
                && self.acting.get(&tracked.object).is_some_and(|a| a.saved_loop)
            {
                self.acting.remove(&tracked.object);
                if let Some(object) = self.world.object_mut(tracked.object) {
                    object.looping_animation = None;
                }
            }
            let target = if moving { 1.0 } else { 0.0 };
            tracked.loco.blend += (target - tracked.loco.blend).clamp(-step, step);
            if moved > 1e-4 {
                tracked.loco.running = self
                    .world
                    .current_command(tracked.object)
                    .is_some_and(|c| matches!(c.borrow().body, Body::Walk { fast: true, .. }));
                let stride = if tracked.loco.running {
                    RUN_STRIDE
                } else {
                    WALK_STRIDE
                };
                // The footstep column is the appearance's `Sound_Footstep_Type`; a creature with no row keeps the
                // humanoid or creature column its tree says
                let column = match self.world.creature_sounds(tracked.object) {
                    Some(sounds) if !sounds.footstep.is_empty() => sounds.footstep.clone(),
                    _ if tracked.trees.explore.as_deref() == Some("humanoid") => {
                        anim_events::HUMANOID_STEPS.to_owned()
                    }
                    _ => anim_events::CREATURE_STEPS.to_owned(),
                };
                let before = tracked.loco.travelled - moved;
                let (clip, contacts, speed) = if tracked.loco.running {
                    match &tracked.gait.run {
                        Some(clip) => (clip, &tracked.gait.run_contacts, tracked.gait.run_speed),
                        None => (&self.locomotion.run, &self.locomotion.run_contacts, 0.0),
                    }
                } else {
                    match &tracked.gait.walk {
                        Some(clip) => (clip, &tracked.gait.walk_contacts, tracked.gait.walk_speed),
                        None => (&self.locomotion.walk, &self.locomotion.walk_contacts, 0.0),
                    }
                };
                let seconds_per_metre = if speed > 0.0 { 1.0 / speed } else { clip.duration / stride };
                let steps = if contacts.is_empty() {
                    anim_events::footfalls(before, tracked.loco.travelled, stride)
                } else {
                    anim_events::clip_contacts(before * seconds_per_metre, tracked.loco.travelled * seconds_per_metre, clip.duration, contacts)
                };
                if moved > TELEPORT_MOVE {
                    // A placement (`0x6b5ef0`) stores the query's byte unconditionally: 0 on a miss.
                    tracked.loco.surface = 0;
                }
                if steps > 0 {
                    // The surface of the floor under the feet (0, the Unknown row, with no floor)
                    let feet = self.world.object(tracked.object).map(|o| o.position);
                    let surface = feet.and_then(|p| {
                        self.world
                            .area_collision()?
                            .floor_material(p[0], p[1], p[2] + STEP_UP)
                    });
                    // A floor with no material keeps the last one found (the exe, question 60)
                    tracked.loco.surface =
                        anim_events::sticky_surface(tracked.loco.surface, surface);
                    let material = tracked.loco.surface;
                    if std::env::var_os("ORIGINS_AUDIO_LOG").is_some() {
                        let source = feet.and_then(|p| {
                            self.world
                                .area_collision()?
                                .floor_source(p[0], p[1], p[2] + STEP_UP)
                        });
                        eprintln!(
                            "audio: footstep surface {surface:?} x{steps} at {feet:?}, floor {source:?}"
                        );
                    }
                    // One sound per `FOOTSTEP_INTERVAL` and gait, whatever the strides in the frame (the exe's rate
                    // limit, `0x6b6290`); a move far past a stride is a placement and sounds once.
                    let gait = usize::from(tracked.loco.running);
                    if crate::ground::enabled() && moved < TELEPORT_MOVE {
                        if let Some(p) = feet.map(Vec3::from) {
                            let heading = tracked
                                .last
                                .map_or(Vec3::Y, |m| m.y_axis.truncate())
                                .normalize_or_zero();
                            let wet = self.vfx.dampness(p);
                            // Outdoor NAVI often reports Unknown for soil. Do not treat
                            // a missing material on a room floor as earth.
                            let soft = self.sounds.soft_ground(material)
                                || (material == 0 && self.world.loaded_area_collision()
                                    .and_then(|c| c.floor_source(p.x,p.y,p.z+STEP_UP))
                                    .is_some_and(|(_,_,source,_)|source.starts_with("terrain")));
                            tracked.loco.left_step = !tracked.loco.left_step;
                            let contact = self.vfx.ground.step(
                                p,
                                heading,
                                tracked.loco.left_step,
                                now,
                                material,
                                soft,
                                wet,
                            );
                            if viewer::features::STEP_FOLEY.on() {
                                if let Some(audio) = self.audio.as_mut() {
                                    audio.foot_contact(
                                        p,
                                        contact,
                                        self.world.equipped_of(tracked.object).len(),
                                        tracked.loco.running,
                                    );
                                }
                            }
                        }
                    }
                    if anim_events::footstep_due(tracked.loco.last_step[gait], now) {
                        if let Some(step) = self.sounds.footstep(tracked.object, &column, material)
                        {
                            let step = match step {
                                SoundRequest::Play { source, sound } => SoundRequest::PlayAs {
                                    source,
                                    sound,
                                    kind: PlayKind::Footstep,
                                },
                                other => other,
                            };
                            self.world.push_sound_request(step);
                            tracked.loco.last_step[gait] = Some(now);
                        }
                    }
                }
            }
        }
    }

    /// The clip a creature moving in its locomotion state plays, and the time into it: its own walk
    /// or run from its gait, else the hero's. The clock runs over the distance walked at the speed
    /// the clip was made for, so the feet keep to the ground at that speed (an inference from the
    /// row's `Anim_WalkSpeed` and `Anim_RunSpeed`, not checked against the clip's root motion).
    pub(super) fn locomotion_clip(&self, tracked: &Tracked) -> (Arc<AnimData>, f32) {
        let loco = tracked.loco;
        let gait = &tracked.gait;
        let (own, fallback, speed, stride) = if loco.running {
            (&gait.run, &self.locomotion.run, gait.run_speed, RUN_STRIDE)
        } else {
            (
                &gait.walk,
                &self.locomotion.walk,
                gait.walk_speed,
                WALK_STRIDE,
            )
        };
        let (clip, speed): (Arc<AnimData>, f32) = match own {
            Some(clip) => (Arc::clone(clip), speed),
            None => (Arc::clone(fallback), 0.0),
        };
        let behind = loco.last.zip(tracked.last).map_or(0.0, |(current, drawn)| {
            current.distance(drawn.transform_point3(Vec3::ZERO))
        });
        let travelled = (loco.travelled - behind).max(0.0);
        let seconds = if speed > 0.0 {
            travelled / speed
        } else {
            travelled / stride * clip.duration
        };
        let t = wrap(seconds, clip.duration);
        (clip, t)
    }

    /// The walk and run clips of a creature with movement tree `trees`, looked up in that tree
    /// (`walkf`, `runf`). A creature with no movement tree, or none that has these states, gets an
    /// empty gait and walks with the hero's clips.
    pub(super) fn gait_of(&mut self, trees: &crate::creature_model::CreatureTrees) -> Gait {
        let Some(tree) = trees.movement.as_deref() else {
            return Gait::default();
        };
        let walk = self.anim.in_tree(tree, "walkf");
        let run = self.anim.in_tree(tree, "runf");
        Gait {
            walk_contacts: walk.as_ref().map_or_else(Vec::new, |f| crate::combat_anim::foot_contacts(&self.rm, &f.ani)),
            run_contacts: run.as_ref().map_or_else(Vec::new, |f| crate::combat_anim::foot_contacts(&self.rm, &f.ani)),
            walk: walk.map(|f| f.clip),
            run: run.map(|f| f.clip),
            walk_speed: trees.walk_speed,
            run_speed: trees.run_speed,
        }
    }

    /// Give each placeable of the area its box, from its scene draws in their bind pose, and
    /// whether it blocks walking and sight: every placeable, except an open door (see
    /// [`Self::placeable_blocks`]). A box is what the conversation camera also uses for sight.
    pub(super) fn set_placeable_boxes(&mut self, scene: &Scene) {
        // (object, min, max, blocking, door) of each placeable with a box
        let boxes: Vec<PlaceableBox> = self
            .tracked
            .iter()
            .filter_map(|t| {
                let InstanceKind::Placeable(k) = t.kind else {
                    return None;
                };
                let shape = self.placeable_shape(k);
                let draws = conversation_camera::bounds(scene, t.draws.iter().map(|&(d, _)| d));
                let (min, max) = draws
                    .map(|b| (b.min.to_array(), b.max.to_array()))
                    .or_else(|| shape.as_ref()?.bounds())?;
                let blocking = draws.is_some() && self.placeable_blocks(k, t.object);
                let door = self.placeable_door(k);
                Some((t.object, min, max, blocking, door, shape))
            })
            .collect();
        for (object, min, max, blocking, door, shape) in boxes {
            self.world
                .set_placeable_box(object, min, max, blocking, door, shape);
        }
    }

    /// The collision of placeable `k` from its model's PHY, placed as the scene places the model (its
    /// position and orientation). None when it has no model or the model has no PHY: its box is used.
    pub(super) fn placeable_shape(&self, k: usize) -> Option<dragonage::physics::PlaceableShape> {
        let placeable = self.area.placeables.get(k)?;
        let appearance = placeable.appearance.or_else(|| {
            crate::area_scene::blueprint_placeable_appearance(&self.rm, &placeable.template_resref)
        });
        let model = self.placeable_sets.model(&self.rm, appearance?)?;
        dragonage::physics::placeable_shape(
            &self.rm,
            model,
            placeable.position,
            placeable.orientation,
        )
    }

    /// Whether placeable `k` of the area is a door (its animation set's state table is
    /// `StateCnt_Door`). A door blocks a walk however thin its box.
    pub(super) fn placeable_door(&self, k: usize) -> bool {
        let Some(placeable) = self.area.placeables.get(k) else {
            return false;
        };
        let appearance = placeable.appearance.or_else(|| {
            crate::area_scene::blueprint_placeable_appearance(&self.rm, &placeable.template_resref)
        });
        appearance
            .and_then(|a| self.placeable_sets.get(&self.rm, a))
            .is_some_and(|set| set.is_door())
    }

    /// Whether the placeable `k` of the area (its object `object`) blocks walking and sight: it
    /// does, unless it is a door in an open state. Its state is the one the scripts set, else the
    /// blueprint's. A placeable with no animation set blocks.
    pub(super) fn placeable_blocks(&self, k: usize, object: ObjectId) -> bool {
        let Some(placeable) = self.area.placeables.get(k) else {
            return true;
        };
        let appearance = placeable.appearance.or_else(|| {
            crate::area_scene::blueprint_placeable_appearance(&self.rm, &placeable.template_resref)
        });
        let Some(set) = appearance.and_then(|a| self.placeable_sets.get(&self.rm, a)) else {
            return true;
        };
        let state = self
            .world
            .object(object)
            .and_then(|o| o.overrides.placeable_state)
            .unwrap_or_else(|| {
                crate::area_scene::blueprint_placeable_state(&self.rm, &placeable.template_resref)
            });
        !set.is_open_door(state)
    }

    /// Restore the saved ambient loop or corpse pose as soon as the area loads.
    pub(super) fn pose_dead_on_load(&mut self) {
        for ti in 0..self.tracked.len() {
            let tracked = &self.tracked[ti];
            if !matches!(tracked.kind, InstanceKind::Creature(_) | InstanceKind::Follower(_)) {
                continue;
            }
            let (object, trees) = (tracked.object, tracked.trees.clone());
            let dead = self.world.is_dead(object) || self.world.creature_dormant(object);
            let saved_pose = self
                .world
                .object(object)
                .and_then(|object| object.looping_animation)
                .filter(|&id| id > 1);
            if let Some(pose) =
                saved_pose.and_then(|id| self.anim.find_body_state(&trees, id as i32))
            {
                let acting = if dead {
                    dead_on_load_acting(self.elapsed, Arc::clone(&pose.clip), Some(pose.clip))
                } else {
                    let mut acting = Acting::new(self.elapsed, Vec::new());
                    acting.after = Some(pose.clip);
                    acting.saved_loop = true;
                    acting
                };
                self.acting.insert(object, acting);
                continue;
            }
            if !dead {
                continue;
            }
            let Some(die) = self.anim.find_body(&trees, &["die"]) else {
                continue;
            };
            let looped = self
                .anim
                .in_tree(&die.tree, "dieloop")
                .map(|found| found.clip);
            let acting = dead_on_load_acting(self.elapsed, die.clip, looped);
            self.acting.insert(object, acting);
        }
    }

    /// Pose the placeables whose state is not the one the scene built them in. The scene poses a placeable by the
    /// idle of its blueprint's state ([`crate::area_scene::blueprint_placeable_state`]); the world holds the state of
    /// the instance (its `InitialState`) or of a loaded save (an open door). Those are shown at once in their idle,
    /// with no transition: a loaded door does not swing open in the first second. Before this a save that was made
    /// with a door open drew it closed (pass 242: Slot_15 and Slot_19 against their `screen.dds`).
    pub(super) fn pose_placeables_in_state(&mut self) {
        for ti in 0..self.tracked.len() {
            let InstanceKind::Placeable(k) = self.tracked[ti].kind else {
                continue;
            };
            if self.tracked[ti].poses.is_empty() {
                continue;
            }
            let Some(placeable) = self.area.placeables.get(k) else {
                continue;
            };
            let built =
                crate::area_scene::blueprint_placeable_state(&self.rm, &placeable.template_resref);
            let Some(state) = state_to_pose(
                built,
                self.world
                    .object(self.tracked[ti].object)
                    .and_then(|o| o.overrides.placeable_state),
            ) else {
                continue;
            };
            let appearance = placeable.appearance.or_else(|| {
                crate::area_scene::blueprint_placeable_appearance(
                    &self.rm,
                    &placeable.template_resref,
                )
            });
            let Some(idle) = appearance
                .and_then(|a| self.placeable_sets.get(&self.rm, a))
                .and_then(|set| set.idle_ani(state))
                .and_then(|ani| assets::load_anim(&self.rm, &ani).ok())
            else {
                continue;
            };
            if std::env::var_os("DAO_ANIM_LOG").is_some() {
                self.log(format_args!(
                    "placeable {} is posed in state {state} (built in {built})",
                    placeable.tag
                ));
            }
            let mut acting = Acting::new(self.elapsed, Vec::new());
            acting.after = Some(Arc::new(idle));
            acting.hold = true;
            let object = self.tracked[ti].object;
            self.acting.insert(object, acting);
        }
    }

    /// Animate the placeables whose state the scripts changed (a door opening, a chest closing):
    /// the transition of the change plays once and holds its last pose, then the idle of the new
    /// state, as the placeable's own acting (see [`anim_events::PlaceableSet`]). A placeable with
    /// no posed nodes (see `SceneBuilder::model`) does not move.
    pub(super) fn animate_placeables(&mut self) {
        for change in self.world.take_placeable_changes() {
            let Some(ti) = self.tracked.iter().position(|t| t.object == change.object) else {
                continue;
            };
            let InstanceKind::Placeable(k) = self.tracked[ti].kind else {
                continue;
            };
            let Some(placeable) = self.area.placeables.get(k) else {
                continue;
            };
            let appearance = placeable.appearance.or_else(|| {
                crate::area_scene::blueprint_placeable_appearance(
                    &self.rm,
                    &placeable.template_resref,
                )
            });
            let set = appearance.and_then(|a| self.placeable_sets.get(&self.rm, a));
            let transition = set
                .as_ref()
                .and_then(|s| s.transition_ani(change.from, change.to));
            let idle = set.as_ref().and_then(|s| s.idle_ani(change.to));
            // A door that opens stops blocking walking and sight, and one that closes blocks again
            let blocking = set.as_ref().is_none_or(|s| !s.is_open_door(change.to));
            self.world.set_placeable_blocking(change.object, blocking);
            if std::env::var_os("DAO_ANIM_LOG").is_some() {
                self.log(format_args!(
                    "t={:.1} placeable {} state {} -> {}: transition {transition:?}, idle {idle:?}, posed {}",
                    self.elapsed,
                    placeable.tag,
                    change.from,
                    change.to,
                    !self.tracked[ti].poses.is_empty()
                ));
            }
            if self.tracked[ti].poses.is_empty() {
                continue;
            }
            let segments: Vec<_> = transition
                .and_then(|ani| assets::load_anim(&self.rm, &ani).ok())
                .map(|clip| vec![(Arc::new(clip), 1.0)])
                .unwrap_or_default();
            let mut acting = Acting::new(self.elapsed, segments);
            acting.after =
                idle.and_then(|ani| assets::load_anim(&self.rm, &ani).ok().map(Arc::new));
            // A placeable keeps its pose until its next change, so the acting never ends
            acting.hold = true;
            let object = self.tracked[ti].object;
            self.acting.insert(object, acting);
        }
    }

    /// Draw the weapons of tracked creature `ti` (or sheathe them): the draw or sheathe state of
    /// the weapon tree plays, and the weapons change hands a third of the way through it (guess:
    /// the ani has an event for that moment, which is not decoded).
    pub(super) fn draw_weapons(&mut self, ti: usize, draw: bool) {
        let tracked = &self.tracked[ti];
        if !tracked.trees.sheathes
            || tracked.drawn == draw
            || tracked.swap.is_some_and(|(_, d)| d == draw)
        {
            return;
        }
        let (object, trees) = (tracked.object, tracked.trees.clone());
        let now = self.elapsed;
        let dead = self.world.is_dead(object);
        match self.anim.draw(&trees, draw) {
            Some(found) if !dead => {
                let at = now + found.clip.duration * 0.35;
                self.tracked[ti].swap = Some((at, draw));
                self.act(object, Acting::new(now, vec![(found.clip, 1.0)]));
            }
            _ => self.tracked[ti].drawn = draw,
        }
    }

    /// Cull the posed models other than the hero by their bounding spheres. A model out of view is
    /// hidden and not sampled. A model in view is sampled at a rate set by its distance, and models
    /// that play the same animation at the same time share one sample. Only the palette ranges that
    /// changed are uploaded.
    /// The pose census (`ORIGINS_POSE_CENSUS`, pass 302), at the frame the variable names: each
    /// tracked creature's poses, as `bind` (every bone at its bind pose) or `posed`, and each
    /// creature of the area the play layer does not track (it is drawn by no pose at all).
    pub(super) fn pose_census(&self, scene: &Scene) {
        if crate::area_scene::pose_census_frame() != Some(self.frame) {
            return;
        }
        let identity = glam::Mat4::IDENTITY.to_cols_array();
        let is_bind = |m: &[f32; 16]| m.iter().zip(&identity).all(|(a, b)| (a - b).abs() < 1e-4);
        for tracked in &self.tracked {
            if !matches!(
                tracked.kind,
                InstanceKind::Creature(_) | InstanceKind::Follower(_) | InstanceKind::Hero
            ) {
                continue;
            }
            let (tag, resref) = self
                .world
                .object(tracked.object)
                .map(|o| (o.tag.clone(), o.resref.clone()))
                .unwrap_or_default();
            let poses: Vec<&str> = tracked
                .poses
                .iter()
                .map(|&p| {
                    let pose = &scene.poses[p];
                    let end = pose.base + pose.animation.skeleton.bone_count();
                    // A pose is sampled from its first frame in view, so one never sampled is
                    // still the palette the scene was built with (the bind pose)
                    let sampled = self.posed_at.get(p).copied().flatten().is_some();
                    match self.mirror.get(pose.base..end) {
                        Some(palette) if palette.iter().all(is_bind) && sampled => "bind",
                        Some(palette) if palette.iter().all(is_bind) => "never",
                        Some(_) => "posed",
                        None => "missing",
                    }
                })
                .collect();
            println!(
                "[census] frame {} {:?} {tag} ({resref}) poses {poses:?} draws {}",
                self.frame,
                tracked.kind,
                tracked.draws.len()
            );
        }
        let tracked: std::collections::HashSet<ObjectId> =
            self.tracked.iter().map(|t| t.object).collect();
        for id in self.world.area_instances() {
            let Some(object) = self.world.object(id) else {
                continue;
            };
            if object.object_type == dragonage::world::object_type::CREATURE
                && !tracked.contains(&id)
            {
                println!(
                    "[census] frame {} untracked creature {} ({}) at {:?}",
                    self.frame, object.tag, object.resref, object.position
                );
            }
        }
    }

    pub(super) fn pose_models(
        &mut self,
        live: &Live<'_>,
        scene: &Scene,
        view: &View,
        elapsed: f32,
        driven: &dragonage::det::HashSet<usize>,
    ) {
        let frame = self.frame;
        // The creatures that speak a line: their poses carry the face bones' deltas, are sampled
        // every frame and are not shared through the `sampled` cache
        let now = self.world.now();
        let mut lines: Vec<_> = self
            .world
            .speaking_lines()
            .iter()
            .map(|l| {
                (
                    l.object,
                    l.anims.group.clone(),
                    l.time_at(now),
                    l.anims.clone(),
                    false,
                )
            })
            .collect();
        // At a reply menu, retain only the line's authored neutral-expression
        // channels after its FaceFX finishes; speech, gaze and blinks do not hold.
        static HOLD_EXPRESSION: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *HOLD_EXPRESSION
            .get_or_init(|| std::env::var("ORIGINS_HOLD_EXPRESSION").map_or(true, |v| v != "0"))
        {
            if let Some(face) = self
                .talk
                .as_ref()
                .filter(|t| !t.replies.is_empty())
                .and_then(|t| t.held_expression.as_ref())
                .filter(|face| face.finished(now))
            {
                if !lines.iter().any(|line| line.0 == face.object) {
                    lines.push((
                        face.object,
                        face.anims.group.clone(),
                        face.time_at(now),
                        face.anims.clone(),
                        true,
                    ));
                }
            }
        }
        let mut speakers: Vec<(Arc<Actor>, Vec<BoneDelta>, bool)> = Vec::new();
        let mut speaker_of: HashMap<usize, usize> = HashMap::default();
        for (object, group, time, anims, held) in lines {
            let (Some(actor), Some(anim)) = (
                self.face.actor_for(&self.world, &group),
                anims.anims.first(),
            ) else {
                continue;
            };
            let deltas = if held {
                let inputs = crate::face::terminal_expression_inputs(&actor, anim);
                if inputs.is_empty() {
                    continue;
                }
                actor.bone_deltas(&actor.evaluate(&inputs))
            } else {
                actor.pose_at(anim, time)
            };
            for tracked in self.tracked.iter().filter(|t| t.object == object) {
                for &p in &tracked.poses {
                    speaker_of.insert(p, speakers.len());
                }
            }
            speakers.push((actor, deltas, held));
        }
        // Creatures that move, stand in their combat stance or act (swing, get hit, die, cast),
        // and those with eyelids (they blink, every frame), are posed by layers over their idle.
        // A speaker is posed by its face above, so its FaceFX blink is the only one. A creature's blink
        // is posed only within `BLINK_RANGE` of the eye: past it the blink is not seen, so the creature
        // with no other layer is posed by its clip alone (the plain path, which is cheaper).
        let blink_near: Vec<bool> = self
            .tracked
            .iter()
            .map(|t| {
                t.last.is_some_and(|model| {
                    (model.transform_point3(Vec3::ZERO) - view.eye).length() < BLINK_RANGE
                })
            })
            .collect();
        let mut special_of = HashMap::default();
        for (ti, tracked) in self.tracked.iter().enumerate() {
            let body_layers = tracked.loco.blend > 1e-3
                || tracked.ready.is_some()
                || self.acting.contains_key(&tracked.object);
            // An eyelid overlay must not replace a scripted body activity.
            let blinking = tracked.blink && self.blink.is_some() && blink_near[ti];
            let looks = self.ambient_look.active(tracked.object)
                || self.dialogue_look.participates(tracked.object);
            if body_layers || looks || blinking {
                for &p in &tracked.poses {
                    special_of.insert(p, (ti, body_layers, looks));
                }
            }
        }
        // Creatures that stand and play an animation of their own (ambient idles) are posed by it
        // blended in over their idle
        let mut playing_of: HashMap<usize, crate::ambient_play::Playing> = HashMap::default();
        profile::time("pose ambient", || {
            for tracked in &self.tracked {
                if let Some((id, time)) = self.world.activity_animation(tracked.object) {
                    if let Some(found) = self.anim.find_body_state(&tracked.trees, id) {
                        for &p in &tracked.poses {
                            // Start at the authored first frame, often below the floor or
                            // above the room. Blending into it from idle would show a pop.
                            playing_of.insert(p, crate::ambient_play::Playing {
                                clip: Arc::clone(&found.clip),
                                time: time.min(found.clip.duration),
                                weight: 1.0,
                                presentation_root: true,
                            });
                            special_of.remove(&p);
                        }
                    }
                    continue;
                }
                if !matches!(tracked.kind, InstanceKind::Creature(_)) || tracked.loco.blend > 1e-3 {
                    continue;
                }
                for &p in &tracked.poses {
                    let Some(pose) = scene.poses.get(p) else {
                        continue;
                    };
                    if let Some(playing) = self.ambient.playing(
                        &mut self.world,
                        &self.rm,
                        tracked.object,
                        &pose.animation,
                    ) {
                        playing_of.insert(p, playing);
                    }
                }
            }
        });
        let mut due = std::mem::take(&mut self.due);
        due.clear();
        let shadow_regions = live.renderer.needs_offscreen_shadow_poses(live.scene)
            .then(|| live.renderer.shadow_pose_regions(live.scene, view.view_proj));
        let held_cut = self.talk.as_ref().and_then(|talk| talk.held_cut.as_ref())
            .filter(|_| self.cutscene.is_none());
        for tracked in &self.tracked {
            if matches!(tracked.kind, InstanceKind::Placeable(_)) {
                let visible = self.world.object(tracked.object).is_some_and(|object| object.active)
                    && !self.world.is_cutscene_hidden(tracked.object)
                    && !held_cut.is_some_and(|cut| cut.actor_hidden(tracked.object));
                // A script can swap co-located variants by changing Active. Apply it to rigid
                // placeables as well, even when they have no animation palette to update.
                if !visible || tracked.poses.is_empty() {
                    for &(draw, _) in &tracked.draws {
                        live.set_hidden(draw, !visible);
                    }
                    continue;
                }
            }
            let is_creature = matches!(tracked.kind, InstanceKind::Creature(_) | InstanceKind::Follower(_));
            let visible = self.world.object(tracked.object).is_some_and(|object| {
                !is_creature || object.active || self.world.activity_animation(tracked.object).is_some()
            })
                && !self.world.is_cutscene_hidden(tracked.object)
                && !held_cut.is_some_and(|cut| cut.actor_hidden(tracked.object))
                // A zero-opacity creature must also disappear from the depth and shadow passes.
                && self.world.creature_alpha(tracked.object) > 0.0;
            if tracked.poses.is_empty() {
                if is_creature {
                    for &(draw, _) in &tracked.draws {
                        live.set_hidden(draw, !visible);
                    }
                }
                continue;
            }
            let Some(model) = tracked.last else {
                continue;
            };
            let centre = model.transform_point3(Vec3::ZERO);
            let scale = model
                .x_axis
                .length()
                .max(model.y_axis.length())
                .max(model.z_axis.length());
            let radius = tracked
                .poses
                .iter()
                .filter_map(|&p| scene.poses.get(p))
                .map(|pose| pose.radius)
                .fold(0.0, f32::max)
                * scale;
            // Camera culling belongs to each render pass, not object visibility: a creature
            // outside the camera can still cast into a light's view. Keep its pose current too.
            let in_view = tracked.kind == InstanceKind::Hero
                || view.frustum.intersects_sphere(centre, radius);
            static CAMERA_ONLY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let camera_only = *CAMERA_ONLY.get_or_init(|| std::env::var("ORIGINS_POSE_CAMERA_ONLY").as_deref() == Ok("1"));
            let needed = visible && (in_view || (!camera_only && shadow_regions.as_ref()
                .is_some_and(|regions| regions.intersects(centre, radius))));
            for &(draw, _) in &tracked.draws {
                live.set_hidden(draw, !needed);
            }
            let hands = self.cutscene.as_ref().or(held_cut)
                .and_then(|cut| cut.actor_weapons(tracked.object))
                .or_else(|| self.world.cutscene_weapons(tracked.object));
            if let Some(hands) = hands.filter(|_| needed) {
                for &(draw, slot) in &tracked.weapon_slots {
                    if let Some(&drawn) = hands.get(slot as usize) {
                        live.set_hidden(draw, drawn == tracked.sheathed.contains(&draw));
                    }
                }
            } else if needed && tracked.trees.sheathes {
                for &draw in &tracked.sheathed {
                    live.set_hidden(draw, tracked.drawn);
                }
                for &draw in &tracked.wielded {
                    live.set_hidden(draw, !tracked.drawn);
                }
            }
            profile::count("posed models", 1);
            if !needed && !self.dialogue_look.participates(tracked.object) {
                continue;
            }
            if in_view {
                profile::count("posed models in view", 1);
            }
            let interval = if tracked.object == self.lead() {
                1
            } else {
                pose_interval((centre - view.eye).length())
            };
            // One phase for all of a creature's parts, so they sample on the same frame and share a plain animation
            let phase = tracked.poses.first().map_or(0, |&p| p as u64);
            for &p in &tracked.poses {
                // The cutscene's palette replaces this one (see `CutscenePlay::pose`)
                if driven.contains(&p) {
                    continue;
                }
                let sample = speaker_of.contains_key(&p)
                    || special_of.contains_key(&p)
                    || playing_of.contains_key(&p)
                    || sampled_by_interval(
                        self.posed_at.get(p).copied().flatten(),
                        frame,
                        interval,
                        phase,
                    );
                if sample {
                    due.push(p);
                }
            }
        }

        profile::count("poses sampled", due.len() as u32);
        let mut sampled = std::mem::take(&mut self.sampled);
        sampled.clear();
        let mut dirty: Vec<(usize, usize)> = Vec::with_capacity(due.len());
        // Each due pose is classified on this thread, in due order (the layers, the ambient clip's plan and a
        // plain pose's animation come from `self`). The palettes that are sampled are jobs, computed together on
        // the worker threads (see `pose_palettes`); the loop below writes each pose when it comes up. A plain pose
        // whose animation an earlier pose of the frame sampled is copied from that pose's palette.
        let mut jobs: Vec<PoseJob> = Vec::new();
        let mut steps: Vec<Step> = Vec::with_capacity(due.len());
        for &p in &due {
            let pose = &scene.poses[p];
            let bones = pose.animation.skeleton.bone_count();
            if let Some(&i) = speaker_of.get(&p) {
                profile::count("pose path speaker", 1);
                // A held expression layers with the ordinary idle blink rather than freezing it.
                if speakers[i].2 {
                    if let Some(ti) = self.tracked.iter().position(|t| t.poses.contains(&p)) {
                        let mut job =
                            self.layer_job(ti, &pose.animation, elapsed, blink_near[ti], None);
                        job.face = Some(crate::face::node_deltas(
                            &speakers[i].0,
                            &pose.animation.skeleton,
                            &speakers[i].1,
                        ));
                        steps.push(Step::Job);
                        jobs.push(PoseJob::Layered(job));
                        continue;
                    }
                }
                // Compose the speaker's authored body state with its lips and facial expression.
                if let Some(&(ti, _, _)) = special_of.get(&p).filter(|&&(ti, _, looks)| {
                    looks
                        || self
                            .acting
                            .get(&self.tracked[ti].object)
                            .is_some_and(|a| a.dialogue)
                }) {
                    let (actor, deltas, _) = &speakers[i];
                    let job =
                        self.speaking_gesture_job(ti, &pose.animation, elapsed, actor, deltas);
                    steps.push(Step::Job);
                    jobs.push(PoseJob::Layered(job));
                } else {
                    steps.push(Step::Speaker(i));
                }
            } else if let Some(&(ti, body_layers, _)) = special_of.get(&p) {
                profile::count("pose path layered", 1);
                let idle = (!body_layers).then(|| playing_of.remove(&p)).flatten();
                let job = self.layer_job(ti, &pose.animation, elapsed, blink_near[ti], idle);
                steps.push(Step::Job);
                jobs.push(PoseJob::Layered(job));
            } else if let Some(playing) = playing_of.remove(&p) {
                profile::count("pose path ambient", 1);
                let idle_t = wrap(elapsed, pose.animation.clip.duration);
                let plan = self.plan_of(&pose.animation, &playing.clip);
                if crate::area_scene::pose_census_frame() == Some(frame) {
                    let untracked = plan.track_of_node().iter().filter(|t| t.is_none()).count();
                    println!(
                        "[census] frame {frame} ambient clip {} on {} bones: {untracked} of {bones} nodes untracked (on the idle)",
                        playing.clip.name, pose.animation.clip.name
                    );
                }
                steps.push(Step::Job);
                jobs.push(PoseJob::Ambient {
                    anim: Arc::clone(&pose.animation),
                    plan,
                    idle_t,
                    playing,
                });
            } else {
                profile::count("pose path plain", 1);
                let key = Arc::as_ptr(&pose.animation) as usize;
                match sampled.get(&key) {
                    Some(&first) => {
                        profile::count("pose plain shared", 1);
                        steps.push(Step::Copy(first));
                    }
                    None => {
                        sampled.insert(key, pose.base);
                        steps.push(Step::Job);
                        jobs.push(PoseJob::Plain {
                            anim: Arc::clone(&pose.animation),
                            t: elapsed,
                        });
                    }
                }
            }
        }
        let palettes = profile::time("pose palettes", || pose_palettes(&mut jobs));
        // Measure the composed, gaze-free pose first; this avoids feeding last frame's
        // correction back into the next solve. Only dialogue participants are inspected.
        if self.dialogue_look.engaged() {
            let owners: HashMap<usize, usize> = self
                .tracked
                .iter()
                .enumerate()
                .filter(|(_, t)| self.dialogue_look.participates(t.object))
                .flat_map(|(i, t)| t.poses.iter().copied().map(move |p| (p, i)))
                .collect();
            let mut eye_sets = HashMap::default();
            let mut job_index = 0;
            for (&p, step) in due.iter().zip(&steps) {
                if !matches!(step, Step::Job) {
                    continue;
                }
                let idx = job_index;
                job_index += 1;
                let Some(&ti) = owners.get(&p) else { continue };
                let tracked = &self.tracked[ti];
                if !self.dialogue_look.participates(tracked.object) {
                    continue;
                }
                let Some(model) = tracked.last else { continue };
                let eyes = posed_eyes(&scene.poses[p].animation.skeleton, &palettes[idx], model);
                if !eyes.is_empty() {
                    eye_sets.entry(tracked.object).or_insert(eyes);
                }
            }
            job_index = 0;
            for (&p, step) in due.iter().zip(&steps) {
                if !matches!(step, Step::Job) {
                    continue;
                }
                let idx = job_index;
                job_index += 1;
                let Some(&ti) = owners.get(&p) else { continue };
                let tracked = &self.tracked[ti];
                let Some(partner) = self.dialogue_look.partner(tracked.object) else {
                    continue;
                };
                let Some(target_eyes) = eye_sets.get(&partner) else {
                    continue;
                };
                let target = target_eyes.iter().map(|(_, e)| e.position).sum::<Vec3>()
                    / target_eyes.len() as f32;
                let PoseJob::Layered(job) = &mut jobs[idx] else {
                    continue;
                };
                if !job.gaze_eligible {
                    continue;
                }
                let Some(model) = tracked.last else { continue };
                let base_eyes = posed_eyes(&job.anim.skeleton, &palettes[idx], model);
                let authored_face_eye = base_eyes.iter().any(|(node, _)| {
                    job.face
                        .as_ref()
                        .and_then(|face| face.get(node))
                        .is_some_and(|(p, q, scale)| {
                            Vec3::from_array(*p).length_squared() > 1e-8
                                || Vec3::from_array(*scale).length_squared() > 1e-8
                                || Quat::from_array(*q).dot(Quat::IDENTITY).abs() < 0.99999
                        })
                });
                if job.gaze_head_eligible && !authored_face_eye && !base_eyes.is_empty() {
                    let skeleton = &job.anim.skeleton;
                    if let Some((head_index, head)) = skeleton
                        .nodes
                        .iter()
                        .enumerate()
                        .find(|(_, n)| n.name.eq_ignore_ascii_case("head"))
                    {
                        let authored = job
                            .face
                            .as_ref()
                            .and_then(|face| face.get(&head_index))
                            .is_some_and(|(p, q, scale)| {
                                Vec3::from_array(*p).length_squared() > 1e-8
                                    || Vec3::from_array(*scale).length_squared() > 1e-8
                                    || Quat::from_array(*q).dot(Quat::IDENTITY).abs() < 0.99999
                            });
                        if !authored {
                            if let Some(parent_bone) =
                                head.parent.and_then(|p| skeleton.nodes[p].bone)
                            {
                                if let (Some(inv), Some(skin)) = (
                                    skeleton.inverse_bind.get(parent_bone),
                                    palettes[idx].get(parent_bone),
                                ) {
                                    let parent = model
                                        * Mat4::from_cols_array(skin)
                                        * Mat4::from_cols_array(inv).inverse();
                                    let (_, parent_rotation, _) =
                                        parent.to_scale_rotation_translation();
                                    let position =
                                        base_eyes.iter().map(|(_, eye)| eye.position).sum::<Vec3>()
                                            / base_eyes.len() as f32;
                                    let forward = base_eyes
                                        .iter()
                                        .map(|(_, eye)| eye.forward)
                                        .sum::<Vec3>()
                                        .normalize_or_zero();
                                    let eye = super::talk_look::PosedEye {
                                        position,
                                        forward,
                                        neutral_forward: base_eyes[0].1.neutral_forward,
                                        up: base_eyes[0].1.up,
                                        parent_rotation,
                                    };
                                    if let Some(swing) = super::talk_look::eye_swing(eye, target) {
                                        if std::env::var_os("ORIGINS_EYE_DISABLE_SOLVE").is_none() {
                                            let swing = self.dialogue_look.smooth_swing(
                                                tracked.object,
                                                "head",
                                                parent_rotation,
                                                swing,
                                                frame,
                                                200.0,
                                            );
                                            job.gaze.push((
                                                head_index,
                                                Quat::IDENTITY.slerp(
                                                    swing,
                                                    self.dialogue_look.weight(tracked.object),
                                                ),
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                let headed = if job.gaze.is_empty() {
                    None
                } else {
                    Some(job.palette())
                };
                for (node, eye) in posed_eyes(
                    &job.anim.skeleton,
                    headed.as_deref().unwrap_or(&palettes[idx]),
                    model,
                ) {
                    // A non-neutral FaceFX eye channel is an authored look and wins.
                    if job
                        .face
                        .as_ref()
                        .and_then(|face| face.get(&node))
                        .is_some_and(|(p, q, scale)| {
                            Vec3::from_array(*p).length_squared() > 1e-8
                                || Vec3::from_array(*scale).length_squared() > 1e-8
                                || Quat::from_array(*q).dot(Quat::IDENTITY).abs() < 0.99999
                        })
                    {
                        if std::env::var_os("ORIGINS_EYE_DEBUG").is_some() && frame % 120 == 0 {
                            eprintln!(
                                "[eye-authored-face] frame {frame} actor {:?} node {node}",
                                tracked.object
                            );
                        }
                        continue;
                    }
                    if let Some(swing) = super::talk_look::eye_swing(eye, target) {
                        if std::env::var_os("ORIGINS_EYE_DISABLE_SOLVE").is_none() {
                            let name = &job.anim.skeleton.nodes[node].name;
                            let swing = self.dialogue_look.smooth_swing(
                                tracked.object,
                                name,
                                eye.parent_rotation,
                                swing,
                                frame,
                                360.0,
                            );
                            job.gaze.push((
                                node,
                                Quat::IDENTITY
                                    .slerp(swing, self.dialogue_look.weight(tracked.object)),
                            ));
                            // The upper lid follows a downward eye swing, in the same local-X
                            // closing direction as the installed blink, without replacing it.
                            let name = &job.anim.skeleton.nodes[node].name;
                            let lid_name = if name.eq_ignore_ascii_case("eye_left") {
                                "eyeblink_left"
                            } else {
                                "eyeblink_right"
                            };
                            if let Some(lid) = job
                                .anim
                                .skeleton
                                .nodes
                                .iter()
                                .position(|n| n.name.eq_ignore_ascii_case(lid_name))
                            {
                                let authored = job
                                    .face
                                    .as_ref()
                                    .and_then(|face| face.get(&lid))
                                    .is_some_and(|(p, q, scale)| {
                                        Vec3::from_array(*p).length_squared() > 1e-8
                                            || Vec3::from_array(*scale).length_squared() > 1e-8
                                            || Quat::from_array(*q).dot(Quat::IDENTITY).abs()
                                                < 0.99999
                                    });
                                if !authored {
                                    let forward = eye.forward.normalize_or_zero();
                                    let up = eye.up.normalize_or_zero();
                                    let turned = eye.parent_rotation
                                        * swing
                                        * eye.parent_rotation.inverse()
                                        * forward;
                                    let neutral = eye.neutral_forward.normalize_or_zero();
                                    let pitch = |ray: Vec3| ray.dot(up).atan2(ray.dot(neutral));
                                    let follow = (pitch(forward) - pitch(turned)).clamp(0.0, 10f32.to_radians())
                                        * 0.6
                                        * self.dialogue_look.weight(tracked.object);
                                    if follow > 0.0
                                        && std::env::var_os("ORIGINS_EYE_DISABLE_LID").is_none()
                                    {
                                        job.lid_follow.push((lid, Quat::from_rotation_x(follow)));
                                    }
                                }
                            }
                        }
                        if std::env::var_os("ORIGINS_EYE_DEBUG").is_some() && frame % 120 == 0 {
                            let angle = eye
                                .forward
                                .angle_between(target - eye.position)
                                .to_degrees();
                            eprintln!(
                                "[eye] frame {frame} actor {:?} node {node} before {angle:.2}",
                                tracked.object
                            );
                        }
                    }
                }
                if std::env::var_os("ORIGINS_EYE_DEBUG").is_some()
                    && frame % 120 == 0
                    && !job.gaze.is_empty()
                {
                    let result = job.palette();
                    for (node, eye) in posed_eyes(&job.anim.skeleton, &result, model) {
                        let angle = eye
                            .forward
                            .angle_between(target - eye.position)
                            .to_degrees();
                        eprintln!(
                            "[eye] frame {frame} actor {:?} node {node} after {angle:.2}",
                            tracked.object
                        );
                    }
                }
            }
        }
        // Diagnostic comparison uses both actors' final posed eye centres, including head motion.
        if std::env::var_os("ORIGINS_EYE_DEBUG").is_some() && frame % 120 == 0 {
            let mut final_eyes = HashMap::default();
            let mut i = 0;
            for (&p, step) in due.iter().zip(&steps) {
                if !matches!(step, Step::Job) {
                    continue;
                }
                let index = i;
                i += 1;
                let Some(tracked) = self.tracked.iter().find(|t| t.poses.contains(&p)) else {
                    continue;
                };
                if !self.dialogue_look.participates(tracked.object) {
                    continue;
                }
                let Some(model) = tracked.last else { continue };
                let adjusted = match &jobs[index] {
                    PoseJob::Layered(job) if !job.gaze.is_empty() => Some(job.palette()),
                    _ => None,
                };
                let eyes = posed_eyes(
                    &scene.poses[p].animation.skeleton,
                    adjusted.as_deref().unwrap_or(&palettes[index]),
                    model,
                );
                if !eyes.is_empty() {
                    final_eyes.entry(tracked.object).or_insert(eyes);
                }
            }
            for (&actor, eyes) in &final_eyes {
                let Some(other) = self
                    .dialogue_look
                    .partner(actor)
                    .and_then(|p| final_eyes.get(&p))
                else {
                    continue;
                };
                let target =
                    other.iter().map(|(_, e)| e.position).sum::<Vec3>() / other.len() as f32;
                for (node, eye) in eyes {
                    let angle = eye
                        .forward
                        .angle_between(target - eye.position)
                        .to_degrees();
                    let tag = self.world.object(actor).map_or("?", |o| o.tag.as_str());
                    eprintln!("[eye-final] frame {frame} actor {actor:?} {tag} node {node} error {angle:.2}");
                }
            }
        }
        profile::time("pose sampling", || {
            let mut palettes = palettes.into_iter();
            let mut job_index = 0;
            for (&p, step) in due.iter().zip(&steps) {
                let pose = &scene.poses[p];
                let bones = pose.animation.skeleton.bone_count();
                match *step {
                    Step::Speaker(i) => {
                        let (actor, deltas, _) = &speakers[i];
                        let out = &mut self.mirror[pose.base..pose.base + bones];
                        self.face.palette_into(
                            &pose.animation,
                            actor,
                            deltas,
                            elapsed,
                            &mut self.scratch,
                            out,
                        );
                    }
                    Step::Job => {
                        let base = palettes
                            .next()
                            .expect("a job's palette is computed before its pose is written");
                        let palette = match &jobs[job_index] {
                            PoseJob::Layered(job) if !job.gaze.is_empty() => job.palette(),
                            _ => base,
                        };
                        job_index += 1;
                        let end = pose.base + palette.len();
                        self.mirror[pose.base..end].copy_from_slice(&palette);
                    }
                    Step::Copy(first) => self.mirror.copy_within(first..first + bones, pose.base),
                }
                self.posed_at[p] = Some(frame);
                dirty.push((pose.base, bones));
            }
        });

        profile::time("motion adjustments", || {
            self.motion_pass(scene, view.eye, elapsed, frame, driven)
        });
        profile::time("palette upload", || {
            dirty.sort_unstable();
            let mut i = 0;
            while i < dirty.len() {
                let start = dirty[i].0;
                let mut end = start + dirty[i].1;
                i += 1;
                while i < dirty.len() && dirty[i].0 == end {
                    end += dirty[i].1;
                    i += 1;
                }
                if let Err(e) = live.write_palette(start, &self.mirror[start..end]) {
                    eprintln!("error: {e:#}");
                }
            }
        });
        self.due = due;
        self.sampled = sampled;
    }

    /// The skin matrices of a pose of the tracked creature `ti`: its idle, the combat stance over it
    /// by how far the stance has blended in, the walk or run over that by the locomotion blend, and
    /// the state it acts on top.
    pub(super) fn speaking_gesture_job(
        &mut self,
        ti: usize,
        anim: &Arc<Animation>,
        elapsed: f32,
        actor: &Actor,
        deltas: &[BoneDelta],
    ) -> LayerJob {
        // The face supplies the eyelids as well as the mouth, so omit the standalone idle blink.
        let mut job = self.layer_job(ti, anim, elapsed, false, None);
        job.face = Some(crate::face::node_deltas(actor, &anim.skeleton, deltas));
        job
    }

    /// The layers of the palette of pose `anim` of the tracked creature `ti` at `elapsed`, as an owned
    /// [`LayerJob`]: its idle, the combat stance over it by how far the stance has blended in, the walk
    /// or run over that by the locomotion blend, and the state it acts on top, with the blink over all when
    /// `blink_near` (the creature is within [`BLINK_RANGE`]). Each layer carries its track plan (see [`Self::plan_of`]).
    pub(super) fn layer_job(
        &mut self,
        ti: usize,
        anim: &Arc<Animation>,
        elapsed: f32,
        blink_near: bool,
        ambient: Option<crate::ambient_play::Playing>,
    ) -> LayerJob {
        let tracked = &self.tracked[ti];
        let loco = tracked.loco;
        let idle_t = wrap(elapsed, anim.clip.duration);
        let mut layers: Vec<(Option<Arc<AnimData>>, f32, f32)> = vec![(None, idle_t, 1.0)];
        let mut root = None;
        if let Some(playing) = ambient {
            let root_pose = if playing.presentation_root { death_root_pose } else { stationary_root_pose };
            root = root_pose(
                &anim.skeleton,
                &anim.clip,
                &playing.clip,
                playing.time,
                playing.weight,
            );
            layers.push((Some(playing.clip), playing.time, playing.weight));
        }
        let ranged = matches!(tracked.trees.weapon.as_deref(), Some("bow" | "cbow" | "staff"));
        // The combat stance over the idle, by how far it has blended in (see `update_locomotion`)
        if let Some(ready) = tracked.ready.as_ref() {
            if tracked.stance > 1e-3 {
                let t = wrap(elapsed, ready.duration);
                if ranged {
                    root = death_root_pose(&anim.skeleton, &anim.clip, ready, t, tracked.stance);
                }
                layers.push((Some(Arc::clone(ready)), t, tracked.stance));
            }
        }
        if loco.blend > 1e-3 {
            let (clip, t) = self.locomotion_clip(tracked);
            let plan = layer_plan(&mut self.layer_plans, anim, &clip);
            // A creature without a movement state can borrow a shared gait only if its rig
            // matches. Shared node names alone can otherwise twist an unrelated creature.
            if plan.rig_compatible() {
                root = locomotion_root_pose(&anim.skeleton, &clip, t, loco.blend).or(root);
                layers.push((Some(clip), t, loco.blend));
            }
        }
        if let Some((talk, (clip, speed))) = self.talk.as_ref().and_then(|talk| {
            talk.stage_poses.get(&tracked.object).map(|pose| (talk, pose))
        }) {
            let plan = layer_plan(&mut self.layer_plans, anim, clip);
            if plan.rig_compatible() {
                let time = wrap(talk.line_clock * speed, clip.duration);
                root = death_root_pose(&anim.skeleton, &anim.clip, clip, time, 1.0);
                layers.push((Some(clip.clone()), time, 1.0));
            }
        }
        // Check line gestures as well as stage clips. A gesture picked from a fallback
        // tree can still resolve by name on the wrong body, including during a fade.
        let acting_state = self.acting.get(&tracked.object);
        let fading = acting_state.and_then(|a| a.fading(self.elapsed));
        let fading_dialogue = acting_state.and_then(|a| a.from.as_ref()).is_some_and(|a| a.dialogue);
        if let Some((clip, t, weight)) = fading.filter(|(clip, _, _)| {
            !fading_dialogue || layer_plan(&mut self.layer_plans, anim, clip).rig_compatible()
        }) {
            layers.push((Some(clip), t, weight));
        }
        let acting = acting_state.and_then(|a| a.at(self.elapsed));
        let is_dialogue = acting_state.is_some_and(|a| a.dialogue);
        if let Some((clip, t, weight)) = acting.filter(|(clip, _, _)| {
            !is_dialogue || layer_plan(&mut self.layer_plans, anim, clip).rig_compatible()
        }) {
            // These actions author their height or facing relative to the idle.
            if acting_state.is_some_and(|a| a.dying || (ranged && a.weapon_swing))
                || crate::ambient_play::grounded_activity(&clip)
            {
                root = death_root_pose(&anim.skeleton, &anim.clip, &clip, t, weight);
            } else if acting_state.is_some_and(|a| a.saved_loop) {
                root = stationary_root_pose(&anim.skeleton, &anim.clip, &clip, t, weight);
            }
            layers.push((Some(clip), t, weight));
        }
        // The blink goes over the state, so it holds the eyelids whatever the state does to them.
        // It is an additive overlay: its keys are offsets, resting at the identity.
        let additive_from = layers.len();
        layers.extend(
            self.ambient_look
                .layers(
                    &mut self.anim,
                    tracked.trees.overlay.as_deref(),
                    tracked.object,
                    &anim.skeleton,
                )
                .into_iter()
                .flatten()
                .map(|(clip, time)| (Some(clip), time, 1.0)),
        );
        // Authored eye poses take precedence. The existing blink still layers afterward.
        let gaze_active = self.dialogue_eye_contact && self.dialogue_look.active(tracked.object);
        let authored = |names: &[&str], ignore_idle: bool| {
            gaze_active
                && layers.iter().any(|(clip, _, weight)| {
                    if *weight <= 1e-3 {
                        return false;
                    }
                    let idle = clip.is_none();
                    if idle && ignore_idle {
                        return false;
                    }
                    let clip = clip.as_deref().unwrap_or(&anim.clip);
                    names.iter().any(|name| {
                        let Some(track) = clip.track(name) else {
                            return false;
                        };
                        // The idle often contains constant bind-pose eye keys. These are the rest
                        // pose, rather than authored gaze. Any other keyed eye pose wins.
                        let Some(bind) = anim
                            .skeleton
                            .nodes
                            .iter()
                            .find(|n| n.name.eq_ignore_ascii_case(name))
                            .map(|n| n.bind)
                        else {
                            return false;
                        };
                        let has_keys = !track.rotations.is_empty()
                            || !track.positions.is_empty()
                            || !track.scales.is_empty();
                        if !idle {
                            return has_keys;
                        }
                        track.rotations.iter().any(|(_, q)| {
                            glam::Quat::from_array(*q)
                                .dot(glam::Quat::from_array(bind.rotation))
                                .abs()
                                < 0.99999
                        }) || track.positions.iter().any(|(_, p)| {
                            glam::Vec3::from_array(*p)
                                .distance(glam::Vec3::from_array(bind.translation))
                                > 1e-4
                        }) || track.scales.iter().any(|(_, p)| {
                            glam::Vec3::from_array(*p).distance(glam::Vec3::from_array(bind.scale))
                                > 1e-4
                        })
                    })
                })
        };
        let authored_head = authored(&["head", "neck"], true);
        let authored_eyes = authored(&["eye_Left", "eye_Right"], false);
        let gaze_eligible = gaze_active && !authored_eyes;
        if std::env::var_os("ORIGINS_EYE_DEBUG").is_some()
            && self.frame % 120 == 0
            && self.dialogue_look.participates(tracked.object)
        {
            eprintln!(
                "[eye-eligibility] frame {} actor {:?} active {} authored_head {} authored_eyes {}",
                self.frame, tracked.object, gaze_active, authored_head, authored_eyes
            );
        }
        let blink_clip = tracked
            .trees
            .face
            .as_ref()
            .and_then(|actor| self.blinks.get(actor))
            .or(self.blink.as_ref());
        if let (true, true, Some(clip)) = (tracked.blink, blink_near, blink_clip) {
            let (_, t, weight) = blink_layer(clip, tracked.object, elapsed);
            if blink_log() {
                eprintln!(
                    "[blink] object {:?} actor {:?} clip {} tracks {} t {t:.3} weight {weight} bones {}",
                    tracked.object,
                    tracked.trees.face,
                    clip.name,
                    clip.tracks.len(),
                    anim.skeleton.bone_count()
                );
            }
            layers.push((Some(Arc::clone(clip)), t, weight));
        }
        let plans = layers
            .iter()
            .map(|(clip, _, _)| clip.as_ref().map(|clip| self.plan_of(anim, clip)))
            .collect();
        LayerJob {
            anim: Arc::clone(anim),
            layers,
            additive_from,
            root,
            plans,
            face: None,
            gaze_eligible,
            gaze_head_eligible: gaze_active && !authored_head,
            gaze: Vec::new(),
            lid_follow: Vec::new(),
        }
    }

    /// The track plan of `anim`'s skeleton with `clip`, from the cache (`layer_plans`), built on the first ask.
    /// The cache holds both, so their addresses (the keys) are not reused while it lives; it is cleared with the
    /// area (see `adopt`). This is the plan the layered and ambient palettes sample with.
    pub(super) fn plan_of(&mut self, anim: &Arc<Animation>, clip: &Arc<AnimData>) -> Arc<SkinPlan> {
        layer_plan(&mut self.layer_plans, anim, clip)
    }
}

fn layer_plan(
    plans: &mut HashMap<(usize, usize), super::LayerPlan>,
    anim: &Arc<Animation>,
    clip: &Arc<AnimData>,
) -> Arc<SkinPlan> {
    let key = (Arc::as_ptr(anim) as usize, Arc::as_ptr(clip) as usize);
    let entry = plans.entry(key).or_insert_with(|| {
        (
            Arc::clone(anim),
            Arc::clone(clip),
            Arc::new(SkinPlan::new(&anim.skeleton, clip)),
        )
    });
    Arc::clone(&entry.2)
}

/// The world transform of the crust hook `hook` of `object`, in the frame's pose. The exe binds a crust's
/// hook to the node of the target with the same body part (MMH field 6235, `crusts.gda`), never by name
/// (`FUN_00591460` reads the part into the node; DAOrigins.exe has no `CrustHook` text, and the sword crusts name
/// `CrustHook3` and `CrustHook5` while their part is 1, "Default", which the weapons' models carry on their
/// blades). So a hook with a part is looked up, in order: in the weapon the item of its effect is (`hook.slot`,
/// the shown copy first), else any weapon; in the creature's models, by part; and last by name as before.
/// A hook with no part, or one no model has by part, takes the hook's own node in the first of the creature's
/// models that has it, at its bone's skinned place (the weapons' skinning, see `creature_model::attach_point`),
/// or the bone it hangs from on the humanoid armour (`creature_model::crust_hook_bone`). None if no model
/// has either node, or the creature is not in the scene.
pub(super) fn hook_world(
    tracked: &[Tracked],
    mirror: &[Bone],
    scene: &Scene,
    object: ObjectId,
    hook: &crate::vfx_play::HookRef,
) -> Option<glam::Mat4> {
    let name = hook.name.as_str();
    let Some(tracked) = tracked.iter().find(|t| t.object == object) else {
        hook_log(format_args!(
            "hook {name}: {object:?} is not a tracked object"
        ));
        return None;
    };
    let Some(placement) = tracked.last else {
        hook_log(format_args!(
            "hook {name}: {object:?} has no placement this frame"
        ));
        return None;
    };
    if let Some(part) = hook.part {
        if let Some(world) = weapon_hook_world(tracked, mirror, scene, placement, part, hook.slot) {
            hook_log(format_args!(
                "hook {name} (part {part}): {object:?} weapon at {:.2?}",
                world.w_axis.truncate()
            ));
            return Some(world);
        }
    }
    // The creature's own node of the hook's part, else the hook's own node by name
    let by_part = hook.part.and_then(|part| {
        tracked.poses.iter().find_map(|&p| {
            let skeleton = &scene.poses.get(p)?.animation.skeleton;
            skeleton
                .nodes
                .iter()
                .find(|n| n.crust_part == Some(part))
                .map(|n| (n.name.as_str(), part))
        })
    });
    // The hook's own node first, else the bone it hangs from on the humanoid armour (see
    // `creature_model::crust_hook_bone`): a creature whose models have no hook node is placed by it
    let (search_name, part) = match by_part {
        Some((node, part)) => (node, Some(part)),
        None => (name, None),
    };
    let bone = match part {
        Some(_) => None,
        None => crate::creature_model::crust_hook_bone(name),
    };
    for (node, needs_bone) in hook_search_order(search_name, bone) {
        for &p in &tracked.poses {
            let Some(pose) = scene.poses.get(p) else {
                continue;
            };
            let skeleton = &pose.animation.skeleton;
            // A node of the part is the one the part names, not another model's node of the same name
            if let Some(part) = part {
                let right = skeleton
                    .nodes
                    .iter()
                    .any(|n| n.name.eq_ignore_ascii_case(node) && n.crust_part == Some(part));
                if !right {
                    continue;
                }
            }
            let Some(point) = crate::creature_model::attach_point(skeleton, node) else {
                hook_log(format_args!(
                    "hook {name}: pose {p} of {object:?} ({} nodes) has no node {node}",
                    skeleton.nodes.len()
                ));
                continue;
            };
            if needs_bone && point.bone.is_none() {
                hook_log(format_args!(
                    "hook {name}: node {node} of pose {p} of {object:?} hangs from no bone (a static bind point)"
                ));
                continue;
            }
            // The palette holds `world(anim) * inverse_bind` per bone, so the node's place is
            // palette * bind
            let local = match point.bone {
                Some(bone) => {
                    let Some(palette) = mirror.get(pose.base + bone) else {
                        hook_log(format_args!(
                            "hook {name}: bone {bone} of pose {p} is not in the palette"
                        ));
                        continue;
                    };
                    glam::Mat4::from_cols_array(palette) * point.bind
                }
                None => point.bind,
            };
            let world = placement * local;
            hook_log(format_args!(
                "hook {name} (node {node}, part {part:?}): {object:?} pose {p} (bone {:?}) at {:.2?}",
                point.bone,
                world.w_axis.truncate()
            ));
            return Some(world);
        }
    }
    hook_log(format_args!(
        "hook {name}: none of the {} poses of {object:?} has the node or its bone",
        tracked.poses.len()
    ));
    None
}

/// The weapon hook of body part `part` a crust is bound to: the weapons of the hand slot `slot` if the effect belongs
/// to one item, else any; the copy that is shown (in the hand when the weapons are `drawn`, else the sheathed one)
/// comes first. The weapon and the hook's bind transform from the weapon model's root.
fn pick_weapon_hook(
    weapons: &[crate::creature_model::WeaponHooks],
    drawn: bool,
    part: u32,
    slot: Option<u32>,
) -> Option<(&crate::creature_model::WeaponHooks, glam::Mat4)> {
    let candidates = || {
        weapons
            .iter()
            .filter(|w| slot.is_none_or(|s| w.slot == s))
            .filter_map(|w| {
                let (_, hook) = w.hooks.iter().find(|(p, _)| *p == part)?;
                Some((w, *hook))
            })
    };
    candidates()
        .find(|(w, _)| w.sheathed == !drawn)
        .or_else(|| candidates().next())
}

/// The world transform of the hook of body part `part` on one of the creature's weapons (see
/// [`pick_weapon_hook`]). The weapon hangs from its host's bone and follows its palette
/// (`creature_model::pin_weapons`): `placement * palette[bone] * bind * hook`.
fn weapon_hook_world(
    tracked: &Tracked,
    mirror: &[Bone],
    scene: &Scene,
    placement: glam::Mat4,
    part: u32,
    slot: Option<u32>,
) -> Option<glam::Mat4> {
    let (w, hook) = pick_weapon_hook(&tracked.weapon_hooks, tracked.drawn, part, slot)?;
    Some(placement * weapon_local(w, mirror, scene)? * hook)
}

/// The weapon model's root in the creature's space: the attach node's bone palette entry times its bind.
fn weapon_local(
    w: &crate::creature_model::WeaponHooks,
    mirror: &[Bone],
    scene: &Scene,
) -> Option<glam::Mat4> {
    Some(match w.bone {
        Some(bone) => {
            let pose = scene.poses.get(w.pose?)?;
            glam::Mat4::from_cols_array(mirror.get(pose.base + bone)?) * w.bind
        }
        None => w.bind,
    })
}

/// The two edges of the trail ribbon of each shown weapon of `tracked`, in the world, with the weapon's index in
/// `weapon_hooks` and the trail's duration. The trail node (`wtrl`) sits on the weapon's cutting edge; the ribbon spans
/// its segment length along the weapon's axis (Z) about it (GUESSED: the segment length is 0.14 to 0.33 on an axe and
/// about 0.9 on a sword, so it is the extent that is dragged, not a step).
pub(super) fn weapon_trail_edges(
    tracked: &Tracked,
    mirror: &[Bone],
    scene: &Scene,
) -> Vec<(usize, [glam::Vec3; 2], f32)> {
    let Some(placement) = tracked.last else {
        return Vec::new();
    };
    tracked
        .weapon_hooks
        .iter()
        .enumerate()
        .filter(|(_, w)| w.sheathed == !tracked.drawn)
        .filter_map(|(i, w)| {
            let (node, trail) = w.trail.as_ref()?;
            let world = placement * weapon_local(w, mirror, scene)? * *node;
            let half = trail.segment_length * 0.5;
            let edge = |z: f32| world.transform_point3(glam::Vec3::new(0.0, 0.0, z));
            Some((i, [edge(-half), edge(half)], trail.duration))
        })
        .collect()
}

/// The nodes a crust hook is looked up by, in order, each with whether it must hang from a bone: the hook's own
/// node when a bone moves it, else the bone the hook belongs to on the humanoid armour, else the hook's own node
/// as a static point. A hook node under no bone is the bind pose's point (the gloves' cast hooks are the hands
/// with the arms out, 0.5 m to the side of Loghain and Morrigan, where the ice sword's particles floated).
pub(super) fn hook_search_order<'a>(name: &'a str, bone: Option<&'a str>) -> Vec<(&'a str, bool)> {
    let mut order = vec![(name, true)];
    order.extend(bone.map(|b| (b, false)));
    order.push((name, false));
    order
}

/// Print a hook's line with `DAO_VFX_LOG`, at most 60 of them in a run (the hooks are read every frame).
fn hook_log(message: std::fmt::Arguments<'_>) {
    static LINES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if crate::vfx_play::log_on() && LINES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 60 {
        println!("[vfx] {message}");
    }
}

/// The state a placeable is to be posed in at the start, when it is not the one it was built in: the world's state
/// (the instance's own or a save's) if it differs from the blueprint's.
pub(super) fn state_to_pose(built: i32, current: Option<i32>) -> Option<i32> {
    current.filter(|&state| state != built)
}

#[cfg(test)]
mod tests {
    use super::*;
    use render::anim_dragonage::{
        skin_palette_layers, skin_palette_layers_additive, transform_matrix, Mat4, SkeletonNode,
        Track, TrackIndex, Transform, MAT4_IDENTITY,
    };

    /// A skeleton of bones, all children of the first one, each with its bind pose.
    fn skeleton(names: &[&str]) -> Skeleton {
        let nodes = names
            .iter()
            .enumerate()
            .map(|(i, name)| SkeletonNode {
                name: name.to_string(),
                parent: i.checked_sub(1).map(|_| 0),
                bone: Some(i),
                crust_part: None,
                bind: Transform::default(),
            })
            .collect();
        Skeleton {
            animation_scale: [1.0; 3],
            nodes,
            bone_nodes: (0..names.len()).collect(),
            inverse_bind: vec![MAT4_IDENTITY; names.len()],
        }
    }

    #[test]
    fn posed_eye_skips_missing_bones_and_selects_mirrored_bind_axis() {
        let mut skel = skeleton(&["Root", "Head", "eye_Left", "eye_Right"]);
        skel.nodes[3].bone = None;
        let eyes = posed_eyes(&skel, &[MAT4_IDENTITY; 4], glam::Mat4::IDENTITY);
        assert_eq!(eyes.len(), 1);
        assert!(eyes[0].1.forward.dot(-Vec3::Y) > 0.999);
        let rotated = glam::Mat4::from_rotation_z(std::f32::consts::PI);
        skel.inverse_bind[2] = rotated.inverse().to_cols_array();
        let eyes = posed_eyes(&skel, &[MAT4_IDENTITY; 4], glam::Mat4::IDENTITY);
        assert_eq!(eyes.len(), 1);
        assert!(eyes[0].1.forward.dot(-Vec3::Y) > 0.999);
        assert!(
            posed_eyes(&skeleton(&["Root"]), &[MAT4_IDENTITY], glam::Mat4::IDENTITY).is_empty()
        );
    }

    /// A clip with one constant rotation track per `(bone, rotation)`.
    fn clip(duration: f32, tracks: &[(&str, [f32; 4])]) -> AnimData {
        AnimData {
            additive: false,
            ignore_scale: false,
            name: "test".into(),
            duration,
            tracks: tracks
                .iter()
                .map(|&(bone, q)| Track {
                    bone: bone.into(),
                    positions: Vec::new(),
                    rotations: vec![(0.0, q), (duration, q)],
                    scales: Vec::new(),
                })
                .collect(),
            skipped: Vec::new(),
            index: TrackIndex::default(),
        }
    }

    /// The quaternion of a rotation of `angle` radians about the z axis.
    fn about_z(angle: f32) -> [f32; 4] {
        let (s, c) = (angle * 0.5).sin_cos();
        [0.0, 0.0, s, c]
    }

    fn approx_mat(a: &Mat4, b: &Mat4) -> bool {
        a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    /// A skeleton whose lid bones rest a quarter turn about x, 4 cm from the origin, as the head's do.
    fn lid_skeleton() -> Skeleton {
        let mut skel = skeleton(&["Root", "Spine", "eyeBlink_Left", "lowLid_Left"]);
        assert!(has_eyelids(&skel));
        let half = std::f32::consts::FRAC_1_SQRT_2;
        for lid in [2, 3] {
            skel.nodes[lid].bind = Transform {
                translation: [0.036, -0.066, -0.016],
                rotation: [half, 0.0, 0.0, half],
                ..Transform::default()
            };
        }
        skel
    }

    /// The palette of the lid skeleton under an idle, with `blink` over it as an additive layer.
    fn lid_palette(blink: Option<&AnimData>) -> Vec<Mat4> {
        let idle = clip(1.0, &[]);
        let mut layers = vec![(&idle, 0.0, 1.0)];
        if let Some(blink) = blink {
            layers.push(blink_layer(blink, ObjectId(7), 3.0));
        }
        skin_palette_layers_additive(&lid_skeleton(), &layers, 1, None)
    }

    #[test]
    fn a_hook_with_no_bone_is_looked_up_after_its_body_bone() {
        assert_eq!(
            hook_search_order("CrustHook3", Some("LeftWrist")),
            vec![
                ("CrustHook3", true),
                ("LeftWrist", false),
                ("CrustHook3", false)
            ]
        );
        assert_eq!(
            crate::creature_model::crust_hook_bone("CrustHook3"),
            Some("LeftWrist")
        );
        assert_eq!(
            crate::creature_model::crust_hook_bone("crusthook2"),
            Some("RightWrist")
        );
        assert_eq!(
            hook_search_order("CrustHook19", None),
            vec![("CrustHook19", true), ("CrustHook19", false)]
        );
    }

    #[test]
    fn a_blink_at_rest_leaves_the_lids_in_their_bind_pose() {
        // The clip rests at the identity rotation and a zero translation. Taken as a pose, that
        // turned the lid bones a quarter turn and put them at the head's origin; as an offset it
        // changes nothing.
        let rest = [0.0, 0.0, 0.0, 1.0];
        let blink = clip(20.0, &[("eyeblink_left", rest), ("lowlid_left", rest)]);
        let without = lid_palette(None);
        let with = lid_palette(Some(&blink));
        for bone in 0..4 {
            assert!(approx_mat(&with[bone], &without[bone]), "bone {bone} moved");
        }
    }

    #[test]
    fn a_blink_turns_one_lid_from_its_bind_pose() {
        let blink = clip(20.0, &[("eyeblink_left", about_z(0.5))]);
        let without = lid_palette(None);
        let with = lid_palette(Some(&blink));
        // Only the upper left lid moves
        for bone in [0, 1, 3] {
            assert!(approx_mat(&with[bone], &without[bone]), "bone {bone} moved");
        }
        assert!(!approx_mat(&with[2], &without[2]));
        // The offset follows the bind rotation, and the bone stays where it was
        let bind = lid_skeleton().nodes[2].bind;
        let expected = transform_matrix(&Transform {
            translation: bind.translation,
            rotation: render::anim_dragonage::quat_mul(bind.rotation, about_z(0.5)),
            ..Transform::default()
        });
        assert!(approx_mat(&with[2], &expected));
    }

    #[test]
    fn a_blink_at_its_peak_moves_both_upper_lids_by_the_clips_full_rotation() {
        // The install's blink peaks at 40.7 degrees about x on the upper lids, which are
        // `eyeBlink_*`; the lower lids turn the other way. The whole rotation must reach the bones.
        let half = 40.7f32.to_radians() * 0.5;
        let upper = [half.sin(), 0.0, 0.0, half.cos()];
        let lower = [-0.089, 0.0, 0.0, 0.996];
        let blink = clip(
            20.0,
            &[
                ("eyeblink_left", upper),
                ("eyeblink_right", upper),
                ("lowlid_left", lower),
            ],
        );
        let mut skel = skeleton(&[
            "Root",
            "Spine",
            "eyeBlink_Left",
            "eyeBlink_Right",
            "lowLid_Left",
        ]);
        let quarter = std::f32::consts::FRAC_1_SQRT_2;
        for lid in [2, 3, 4] {
            skel.nodes[lid].bind.rotation = [quarter, 0.0, 0.0, quarter];
        }
        let idle = clip(1.0, &[]);
        let rest = skin_palette_layers_additive(&skel, &[(&idle, 0.0, 1.0)], 1, None);
        let layer = blink_layer(&blink, ObjectId(7), 3.0);
        let peak = skin_palette_layers_additive(&skel, &[(&idle, 0.0, 1.0), layer], 1, None);
        // A lid turned from a quarter turn to a quarter turn plus the clip's: its y axis moves by 40.7 degrees
        let axis_angle = |m: &Mat4| m[5].clamp(-1.0, 1.0).acos().to_degrees();
        for lid in [2, 3] {
            let moved = axis_angle(&peak[lid]) - axis_angle(&rest[lid]);
            assert!((moved - 40.7).abs() < 0.1, "lid {lid} turned {moved}");
        }
        let lower_turn = axis_angle(&peak[4]) - axis_angle(&rest[4]);
        assert!(
            (lower_turn + 10.2).abs() < 0.3,
            "lower lid turned {lower_turn}"
        );
    }

    #[test]
    fn scripts_can_disable_and_restore_an_authored_colour_grade() {
        use viewer::gamma::hsl_matrix;

        let authored = Some(hsl_matrix(0.0, 0.4, 1.0, 1.0));
        let mut fx = FrameEffect::default();
        assert_eq!(area_colour_matrix(None, authored), authored);
        fx.enabled = Some(false);
        assert_eq!(area_colour_matrix(Some(&fx), authored), None);
        fx.enabled = Some(true);
        assert_eq!(area_colour_matrix(Some(&fx), authored), authored);

        fx.params.insert("saturation".into(), 0.8);
        assert_eq!(
            area_colour_matrix(Some(&fx), authored),
            Some(hsl_matrix(0.0, 0.8, 1.0, 1.0))
        );
        fx.enabled = Some(false);
        assert_eq!(area_colour_matrix(Some(&fx), authored), None);
    }

    #[test]
    fn creature_without_eyelids_is_unchanged() {
        let skel = skeleton(&["Root", "Spine", "Head"]);
        assert!(!has_eyelids(&skel));
        let idle = clip(1.0, &[]);
        let pose = skin_palette_layers(&skel, &[(&idle, 0.0, 1.0)]);
        for m in &pose {
            assert!(approx_mat(m, &MAT4_IDENTITY));
        }
    }

    #[test]
    fn creatures_blink_at_different_times() {
        let blink = clip(20.0, &[("eyeblink_left", about_z(0.5))]);
        let (_, a, w) = blink_layer(&blink, ObjectId(1), 5.0);
        let (_, b, _) = blink_layer(&blink, ObjectId(2), 5.0);
        assert_eq!(w, 1.0);
        assert!((0.0..20.0).contains(&a) && (0.0..20.0).contains(&b));
        assert!((a - b).abs() > 1e-3);
    }

    /// Forty layered jobs over two skeletons, each at its own clock, with a clip layer and an idle only.
    fn jobs() -> Vec<LayerJob> {
        let stance = Arc::new(clip(
            2.0,
            &[("Head", about_z(0.3)), ("Spine", about_z(-0.2))],
        ));
        let walk = Arc::new(clip(1.5, &[("Spine", about_z(0.7))]));
        let idle = clip(3.0, &[("Root", about_z(0.1)), ("Head", about_z(0.4))]);
        let animations = [
            Arc::new(Animation::new(
                skeleton(&["Root", "Spine", "Head"]),
                idle.clone(),
            )),
            Arc::new(Animation::new(skeleton(&["Root", "Head"]), idle)),
        ];
        (0..40)
            .map(|i| {
                let t = i as f32 * 0.173;
                let layers = vec![
                    (None, wrap(t, 3.0), 1.0),
                    (Some(Arc::clone(&stance)), wrap(t, 2.0), 0.4),
                    (
                        Some(Arc::clone(&walk)),
                        wrap(t * 0.5, 1.5),
                        (i % 3) as f32 * 0.5,
                    ),
                ];
                let anim = Arc::clone(&animations[i % 2]);
                let additive_from = layers.len();
                let plans = layers
                    .iter()
                    .map(|(clip, _, _)| {
                        clip.as_ref()
                            .map(|clip| Arc::new(SkinPlan::new(&anim.skeleton, clip)))
                    })
                    .collect();
                LayerJob {
                    anim,
                    additive_from,
                    layers,
                    root: None,
                    plans,
                    face: None,
                    gaze_eligible: false,
                    gaze_head_eligible: false,
                    gaze: Vec::new(),
                    lid_follow: Vec::new(),
                }
            })
            .collect()
    }

    #[test]
    fn pose_palettes_on_worker_threads_are_the_same_as_in_order() {
        // Layered, ambient and plain poses are split over worker threads together. Each palette must be the one
        // the frame's thread gives, bit for bit.
        let mut jobs: Vec<PoseJob> = jobs().into_iter().map(PoseJob::Layered).collect();
        let idle = clip(2.0, &[("Spine", about_z(0.5)), ("Arm", about_z(0.2))]);
        let ambient = Arc::new(clip(1.0, &[("Arm", about_z(-0.9))]));
        let anim = Arc::new(Animation::new(skeleton(&["Root", "Spine", "Arm"]), idle));
        let plan = Arc::new(SkinPlan::new(&anim.skeleton, &ambient));
        for i in 0..40 {
            let t = i as f32 * 0.137;
            jobs.push(PoseJob::Plain {
                anim: Arc::clone(&anim),
                t,
            });
            jobs.push(PoseJob::Ambient {
                anim: Arc::clone(&anim),
                plan: Arc::clone(&plan),
                idle_t: wrap(t, 2.0),
                playing: crate::ambient_play::Playing {
                    clip: Arc::clone(&ambient),
                    time: wrap(t, 1.0),
                    weight: 0.5,
                    presentation_root: false,
                },
            });
        }
        let in_order: Vec<Vec<Bone>> = jobs
            .iter()
            .map(|job| job.palette(&mut Vec::new()))
            .collect();
        let threaded = pose_palettes_with_threads(&mut jobs, 4);
        assert_eq!(threaded.len(), jobs.len());
        assert_eq!(threaded, in_order);

        jobs.reverse();
        assert!(pose_palettes_with_threads(&mut jobs, 4)
            .into_iter()
            .eq(in_order.into_iter().rev()));
    }

    #[test]
    fn a_planned_layer_palette_is_the_one_the_name_lookups_give() {
        // The plans only replace the lookups of each node's track: the palette is the same bit for bit.
        for job in jobs() {
            let layers: Vec<(&AnimData, f32, f32)> = job
                .layers
                .iter()
                .map(|(clip, t, w)| (clip.as_deref().unwrap_or(&job.anim.clip), *t, *w))
                .collect();
            let by_name =
                skin_palette_layers_additive(&job.anim.skeleton, &layers, job.additive_from, None);
            assert!(job.palette() == by_name);
        }
    }

    #[test]
    fn an_ambient_clip_leaves_the_nodes_it_has_no_track_for_on_the_idle() {
        // The ambient clip animates only the arm: the spine stays where the idle has it (not the bind pose,
        // which the blend this replaced pulled it to at full weight, a T-pose in part of the body).
        let idle = clip(2.0, &[("Spine", about_z(0.5)), ("Arm", about_z(0.2))]);
        let ambient = Arc::new(clip(1.0, &[("Arm", about_z(-0.9))]));
        let anim = Animation::new(skeleton(&["Root", "Spine", "Arm"]), idle.clone());
        let playing = crate::ambient_play::Playing {
            clip: Arc::clone(&ambient),
            time: 0.5,
            weight: 1.0,
            presentation_root: false,
        };
        let plan = SkinPlan::new(&anim.skeleton, &ambient);
        let palette = ambient_palette(&anim, &plan, 0.0, &playing, &mut Vec::new());
        let idle_only = skin_palette_layers(&anim.skeleton, &[(&idle, 0.0, 1.0)]);
        let bind = MAT4_IDENTITY;
        // The spine is the idle's, the arm the ambient clip's over it
        assert!(approx_mat(&palette[1], &idle_only[1]));
        assert!(!approx_mat(&palette[1], &bind));
        let arm = skin_palette_layers(&anim.skeleton, &[(&idle, 0.0, 1.0), (&*ambient, 0.5, 1.0)]);
        assert!(approx_mat(&palette[2], &arm[2]));
    }

    #[test]
    fn a_mirror_grows_to_the_scene_palette_and_holds_a_pose_past_the_old_end() {
        // A creature whose palette range lies past the mirror's end (the scene grew under the mirror) is
        // sampled into the grown mirror, not skipped and left with the old content.
        let mut mirror = vec![MAT4_IDENTITY; 4];
        let mut posed_at: Vec<Option<u64>> = Vec::new();
        grow_mirror(&mut mirror, &mut posed_at, 10, 3);
        assert_eq!(mirror.len(), 10);
        assert_eq!(posed_at, vec![None; 3]);
        // A pose of three bones at 6 (beyond the old 4): its idle palette is written, not the bind pose
        let skel = skeleton(&["Root", "Spine", "Head"]);
        let idle = clip(2.0, &[("Spine", about_z(0.5))]);
        let anim = Animation::new(skel, idle.clone());
        let palette = render::anim_dragonage::skin_palette_layers_planned(
            &anim.skeleton,
            &[anim.plan()],
            &[(&idle, 0.0, 1.0)],
            1,
            None,
        );
        let base = 6;
        mirror[base..base + palette.len()].copy_from_slice(&palette);
        assert!(approx_mat(&mirror[base + 1], &palette[1]));
        assert!(!approx_mat(&mirror[base + 1], &MAT4_IDENTITY));
    }

    #[test]
    fn a_pose_skipped_out_of_view_is_sampled_on_its_first_frame_back() {
        // A pose last sampled 500 frames ago (it was out of view meanwhile) is due at any interval,
        // and one sampled the frame before is due only once its interval has passed.
        assert!(sampled_by_interval(Some(10), 510, 4, 0));
        assert!(sampled_by_interval(Some(10), 14, 4, 2));
        assert!(!sampled_by_interval(Some(10), 13, 4, 0));
        assert!(sampled_by_interval(None, 13, 4, 0));
    }

    /// The far poses spread over the frames of their interval (pass 442 found every far pose of
    /// Landsmeet sampled on the same fourth frame, about 8 ms): in steady state, four poses at an
    /// interval of 4 sample one a frame, each every fourth frame.
    #[test]
    fn far_poses_sample_on_their_own_frame_of_the_interval() {
        let mut posed_at = [Some(0u64); 4];
        for frame in 1..=40u64 {
            let due: Vec<usize> = (0..4)
                .filter(|&p| sampled_by_interval(posed_at[p], frame, 4, p as u64))
                .collect();
            for &p in &due {
                posed_at[p] = Some(frame);
            }
            if frame > 8 {
                assert_eq!(due.len(), 1, "frame {frame}");
            }
        }
    }

    /// DUMP (pass 288): how far the blink's peak moves the head's vertices.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dump_blink_displacement() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let model = std::env::var("DUMP_MODELS").unwrap_or("df_uhm_basa_0".into());
        let scene = assets::load_model_scene(&rm, &model).expect("model");
        let skel = assets::load_skeleton(&rm, &model)
            .unwrap()
            .expect("skeleton");
        let blink = assets::load_anim(&rm, "mh_o.eyelids").expect("clip");
        // DUMP_ACTOR=dwarffemale: the face graph's blink instead of the raw clip
        let blink = match std::env::var("DUMP_ACTOR") {
            Ok(actor) => {
                let fxa = aurora::filetype::from_extension("fxa").unwrap();
                let bytes = rm.get(&actor, fxa).expect("actor");
                let dragonage::facefx::FaceFx::Actor(actor) =
                    dragonage::facefx::parse(&bytes).unwrap()
                else {
                    panic!("not an actor")
                };
                crate::face::facefx_blink_clip(&actor, &blink).expect("blink clip")
            }
            Err(_) => blink,
        };
        let idle = clip(1.0, &[]);
        let at: f32 = std::env::var("DUMP_AT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3.2);
        let rest = skin_palette_layers_additive(&skel, &[(&idle, 0.0, 1.0)], 1, None);
        let peak =
            skin_palette_layers_additive(&skel, &[(&idle, 0.0, 1.0), (&blink, at, 1.0)], 1, None);
        let apply = |m: &Mat4, p: [f32; 3]| -> [f32; 3] {
            // column-major 4x4 (see Mat4)
            std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r])
        };
        let eye = skel
            .nodes
            .iter()
            .position(|n| n.name == "eye_Left")
            .unwrap();
        let _ = eye;
        let draw = &scene.draws[0];
        let inf = draw.influences.as_ref().unwrap();
        let skin = |pal: &[Mat4], v: usize| -> [f32; 3] {
            let mut out = [0.0; 3];
            for k in 0..4 {
                let w = inf[v].weights[k];
                if w > 0.0 {
                    let p = apply(&pal[inf[v].joints[k] as usize], draw.vertices[v].position);
                    for a in 0..3 {
                        out[a] += w * p[a];
                    }
                }
            }
            out
        };
        // The left eye (character's left, x < 0 here): vertices within 3 cm of its centre
        let centre = [-0.036, 0.078, 1.423];
        let mut rows = Vec::new();
        for v in 0..draw.vertices.len() {
            let p = draw.vertices[v].position;
            let d = ((p[0] - centre[0]).powi(2)
                + (p[1] - centre[1]).powi(2)
                + (p[2] - centre[2]).powi(2))
            .sqrt();
            if d < 0.03 && p[1] > 0.085 {
                let (a, b) = (skin(&rest, v), skin(&peak, v));
                rows.push((p[2] - centre[2], p, [b[0] - a[0], b[1] - a[1], b[2] - a[2]]));
            }
        }
        rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        for (dz, p, d) in rows.iter().step_by(3) {
            println!(
                "v dz {dz:+.4} at ({:.3} {:.3} {:.3}) moves ({:+.4} {:+.4} {:+.4})",
                p[0], p[1], p[2], d[0], d[1], d[2]
            );
        }
    }

    /// DUMP (pass 288): which vertices of each draw of a head model hang on the lid bones.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dump_lid_weights() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        for model in std::env::var("DUMP_MODELS").unwrap_or_default().split(',') {
            if model.is_empty() {
                continue;
            }
            let scene = assets::load_model_scene(&rm, model).expect("model");
            let skel = assets::load_skeleton(&rm, model)
                .unwrap()
                .expect("skeleton");
            println!("MODEL {model}: {} draws", scene.draws.len());
            for (d, draw) in scene.draws.iter().enumerate() {
                println!(
                    "  draw {d} {} vertices {}",
                    draw.material,
                    draw.vertices.len()
                );
                let Some(inf) = &draw.influences else {
                    continue;
                };
                // per bone: count, total weight, mean position
                let mut by_bone: std::collections::BTreeMap<usize, (usize, f32, [f32; 3])> =
                    Default::default();
                for (v, i) in inf.iter().enumerate() {
                    for k in 0..4 {
                        if i.weights[k] > 0.02 {
                            let e = by_bone.entry(i.joints[k] as usize).or_default();
                            e.0 += 1;
                            e.1 += i.weights[k];
                            for a in 0..3 {
                                e.2[a] += draw.vertices[v].position[a] * i.weights[k];
                            }
                        }
                    }
                }
                for (bone, (n, w, p)) in by_bone {
                    let node = skel.bone_nodes[bone];
                    let name = &skel.nodes[node].name;
                    let l = name.to_lowercase();
                    if l.contains("lid")
                        || l.contains("blink")
                        || l.contains("eye")
                        || l.contains("brow")
                        || l.contains("cheek")
                    {
                        println!("    bone {bone} {name}: {n} vertices, weight {w:.1}, centre ({:.3} {:.3} {:.3})", p[0] / w, p[1] / w, p[2] / w);
                    }
                }
            }
            // The vertices round the left eye, top to bottom, with the bones that hold them
            if let (Some(draw), true) = (scene.draws.first(), model.contains("uhm")) {
                if let Some(inf) = &draw.influences {
                    let centre = [-0.036f32, 0.078, 1.423];
                    let mut rows: Vec<(f32, String)> = Vec::new();
                    for (v, i) in inf.iter().enumerate() {
                        let p = draw.vertices[v].position;
                        let d = ((p[0] - centre[0]).powi(2) + (p[2] - centre[2]).powi(2)).sqrt();
                        if d < 0.022 && p[1] > 0.088 {
                            let bones: Vec<String> = (0..4)
                                .filter(|&k| i.weights[k] > 0.05)
                                .map(|k| {
                                    format!(
                                        "{}:{:.2}",
                                        skel.nodes[skel.bone_nodes[i.joints[k] as usize]].name,
                                        i.weights[k]
                                    )
                                })
                                .collect();
                            rows.push((
                                p[2] - centre[2],
                                format!(
                                    "dx {:+.3} dz {:+.4} y {:.3} {}",
                                    p[0] - centre[0],
                                    p[2] - centre[2],
                                    p[1],
                                    bones.join(" ")
                                ),
                            ));
                        }
                    }
                    rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
                    for (_, row) in rows {
                        println!("  eyevert {row}");
                    }
                }
            }
            for n in &skel.nodes {
                let l = n.name.to_lowercase();
                if l.contains("lid") || l.contains("blink") || l == "eye_left" {
                    println!("  node {} bind t {:?}", n.name, n.bind.translation);
                }
            }
        }
    }

    /// DUMP (pass 288): the blink clip's tracks and the head skeletons' lid bones.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dump_blink_clip() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        for name in std::env::var("DUMP_ANIS")
            .unwrap_or("mh_o.eyelids".into())
            .split(',')
        {
            let Ok(clip) = assets::load_anim(&rm, name) else {
                println!("ANI {name}: missing");
                continue;
            };
            println!(
                "ANI {name} duration {} tracks {}",
                clip.duration,
                clip.tracks.len()
            );
            for t in &clip.tracks {
                println!(
                    "  track {} pos {} rot {} scale {}",
                    t.bone,
                    t.positions.len(),
                    t.rotations.len(),
                    t.scales.len()
                );
                let deg = |q: [f32; 4]| 2.0 * q[3].clamp(-1.0, 1.0).acos().to_degrees();
                if !std::env::var("DUMP_KEYS").unwrap_or_default().is_empty() {
                    for (time, q) in &t.rotations {
                        println!("    rot t={time:.3} q={q:?} angle={:.1}", deg(*q));
                    }
                    for (time, p) in &t.positions {
                        println!("    pos t={time:.3} p={p:?}");
                    }
                }
            }
        }
        for model in std::env::var("DUMP_MODELS").unwrap_or_default().split(',') {
            if model.is_empty() {
                continue;
            }
            let Ok(Some(skel)) = assets::load_skeleton(&rm, model) else {
                println!("MODEL {model}: no skeleton");
                continue;
            };
            println!("MODEL {model}: {} nodes", skel.nodes.len());
            for (i, n) in skel.nodes.iter().enumerate() {
                let l = n.name.to_lowercase();
                if l.contains("lid")
                    || l.contains("blink")
                    || l.contains("eye")
                    || l.contains("brow")
                {
                    println!(
                        "  node {i} {} parent {:?} bind t={:?} r={:?}",
                        n.name, n.parent, n.bind.translation, n.bind.rotation
                    );
                }
            }
        }
    }

    fn weapon(
        slot: u32,
        sheathed: bool,
        hooks: Vec<(u32, glam::Mat4)>,
    ) -> crate::creature_model::WeaponHooks {
        crate::creature_model::WeaponHooks {
            slot,
            sheathed,
            host: 0,
            pose: None,
            bone: None,
            bind: glam::Mat4::IDENTITY,
            hooks,
            trail: None,
            bowstring: None,
        }
    }

    /// Pass 315: a crust's hook is bound by body part to the hook of the weapon of the item that made the effect
    /// (the axe's `CrustHook9` is part 1, "Default"), on the copy that is shown; a part no weapon has is not found.
    #[test]
    fn a_weapon_crust_binds_to_the_hook_of_its_weapons_part() {
        let up = glam::Mat4::from_translation(glam::Vec3::Z * 0.5);
        let weapons = vec![
            weapon(0, false, vec![(1, glam::Mat4::IDENTITY)]),
            weapon(0, true, vec![(1, glam::Mat4::IDENTITY)]),
            weapon(1, false, vec![(1, up)]),
            weapon(1, true, vec![(1, up), (7, glam::Mat4::IDENTITY)]),
        ];
        // The off-hand item's effect takes the off-hand weapon: the sheathed copy while the weapons are away
        let (w, hook) = pick_weapon_hook(&weapons, false, 1, Some(1)).expect("a hook");
        assert!(w.slot == 1 && w.sheathed, "the sheathed off-hand copy");
        assert_eq!(hook, up);
        // ... and the copy in the hand once they are drawn
        let (w, _) = pick_weapon_hook(&weapons, true, 1, Some(1)).expect("a hook");
        assert!(w.slot == 1 && !w.sheathed);
        // An effect of no item takes the first weapon that has the part
        let (w, _) = pick_weapon_hook(&weapons, false, 1, None).expect("a hook");
        assert!(w.slot == 0 && w.sheathed);
        // The part decides, not the name: part 7 is on one copy only, and part 2 on none
        let (w, _) =
            pick_weapon_hook(&weapons, true, 7, None).expect("falls back to the other copy");
        assert!(w.sheathed);
        assert!(pick_weapon_hook(&weapons, false, 2, None).is_none());
        assert!(pick_weapon_hook(&weapons, false, 7, Some(0)).is_none());
    }

    /// Pass 315, on the install: the sword crusts' hooks are named `CrustHook5` and `CrustHook3` but are body part 1, the
    /// same part as the weapons' `CrustHook9` (axe) and the armour's `CrustHook1`; the base body's `CrustHook1` is part
    /// 5 (the head). So the name cannot find the hook, the part does.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn crust_hooks_are_bound_by_part_not_by_name_on_real_data() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let parts = |name: &str| -> Vec<(String, u32)> {
            let model = viewer::assets::load_nodes(&rm, name).expect(name);
            fn walk(n: &render::model_dragonage::ModelNode, out: &mut Vec<(String, u32)>) {
                if let Some(part) = n.crust_part {
                    out.push((n.name.clone(), part));
                }
                n.children.iter().for_each(|c| walk(c, out));
            }
            let mut out = Vec::new();
            model.roots.iter().for_each(|r| walk(r, &mut out));
            out
        };
        assert_eq!(parts("fxa_fire_swrd_c"), [("CrustHook5".to_string(), 1)]);
        assert_eq!(parts("fxa_ice_swrd_c"), [("CrustHook3".to_string(), 1)]);
        assert!(parts("w_axe_ax02a").iter().any(|(_, part)| *part == 1));
        assert!(parts("df_arm_hvyc").contains(&("CrustHook1".to_string(), 1)));
        assert!(parts("df_uhm_basa_0").contains(&("CrustHook1".to_string(), 5)));
    }
}
