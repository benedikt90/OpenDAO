//! Plays a cutscene in the playable area. The world plays the cutscene (a script's PlayCutscene
//! or `--play-cutscene` starts it, see [`World::start_cutscene`]); each frame [`CutscenePlay::advance`]
//! moves it on and applies its tracks: the camera, the actors' places, turns and animations, the
//! screen fade and the sounds. The play code takes the camera and the models from here, and gives
//! them back when the cutscene ends or the player presses Escape.
//!
//! What the tracks drive, as far as the install shows (NOTES.md, Cutscenes; the guesses are there):
//! - Active camera (11) names the actor whose tracks are the shot. Its move (17) curves are the
//!   camera's position in world metres (the curves rotated by the actor's origin orientation and
//!   offset by its origin). Its rotate (18) curves are Euler angles in degrees, about Z, X and Y,
//!   applied after the origin orientation: orientation = origin_ori * Rz * Rx * Ry (verified: it
//!   equals every actor's stored `FinalOri`, see the ignored test `the_tracks_end_on_the_stored_final_place_in_the_install`).
//!   The camera looks along the orientation's +Y, as every object faces +Y; curve 1 is its
//!   pitch and curve 2 its roll. Its field of view (13) is in degrees. A jump to a
//!   stage camera (24) takes that camera's place and orientation (also +Y forward) instead.
//! - A move (17) sets an actor's position from its curves: rotated by the actor's origin orientation
//!   and offset by its origin (verified 0x7d32f0, and against every actor's stored `FinalPos`). A
//!   rotate (18) sets its heading from the same Euler angles, after the origin orientation. A jump to a place (25) sets
//!   the actor to the stage place.
//! - Snap to the walkmesh (38) and auto-adjust height (43) put the actor on the floor under it, the
//!   nearest upward surface of the area's collision (apply unverified). Orientation follows the
//!   curve (39) faces the move's velocity (apply unverified).
//! - A shake (20) rotates the camera for type 1 or translates its node for type 2
//!   (verified 0x7d0ed0; the noise shape is approximated, see [`shake_sample`]).
//! - Lights (33 to 35) change the scene's point lights within [`LIGHT_REACH`] of the actor: radius, and
//!   colour times intensity (verified the curves' targets; the mapping to the point lights is a guess).
//! - Head tracking (28) turns the head of an actor whose animation plays toward its target's object
//!   (first version: the head bone's subtree is turned about the head's joint, up to [`MAX_HEAD_TURN`];
//!   the turn follows the target's posed eyes and leaves body realignment to the authored tracks;
//!   the space of its palettes).
//! - A link to an actor (27) attaches a model to the target's posed node. The retail action
//!   (`0x7d3cf0`) uses the Weapon Parts worksheet for named nodes or the target model's crust
//!   part IDs. The move and rotate curves supply the local transform when the action uses offsets.
//! - Blood and gore (45) set the creature's gore level, as SetCreatureGoreLevel does (pass 798: drawn as a dark red decal over the body, `vfx_play::gore_material`, GUESSED look).
//! - Fog (46) sets the area's fog from the track's start until the cutscene ends (first version: colour,
//!   density and cap as `AtmoData` has them; the track's zenith value is not used, see [`CutscenePlay::fog`]).
//! - A face animation (44) and a spoken statement (23) address the same facial player on
//!   the bound actor. A successful start replaces its previous expression or speech animation.
//!   The pose is sampled even when the actor has no body animation track.
//! - A movie (42) covers its authored interval. The live scene resumes at the end of that interval;
//!   cues inside the movie's interval are not replayed over it.
//! - The skip marker (47) does nothing while the cutscene plays (verified: its apply `0x738c90` is a bare return);
//!   Escape runs the clock to the next one before it ends the cutscene ([`CutscenePlay::skip_to_marker`], GUESSED); the
//!   state tracks on the way (places, weapons, visibility, gore) apply, the sounds, voices and movies do not (pass 798).
//! - An animation (4) plays its clip on the actor's models from the track's start, at its speed.
//!   Its weight curve (curve 0 over 100, 0x7db400) weights each keyed component against the
//!   other clips. The base pose contributes unused weight and additive offsets follow.
//! - A frame buffer effect `da_colorfade` (19) fades the screen; depth of field, bloom and `da_hsvmatrix` (the colour
//!   matrix of the main view's final pass) are played. `da_motionblur` mixes the previous frame in (`viewer::gamma`).
//! - A sound (31) and a spoken line (23) queue a sound request when they start; a spoken line's voice-over is queued
//!   as `<strref>_m` of its bank (`queue_spoken_line_voice`).
//! - The letterbox bars and the subtitle box are the cutscene movie's (`screens::subtitles`, opened by
//!   the play view). The subtitle is the text of the spoken line on now, when the player's subtitle
//!   setting shows them: at 0 a voiced line shows none, any level above 0 shows it (exe 0x691ff0; [`CutscenePlay::subtitle`]). The movie draws the box (`SubtitleBox`, shown on screen in the sunset cutscene, NOTES, Cutscenes).
//!
//! The track types the install does not identify, and the ones not played, are logged once.

use dragonage::det::HashMap;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use aurora::resman::ResMan;
use dragonage::area::StageInstance;
use dragonage::cutscene::{
    Action, Actor, Curve, Cutscene, EffectParam, EventKind, Fog, Stage, Track,
};
use dragonage::events::{Event, EventType};
use dragonage::facefx::{Anim, BoneDelta};
use dragonage::game_state::{PlayKind, SoundRequest};
use dragonage::physics::Hit;
use dragonage::spawn::Placement;
use dragonage::world::World;
use glam::{Mat4, Quat, Vec3};
use media::mixer::Commands;
use nwscript::ObjectId;
use render::anim_dragonage::{
    cutscene_root_pose, cutscene_stationary_root_pose, death_root_pose, skin_palette_cutscene_planned_with,
    quat_slerp, AnimData, Mat4 as Bone, RootPose, Skeleton, SkinPlan,
};
use viewer::camera::Camera;
use viewer::scene::{PointLightSource, Scene};
use viewer::window::Live;

use crate::face::{apply_delta, node_deltas, FaceDriver};
use crate::video::{FrozenPicture, Playlist};

type SceneClip = (Arc<AnimData>, f32, f32, bool, f32, f32, f32, bool);

/// The tracks at or past this stop time hold until the cutscene ends.
const UNBOUNDED: f32 = 1.0e9;
/// The field of view when the cutscene sets none, in degrees (the play camera's).
const DEFAULT_FOV: f32 = 45.0;
/// The height of an actor's chest above its feet, in metres: the point the sight probe aims at.
const CHEST_HEIGHT: f32 = 1.2;
/// The height of an actor's head above its feet, in metres: where a head track looks.
const HEAD_HEIGHT: f32 = 1.6;
/// How far a head track turns the head from its forward, in radians (75 degrees, a guess at the engine's limit).
const MAX_HEAD_TURN: f32 = 1.309;
/// The distance short of a chest that a surface must be, to count as in the way of the sight.
const SIGHT_EPSILON: f32 = 0.05;
/// The effect of a fade to a colour.
const COLOUR_FADE: &str = "da_colorfade";
/// The depth of field effect (type 19): focus distance, focal radius, near and far fade, and max blur,
/// in metres and [0, 1] (see `viewer::dof`).
const DOF_EFFECT: &str = "da_dof";
/// The frame buffer effect that sets the bloom (`viewer::bloom`).
const BLOOM_EFFECT: &str = "da_bloom";
/// The frame buffer effect that adjusts the hue, saturation, brightness and contrast (`viewer::gamma::hsl_matrix`).
const HSV_EFFECT: &str = "da_hsvmatrix";
/// The frame buffer effect that mixes the previous frame into the current one (`da_motionblur.ffx.xml`: parameter
/// `blend`, 0 to 0.99, default 0).
const MOTION_BLUR_EFFECT: &str = "da_motionblur";

/// Where the cutscene's camera is: a position in world metres, a heading and a pitch in degrees,
/// and a field of view in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Shot {
    eye: Vec3,
    yaw: f32,
    pitch: f32,
    roll: f32,
    fov: f32,
}

/// A visible model-only cutscene actor, for the effect player.
pub(crate) struct CutsceneModelCue<'a> {
    pub owner: u64,
    pub actor: usize,
    pub track: Option<usize>,
    pub target: Option<ObjectId>,
    pub model: &'a str,
    pub animation: Option<&'a str>,
    pub clip_time: f32,
    pub speed: f32,
    pub remaining: Option<f32>,
    pub position: [f32; 3],
    pub orientation: [f32; 4],
    pub scale: f32,
}

/// Static props explicitly identify themselves with a link track. Other unbound actors may be
/// helper nodes or effect models that only exist while an animation is playing.
pub(crate) fn static_props(cut: &Cutscene) -> impl Iterator<Item = (usize, &str)> {
    cut.actors.iter().enumerate().filter_map(|(index, actor)| {
        is_static_prop(actor).then_some((index, actor.model.as_str()))
    })
}

fn is_static_prop(actor: &Actor) -> bool {
    actor.creature.is_empty()
        && !actor.model.is_empty()
        && !actor.model.eq_ignore_ascii_case("tools_null")
        && actor.tracks.iter().any(|tr| matches!(tr.action, Action::LinkToActor { .. }))
        && !actor.tracks.iter().any(|tr| matches!(tr.action, Action::Animation(_)))
}

enum LinkNode {
    Root,
    Named(String),
    Crust(u32),
}

struct ActorLink {
    actor: usize,
    target: usize,
    offset: Mat4,
    node: LinkNode,
}

/// A stage's coordinate system as placed in the area.
struct FixedStage {
    origin: Vec3,
    rotation: Quat,
}

impl FixedStage {
    fn point(&self, point: [f32; 3]) -> [f32; 3] {
        (self.origin + self.rotation * Vec3::from(point)).to_array()
    }

    fn direction(&self, orientation: [f32; 4]) -> [f32; 4] {
        (self.rotation * Quat::from_array(orientation)).to_array()
    }

    fn load(rm: &ResMan, instance: &StageInstance) -> Option<(Stage, Self)> {
        let mut stage = load_stage(rm, &instance.template_resref)?;
        let placement = Self {
            origin: Vec3::from(instance.position),
            rotation: Quat::from_array(instance.orientation),
        };
        for place in &mut stage.places {
            place.position = placement.point(place.position);
            place.orientation = placement.direction(place.orientation);
        }
        for camera in &mut stage.cameras {
            camera.position = placement.point(camera.position);
            camera.orientation = placement.direction(camera.orientation);
        }
        Some((stage, placement))
    }
}

struct FaceExpression {
    start: f32,
    actor: Arc<dragonage::facefx::Actor>,
    anim: Anim,
}

/// A cutscene being played.
pub struct CutscenePlay {
    rm: Arc<ResMan>,
    cut: Rc<Cutscene>,
    stage: Option<Stage>,
    fixed_stage: Option<FixedStage>,
    world_line: bool,
    moves_actors: bool,
    /// The object that started the cutscene. The end script runs for it.
    started_by: ObjectId,
    /// Unique owner for the sound instances started by this playback.
    sound_owner: u64,
    /// Set while Escape runs the clock to a skip marker: the stretch's sounds, voices and movies are not played.
    skipping: bool,
    /// Per actor of the cutscene: the world object it drives, if the area has it.
    objects: Vec<Option<ObjectId>>,
    /// Gameplay transforms captured when the cutscene takes control of existing actors.
    actor_placements: Vec<(ObjectId, Placement)>,
    /// The creatures made for the actors no object drives, removed when the cutscene ends.
    owned: Vec<ObjectId>,
    /// Per actor: the scene poses of its models.
    poses: Vec<Vec<usize>>,
    /// Bound positions at scene start, used as a stable base for GAD on actors without a move track.
    gad_bases: Vec<Option<([f32; 3], [f32; 4])>>,
    /// Seconds into the cutscene.
    time: f32,
    /// Beginning of the next cutscene event window. This can differ from time when priming frame zero.
    next_event: f32,
    shot: Option<Shot>,
    /// The objects a show-and-hide track (type 32) has hidden: shown again when the cutscene ends.
    hidden: Vec<ObjectId>,
    /// The creatures a draw-weapon track armed, holstered again when the cutscene ends.
    armed: Vec<ObjectId>,
    /// The active body and additive facial animation layers for each actor.
    anims: Vec<(usize, Vec<SceneClip>)>,
    /// CUB animation names for each actor's authored starting pose.
    base_poses: Vec<Option<String>>,
    /// The sampling plan of each clip on each skeleton it poses, keyed by their addresses.
    /// The cache resolves bone names and rig coverage once per pair.
    plans: RefCell<HashMap<(usize, usize), Arc<SkinPlan>>>,
    /// The screen fade this frame, as a colour with alpha, if one has been set.
    fade: Option<[f32; 4]>,
    clips: HashMap<String, Option<Arc<AnimData>>>,
    /// Whether each loaded clip loops, computed once rather than every frame.
    loop_cache: HashMap<usize, bool>,
    fader: Option<Fader>,
    /// The player's subtitle setting (`GameOptions.SubtitlesLevel`): 0 hides the text of a voiced line only.
    subtitles: i32,
    /// The subtitle this frame: the text of the spoken line on now, if the setting shows subtitles.
    subtitle: Option<String>,
    /// The depth of field this frame: focus, focal radius, near fade, far fade and max blur (see `dof`).
    dof: Option<[f32; 5]>,
    /// The bloom this frame, from the last `da_bloom` track on (see [`CutscenePlay::bloom`]).
    bloom: Option<viewer::bloom::BloomParams>,
    /// The colour matrix this frame, from the last `da_hsvmatrix` track on (see [`CutscenePlay::colour_matrix`]).
    colour: Option<viewer::gamma::ColourMatrix>,
    /// The share of the previous frame this frame keeps, from the last `da_motionblur` track on.
    motion_blur: Option<f32>,
    /// The light tracks of the actors this frame (see [`ActorLight`]).
    lights: Vec<ActorLight>,
    /// Per actor this frame: where its head track looks, the target's head in the looker's model space (the space of
    /// its palettes), if one is on.
    head_targets: Vec<Option<(usize, f32)>>,
    /// Per actor, the gaze rotation relative to the animated head and its last turn rate.
    head_motion: RefCell<(f32, Vec<(Quat, f32)>)>,
    /// Per actor after this frame's tracks: its place in the world, a position and an orientation (the model's transform).
    places: Vec<Option<(Vec3, Quat)>>,
    /// The link tracks (27) on this frame, with the target and the local offset on its node.
    links: Vec<ActorLink>,
    /// Attachment names from the Weapon Parts worksheet.
    weapon_parts: Option<Rc<aurora::gda::Table>>,
    /// The linked actor's world transform from the target's current pose, written before the model cues are drawn.
    link_points: RefCell<HashMap<usize, Mat4>>,
    /// The cutscene time of the last shot logged (see [`CutscenePlay::log_shot`]).
    logged: f32,
    /// The movie a movie track (42) started, while it plays: the cutscene waits for it to end.
    movie: Option<Playlist>,
    /// The final movie picture if playback ended on this update.
    finished_movie: Option<FrozenPicture>,
    /// Cutscene time at which control returns from the movie to the live scene.
    movie_end: Option<f32>,
    /// The audio the movies play through, if the play has any.
    audio: Option<Commands>,
    /// Caches the FaceFX actor rigs for voice and expression tracks.
    faces: FaceDriver,
    /// Expressions currently owned by an AnimateFace track. A valid new statement's FaceFX replaces
    /// the old expression, and a valid new expression replaces the passing speech pose.
    expressions: HashMap<ObjectId, FaceExpression>,
    /// Per actor this frame: the FaceFX actor and the bone deltas of its face track, if one plays (see `apply`).
    posed_faces: Vec<Option<(Arc<dragonage::facefx::Actor>, Vec<BoneDelta>)>>,
    /// The fog this frame: colour, density and cap, if a fog track has started (see [`CutscenePlay::fog`]).
    fog: Option<(Vec3, f32, f32)>,
}

impl CutscenePlay {
    /// The player for the cutscene the world is playing, which the play code makes once a cutscene
    /// starts. `tracked` is each area object with the poses of its models, `subtitles` the
    /// player's subtitle setting, and `audio` the commands the movies play through. None if the world
    /// is not playing one.
    pub fn begin(
        world: &mut World,
        rm: &Arc<ResMan>,
        tracked: &[(ObjectId, Vec<usize>)],
        subtitles: i32,
        audio: Option<Commands>,
    ) -> Option<CutscenePlay> {
        let playback = world.game().cutscene.as_ref()?;
        let (name, cut, started_by, queued) = (
            playback.name.clone(),
            playback.cutscene.clone(),
            playback.object,
            playback.queued.clone(),
        );
        // An area-bound cut without its own stage uses world coordinates. A dialogue can
        // name a placed stage for adjacent lines while playing one of these cuts.
        let world_line = !playback.moves_actors
            && cut.area_required
            && !cut.area.is_empty()
            && cut.stage.is_empty();
        let (stage, fixed_stage) = playback
            .line_stage
            .as_ref()
            .filter(|_| !world_line)
            .and_then(|instance| FixedStage::load(rm, instance))
            .map_or_else(
                || (load_stage(rm, &cut.stage), None),
                |(stage, placement)| (Some(stage), Some(placement)),
            );

        let hide_hero = playback.moves_actors && uncast_area_hero(&cut);
        let objects = bind_actors(world, &cut, tracked);
        // The native auto-binding path (0x7e30b0, 0x7e3832) saves the object's old
        // transform as a restore record. Use that path for full cuts without a stage.
        let actor_placements = if playback.moves_actors && cut.stage.is_empty() {
            let mut seen = BTreeSet::new();
            objects
                .iter()
                .flatten()
                .copied()
                .filter(|id| seen.insert(id.0))
                .filter_map(|id| {
                    let object = world.object(id)?;
                    Some((
                        id,
                        Placement {
                            area: object.area,
                            position: object.position,
                            orientation: object.orientation,
                        },
                    ))
                })
                .collect()
        } else {
            Vec::new()
        };
        let moves_actors = playback.moves_actors || fixed_stage.is_some() || world_line;
        let poses: Vec<Vec<usize>> = objects
            .iter()
            .map(|object| {
                object.map_or(Vec::new(), |id| {
                    tracked
                        .iter()
                        .find(|(o, _)| *o == id)
                        .map_or(Vec::new(), |(_, p)| p.clone())
                })
            })
            .collect();
        let gad_bases = objects.iter().map(|id| world.object((*id)?).map(|o| (o.position, o.orientation))).collect();
        let pose_names = cutscene_pose_names(&rm, &cut.blendtree);
        let base_poses = cut.actors.iter().map(|actor| {
            actor.base_pose.and_then(|id| pose_names.get(&format!("pose_{id}")).cloned())
        }).collect();
        // The cutscene moves the actors, so the commands they were given before it started stop. The
        // ones its script gave after LoadCutscene stay (the party's jump in the third door's trigger).
        for id in objects.iter().flatten() {
            world.clear_commands_queued_before(*id, &queued);
        }
        world.hold_commands_for_cutscene(objects.iter().flatten().copied().collect());

        let mut hidden = Vec::new();
        if hide_hero {
            if let Some(hero) = world.hero().filter(|&hero| !world.is_cutscene_hidden(hero)) {
                world.set_cutscene_hidden(hero, true);
                hidden.push(hero);
            }
        }
        let mapped = objects.iter().flatten().count();
        println!(
            "[cutscene] {name}: {:.1} s, {} actors ({mapped} in the area), stage {:?}",
            cut.duration,
            cut.actors.len(),
            cut.stage
        );
        for actor in &cut.actors {
            for track in &actor.tracks {
                if let Some(what) = not_played(&track.action) {
                    note_once(what);
                }
            }
        }

        let use_weapon_parts = cut.actors.iter().flat_map(|actor| &actor.tracks).any(|track| {
            matches!(track.action, Action::LinkToActor { target_is_crust: false, .. })
        });
        let weapon_parts = if use_weapon_parts {
            crate::area_scene::Sheets::new(rm).by_id(crate::creature_model::WORKSHEET_WEAPON_PARTS)
        } else {
            None
        };
        Some(CutscenePlay {
            rm: rm.clone(),
            cut,
            stage,
            moves_actors,
            fixed_stage,
            world_line,
            started_by,
            sound_owner: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            hidden,
            skipping: false,
            armed: Vec::new(),
            objects,
            actor_placements,
            owned: Vec::new(),
            poses,
            gad_bases,
            time: 0.0,
            next_event: 0.0,
            shot: None,
            anims: Vec::new(),
            base_poses,
            plans: RefCell::new(HashMap::default()),
            fade: None,
            clips: HashMap::default(),
            loop_cache: HashMap::default(),
            fader: None,
            subtitles,
            subtitle: None,
            dof: None,
            bloom: None,
            colour: None,
            motion_blur: None,
            lights: Vec::new(),
            head_targets: Vec::new(),
            head_motion: RefCell::new((0.0, Vec::new())),
            places: Vec::new(),
            links: Vec::new(),
            weapon_parts,
            link_points: RefCell::new(HashMap::default()),
            logged: -1.0,
            movie: None,
            finished_movie: None,
            movie_end: None,
            audio,
            faces: FaceDriver::default(),
            expressions: HashMap::default(),
            posed_faces: Vec::new(),
            fog: None,
        })
    }

    /// Advance the cutscene by `dt` seconds and apply its tracks. Returns false when it has ended:
    /// the end script has then run, and the player is done.
    pub fn advance(&mut self, world: &mut World, dt: f32) -> bool {
        // A cutscene that a script started while this one played replaced it in the world. This
        // player is done: the play code begins the new one on the next frame. Advancing it here
        // would move the new cutscene's clock, and its tracks would be applied by the old player.
        if let Some(playback) = world.game().cutscene.as_ref() {
            if !Rc::ptr_eq(&playback.cutscene, &self.cut) {
                self.finished_movie = self.stop_movie_with_picture();
                self.restore_actors(world);
                self.release(world);
                return false;
            }
        }
        // Keep the live shot frozen while the movie owns the screen.
        self.finished_movie = None;
        if let Some(movie) = self.movie.as_mut() {
            self.finished_movie = movie.update_retaining_picture(dt);
            if movie.is_active() {
                return true;
            }
            self.movie = None;
            if let Some(end) = self.movie_end.take().filter(|end| *end > self.time) {
                self.skipping = true;
                let live = self.advance_tracks(world, end - self.time);
                self.skipping = false;
                if !live {
                    return false;
                }
            }
        }
        self.advance_tracks(world, dt)
    }

    fn advance_tracks(&mut self, world: &mut World, dt: f32) -> bool {
        let end = world.advance_cutscene(dt);
        // A cutscene that ends takes its playback with it, so its last events are all due.
        let to = match world.game().cutscene.as_ref() {
            Some(playback) => playback.time,
            None => f32::INFINITY,
        };
        let cut = Rc::clone(&self.cut);
        // A prepared scene can be presented before any clock time elapses. Apply time-zero
        // cues once there so a movie can be visible on the very first frame of its cut.
        let before = if to == 0.0 { to.next_up() } else { to };
        for event in cut.events_at(self.next_event, before) {
            if event.kind != EventKind::Start {
                continue;
            }
            let Some(index) = cut.actors.iter().position(|a| std::ptr::eq(a, event.actor)) else {
                continue;
            };
            let object = self.objects[index];
            match &event.track.action {
                Action::Sound { name } if !self.skipping => self.sound(world, object, name),
                Action::SpokenLine(line) if !self.skipping => {
                    if let Some(id) = object {
                        if world.queue_spoken_line_voice(id, line) {
                            self.expressions.remove(&id);
                        }
                    }
                }
                Action::JumpToPlace { place, .. } => {
                    let found = self.stage.as_ref().and_then(|s| {
                        s.places
                            .iter()
                            .find(|p| p.name.eq_ignore_ascii_case(place))
                            .map(|p| (p.position, p.orientation))
                    });
                    if let (Some(id), Some((position, orientation))) =
                        (object.filter(|_| self.moves_actors), found)
                    {
                        if let Some(o) = world.object_mut(id) {
                            o.position = position;
                            o.orientation = orientation;
                        }
                    }
                }
                // The retail action updates each hand's draw state (`0x7d1210`).
                Action::DrawWeapon { main, off } => {
                    if let Some(id) = object {
                        println!(
                            "[cutscene] {} weapons: main {main}, off {off}, at {:.1} s",
                            cut.actors[index].name, event.time
                        );
                        world.set_cutscene_weapons(id, Some([*main, *off]));
                        if !self.armed.contains(&id) {
                            self.armed.push(id);
                        }
                    }
                }
                Action::AnimateFace { text, .. } => {
                    if let Some(id) = object {
                        self.start_expression(world, id, text.strref, event.time);
                    }
                    println!(
                        "[cutscene] {} face of line {} at {:.1} s",
                        cut.actors[index].name, text.strref, event.time
                    );
                }
                // A movie: the cutscene waits for it (the next frames' `movie` check, above)
                Action::PlayMovie { name } if !self.skipping => {
                    println!(
                        "[cutscene] {} movie {name} at {:.1} s",
                        cut.actors[index].name, event.time
                    );
                    self.movie_end = crate::video::duration(&self.rm, name).map(|duration| {
                        let end = event.time + duration;
                        if event.track.stop > event.time {
                            end.min(event.track.stop)
                        } else {
                            end
                        }
                    });
                    let mut movie = Playlist::new(
                        self.rm.clone(),
                        &[name.as_str()],
                        self.audio.clone(),
                    );
                    movie.update(0.0);
                    self.movie = Some(movie);
                }
                // Blood and gore: the level the creature's gore component takes
                Action::SetGore { amount } => {
                    if let Some(id) = object {
                        world.set_cutscene_gore(id, *amount);
                    }
                }
                // Show and hide: the object's models are not drawn while it is hidden
                Action::ChangeVisibility { visible } => {
                    if let Some(id) = object {
                        world.set_cutscene_hidden(id, !*visible);
                        self.hidden.retain(|&h| h != id);
                        if !*visible {
                            self.hidden.push(id);
                        }
                    }
                }
                _ => {}
            }
        }
        self.next_event = before;
        if to.is_finite() {
            self.time = to;
        }

        if end.is_some() || world.game().cutscene.is_none() {
            if end.is_some() && (self.fixed_stage.is_some() || self.world_line) {
                self.apply_actor_transforms(world, cut.duration);
            }
            self.restore_actors(world);
            if let Some(script) = end {
                let event =
                    Event::new(EventType::INVALID, self.started_by, self.started_by).into_value();
                world.run_script(&script, &event);
            }
            self.release(world);
            return false;
        }
        self.apply(world);
        true
    }

    /// The camera for this frame, if the cutscene has one. The play code calls this after it has
    /// placed the play camera on the hero.
    pub fn camera(&self, camera: &mut Camera, size: (u32, u32)) {
        let Some(shot) = self.shot else {
            return;
        };
        camera.eye = shot.eye;
        camera.yaw = shot.yaw.to_radians();
        camera.pitch = shot.pitch.to_radians();
        camera.roll = shot.roll;
        camera.fov_y = crate::conversation_camera::stage_vertical_fov(shot.fov.to_radians(), size);
    }

    /// The scene poses that `pose` writes this frame. The play code does not sample them itself,
    /// since `pose` replaces their palettes.
    pub fn driven_poses(&self) -> dragonage::det::HashSet<usize> {
        self.anims
            .iter()
            .flat_map(|(actor, _)| self.poses[*actor].iter().copied())
            .collect()
    }

    /// The weapon state at the sampled time, including keys on the cut's first frame.
    pub(crate) fn actor_weapons(&self, id: ObjectId) -> Option<[bool; 2]> {
        let track = self.actor_track(id, |action| matches!(action, Action::DrawWeapon { .. }))?;
        match track.action {
            Action::DrawWeapon { main, off } => Some([main, off]),
            _ => None,
        }
    }

    pub(crate) fn actor_hidden(&self, id: ObjectId) -> bool {
        self.actor_track(id, |action| matches!(action, Action::ChangeVisibility { .. }))
            .is_some_and(|track| {
                matches!(track.action, Action::ChangeVisibility { visible: false })
            })
    }

    pub(crate) fn actor_transform(&self, id: ObjectId) -> Option<Mat4> {
        let actor = self.objects.iter().position(|&object| object == Some(id))?;
        let (at, turn) = self.places.get(actor).copied().flatten()?;
        Some(Mat4::from_rotation_translation(turn, at))
    }

    fn actor_track(&self, id: ObjectId, select: impl Fn(&Action) -> bool) -> Option<&Track> {
        self.objects
            .iter()
            .zip(&self.cut.actors)
            .filter(|(object, _)| **object == Some(id))
            .flat_map(|(_, actor)| &actor.tracks)
            .filter(|track| track.start <= self.time && select(&track.action))
            .max_by(|a, b| a.start.total_cmp(&b.start))
    }

    /// Models that have no area object, including static props and animated effects.
    pub(crate) fn model_cues(&self) -> Vec<CutsceneModelCue<'_>> {
        let t = self.time;
        let links = self.link_points.borrow();
        let mut out = Vec::new();
        for (index, actor) in self.cut.actors.iter().enumerate() {
            if self.objects[index].is_some()
                || actor.model.is_empty()
                || actor.model.eq_ignore_ascii_case("tools_null")
            {
                continue;
            }
            if !self.model_actor_visible(index) {
                continue;
            }
            let (position, orientation) = if let Some(frame) = links.get(&index) {
                let (_, orientation, position) = frame.to_scale_rotation_translation();
                (position.to_array(), orientation.to_array())
            } else if link_track(&actor.tracks, t, self.cut.fps).is_some() {
                // A pose is needed for a linked prop. Its separate origin may be offstage.
                continue;
            } else {
                let (position, orientation) = model_actor_transform(actor, t);
                self.fixed_stage.as_ref().map_or((position, orientation), |stage| {
                    (stage.point(position), stage.direction(orientation))
                })
            };
            let cue = CutsceneModelCue {
                owner: self.sound_owner,
                actor: index,
                track: None,
                target: actor.crust_target.and_then(|id| self.actor_object(&self.cut, id as u64)),
                model: &actor.model,
                animation: None,
                clip_time: 0.0,
                speed: 1.0,
                remaining: None,
                position,
                orientation,
                scale: if actor.model_scale > 0.0 { actor.model_scale } else { 1.0 },
            };
            if is_static_prop(actor) {
                out.push(cue);
                continue;
            }
            let first = out.len();
            for (track_index, track) in actor.tracks.iter().enumerate() {
                let Action::Animation(anim) = &track.action else {
                    continue;
                };
                if t < track.start || (track.stop < UNBOUNDED && t >= track.stop) {
                    continue;
                }
                let Some(sample) = track.animation_at(t) else {
                    continue;
                };
                out.push(CutsceneModelCue {
                    track: Some(track_index),
                    animation: Some(&anim.name),
                    clip_time: sample.clip_time,
                    speed: anim.speed,
                    remaining: (track.stop < UNBOUNDED).then_some((track.stop - t).max(0.0)),
                    ..cue
                });
            }
            // An environmental rain emitter can be moved and turned without an animation
            // track. Its authored model keeps emitting while the actor is visible.
            if first == out.len()
                && viewer::wetness::enabled()
                && viewer::wetness::rain_rate(&actor.model) > 0.0
                && !actor.tracks.iter().any(|track| matches!(track.action, Action::Animation(_)))
            {
                out.push(CutsceneModelCue {
                    remaining: Some((self.cut.duration - t).max(0.0)),
                    ..cue
                });
            }
        }
        out
    }

    pub(crate) fn prop_bow_nock(
        &self,
        actor: usize,
        fits: impl Fn(Vec3) -> bool,
    ) -> Option<Vec3> {
        let holder = self.links.iter().find(|link| link.actor == actor)?.target;
        self.arrow_nock(|target| target == holder, fits)
    }

    pub(crate) fn equipped_bow_nock(
        &self,
        object: ObjectId,
        fits: impl Fn(Vec3) -> bool,
    ) -> Option<Vec3> {
        self.arrow_nock(|target| self.objects[target] == Some(object), fits)
    }

    fn arrow_nock(
        &self,
        belongs_to: impl Fn(usize) -> bool,
        fits: impl Fn(Vec3) -> bool,
    ) -> Option<Vec3> {
        let points = self.link_points.borrow();
        self.links.iter().filter(|link| belongs_to(link.target)).find_map(|link| {
            let actor = &self.cut.actors[link.actor];
            // Cinematic arrows have the nock at the model origin. The authored link can
            // move it between hand sockets. Test its alignment before choosing it, so
            // a loose arrow cannot mask another one seated on this bow.
            if !actor.model.to_ascii_lowercase().starts_with("plc_arrow_")
                || !matches!(&link.node, LinkNode::Named(node)
                    if node.eq_ignore_ascii_case("Prop01") || node.eq_ignore_ascii_case("Prop02"))
                || !self.model_actor_visible(link.actor)
            {
                return None;
            }
            Some(points.get(&link.actor)?.w_axis.truncate()).filter(|&point| fits(point))
        })
    }

    fn model_actor_visible(&self, index: usize) -> bool {
        let hidden = |index: usize| {
            last_started(&self.cut.actors[index].tracks, self.time, |action| {
                matches!(action, Action::ChangeVisibility { .. })
            }).is_some_and(|track| matches!(track.action, Action::ChangeVisibility { visible: false }))
        };
        !hidden(index)
            && !self.links.iter().find(|link| link.actor == index)
                .is_some_and(|link| hidden(link.target))
    }

    /// Write the palettes of the animated actors. The play code calls this after it has posed the
    /// models, so these palettes are the ones drawn.
    pub fn pose(
        &self,
        live: &Live<'_>,
        scene: &Scene,
        mirror: &mut [Bone],
        presented_actor: impl Fn(ObjectId) -> Option<Mat4>,
    ) {
        let mut plans = self.plans.borrow_mut();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (actor, clips) in &self.anims {
            for &p in &self.poses[*actor] {
                let Some(pose) = scene.poses.get(p) else {
                    continue;
                };
                let skeleton = &pose.animation.skeleton;
                let end = pose.base + skeleton.bone_count();
                if end > mirror.len() {
                    continue;
                }
                let skeleton_key = Arc::as_ptr(&pose.animation) as usize;
                let mut plan_for = |clip: &AnimData| {
                    let key = (skeleton_key, clip as *const AnimData as usize);
                    let plan = plans
                        .entry(key)
                        .or_insert_with(|| Arc::new(SkinPlan::new(skeleton, clip)));
                    if !plan.fits(skeleton, clip) {
                        *plan = Arc::new(SkinPlan::new(skeleton, clip));
                    }
                    Arc::clone(plan)
                };
                // Scenes bind actor roles at run time. A clip can still name a different rig,
                // and a matching Head or Root does not make its pose transferable.
                let applicable: Vec<_> = clips
                    .iter()
                    .filter(|c| plan_for(&c.0).rig_compatible())
                    .collect();
                let (layers, body_from, additive_from) =
                    cutscene_layers(&pose.animation.clip, self.time, applicable.iter().copied());
                let layer_plans: Vec<_> =
                    layers.iter().map(|(clip, _, _)| plan_for(clip)).collect();
                let refs: Vec<_> = layer_plans.iter().map(Arc::as_ref).collect();
                let facial = self
                    .posed_faces
                    .get(*actor)
                    .and_then(Option::as_ref)
                    .map(|(face, deltas)| node_deltas(face, skeleton, deltas));
                let root = cutscene_blended_root_pose(
                    skeleton, &pose.animation.clip, &self.cut.actors[*actor], &applicable,
                );
                let palette = skin_palette_cutscene_planned_with(
                    skeleton,
                    &refs,
                    &layers,
                    body_from,
                    additive_from,
                    root.as_ref(),
                    |node, local| {
                        facial
                            .as_ref()
                            .map_or(local, |d| apply_delta(d, node, local))
                    },
                );
                mirror[pose.base..end].copy_from_slice(&palette);
                spans.push((pose.base, end));
            }
        }
        drop(plans);
        self.pose_headtracks(scene, mirror);
        viewer::profile::count("cutscene palettes sampled", spans.len() as u32);
        // Props use the same pose the target will be drawn with, including its rotation.
        let mut points = self.link_points.borrow_mut();
        points.clear();
        for link in &self.links {
            let target = self.objects[link.target]
                .and_then(&presented_actor)
                .or_else(|| self.places.get(link.target).copied().flatten()
                    .map(|(at, turn)| Mat4::from_rotation_translation(turn, at)));
            let Some(target) = target else { continue };
            let local = match link.node {
                LinkNode::Root => Some(Mat4::IDENTITY),
                _ => self.poses[link.target].iter().find_map(|&p| {
                    let pose = scene.poses.get(p)?;
                    let end = pose.base + pose.animation.skeleton.bone_count();
                    let palette = mirror.get(pose.base..end)?;
                    link_node_frame(&pose.animation.skeleton, palette, &link.node)
                }),
            };
            if let Some(local) = local {
                points.insert(link.actor, target * local * link.offset);
            }
        }
        drop(points);
        // One write per run of touching palettes: a write to the GPU costs about 20 us, and a
        // cutscene poses two hundred models. Only the poses written here are in a run, so no other
        // pose's palette is written again.
        spans.sort_unstable();
        viewer::profile::time("cutscene palette write", || {
            let mut i = 0;
            while i < spans.len() {
                let (start, mut end) = spans[i];
                i += 1;
                while i < spans.len() && spans[i].0 == end {
                    end = spans[i].1;
                    i += 1;
                }
                if let Err(e) = live.write_palette(start, &mirror[start..end]) {
                    eprintln!("error: {e:#}");
                }
            }
        });
    }

    /// Sample the facial rig when available, or the head joint of a simpler rig.
    fn actor_head_pose(&self, index: usize, scene: &Scene, mirror: &[Bone]) -> Option<(Vec3, Quat)> {
        let mut fallback = None;
        for pose in self.poses[index].iter().filter_map(|&i| scene.poses.get(i)) {
            let skeleton = &pose.animation.skeleton;
            let Some(palette) = mirror.get(pose.base..pose.base + skeleton.bone_count()) else {
                continue;
            };
            let Some((_, frame, basis)) = head_frame(skeleton, palette) else {
                continue;
            };
            if let Some(eyes) = eye_centre(skeleton, palette) {
                return Some((eyes, basis));
            }
            fallback.get_or_insert((frame.w_axis.truncate(), basis));
        }
        fallback
    }

    /// Resolve the two faces after all base animations and FaceFX have been sampled.
    /// Every rig on the same actor uses one correction so hair and faces stay aligned.
    fn pose_headtracks(&self, scene: &Scene, mirror: &mut [Bone]) {
        let mut motion = self.head_motion.borrow_mut();
        let (last, turns) = &mut *motion;
        let dt = (self.time - *last).max(0.0);
        *last = self.time;
        turns.resize(self.poses.len(), (Quat::IDENTITY, 1.0));

        // Read every target from its unmodified pose before turning either participant.
        let targets: Vec<_> = self.head_targets.iter().map(|target| {
            let (index, speed) = (*target)?;
            let (position, orientation) = self.places.get(index).copied().flatten()?;
            let face = self.actor_head_pose(index, scene, mirror)
                .map_or(Vec3::Z * HEAD_HEIGHT, |(point, _)| point);
            Some((position + orientation * face, speed))
        }).collect();

        for &(index, _) in &self.anims {
            let (current, speed) = &mut turns[index];
            let target = targets.get(index).copied().flatten();
            if target.is_none() && *current == Quat::IDENTITY {
                continue;
            }
            let Some((position, orientation)) = self.places[index] else { continue };
            let Some((eyes, basis)) = self.actor_head_pose(index, scene, mirror) else { continue };
            let desired = target.map_or(Quat::IDENTITY, |(point, rate)| {
                if rate.is_finite() && rate > 0.0 {
                    *speed = rate;
                }
                let model_target = orientation.inverse() * (point - position);
                head_turn(basis.inverse() * (model_target - eyes))
            });
            *current = smooth_head_turn(*current, desired, *speed * dt);
            let turn = basis * *current * basis.inverse();
            for &i in &self.poses[index] {
                let Some(pose) = scene.poses.get(i) else { continue };
                let skeleton = &pose.animation.skeleton;
                let Some(palette) = mirror.get_mut(pose.base..pose.base + skeleton.bone_count()) else {
                    continue;
                };
                turn_head(skeleton, palette, turn);
            }
        }
    }

    /// Draw the screen fade over the frame, if one is set and not clear.
    pub fn fade(
        &mut self,
        gpu: &viewer::gpu::Gpu,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
    ) {
        let Some(colour) = self.fade.filter(|c| c[3] > 0.0) else {
            return;
        };
        let fader = self.fader.get_or_insert_with(|| Fader::new(gpu, format));
        fader.draw(gpu, target, colour, &[]);
    }

    /// Escape in a cutscene with a skip marker (47) still ahead jumps the clock to the marker, as the story's skip
    /// point; true when it jumped. GUESSED: the exe's apply of the track is empty (`0x738c90` is a bare return), so
    /// the marker is read by the skip, whose code was not decoded; the events between are not played.
    pub fn skip_to_marker(&mut self, world: &mut World) -> bool {
        let t = self.time;
        let marker = self
            .cut
            .actors
            .iter()
            .flat_map(|a| &a.tracks)
            .filter(|tr| matches!(tr.action, Action::Other { raw: 47, .. }) && tr.start > t + 0.05)
            .map(|tr| tr.start)
            .fold(f32::INFINITY, f32::min);
        if !marker.is_finite() || marker >= self.cut.duration {
            return false;
        }
        // The tracks that start on the way (a jump to a place, weapons drawn or put away, a creature shown or hidden, gore)
        // are applied as a run of the clock does; the sounds, voices and movies of the skipped stretch are not played.
        self.skipping = true;
        self.advance(world, marker - t);
        self.skipping = false;
        true
    }

    /// Skip the remaining statements without playing their speech. When several statements share
    /// this timeline, use its final shot for the reply page reached after the skip.
    pub(crate) fn skip_dialogue(mut self, world: &mut World) -> Self {
        let last_frame = (self.cut.duration - 1.0 / self.cut.fps.max(1) as f32).max(0.0);
        let has_later_speech = self.cut.actors.iter().flat_map(|actor| &actor.tracks).any(|track| {
            track.start > self.time && track.start <= last_frame
                && matches!(&track.action, Action::SpokenLine(line) if line.voice().is_some())
        });
        if has_later_speech {
            self.skipping = true;
            if !self.advance_tracks(world, last_frame - self.time) {
                return self;
            }
            self.skipping = false;
        }
        self.skip(world)
    }

    /// End the cutscene now and run its end script. A skipped dialogue can keep the sampled shot.
    pub fn skip(mut self, world: &mut World) -> Self {
        self.restore_actors(world);
        if let Some(script) = world.end_cutscene() {
            let event =
                Event::new(EventType::INVALID, self.started_by, self.started_by).into_value();
            world.run_script(&script, &event);
        }
        self.release(world);
        self
    }

    /// Give the creatures made for the cutscene's actors to the cutscene (see [`spawn_unbound`]):
    /// they are removed when it ends or is skipped.
    pub fn own(&mut self, creatures: Vec<ObjectId>) {
        self.owned = creatures;
    }

    /// The native cleanup restores the binding's saved transform (0x7e1513) before the game resumes.
    fn restore_actors(&mut self, world: &mut World) {
        for id in self.hidden.drain(..) {
            world.set_cutscene_hidden(id, false);
        }
        for id in self.armed.drain(..) {
            world.set_cutscene_weapons(id, None);
        }
        for (id, placement) in self.actor_placements.drain(..) {
            if self.owned.contains(&id) {
                continue;
            }
            if let Some(object) = world
                .object_mut(id)
                .filter(|object| object.area == placement.area)
            {
                object.position = placement.position;
                object.orientation = placement.orientation;
            }
        }
    }

    /// Remove the creatures the cutscene made for its actors, except the party's followers: a script
    /// can join one during the cutscene (the lockpick's escape hires Leske, who is then the party's).
    fn release(&mut self, world: &mut World) {
        let followers = world.followers();
        let owned = std::mem::take(&mut self.owned);
        for id in released_creatures(&owned, &followers) {
            world.destroy_object(id);
        }
    }

    /// Queue a sound for `object` (or for no object).
    fn sound(&self, world: &mut World, object: Option<ObjectId>, name: &str) {
        if name.is_empty() {
            return;
        }
        world.request_sound(SoundRequest::PlayAs {
            source: object.unwrap_or(ObjectId::INVALID),
            sound: name.to_string(),
            kind: PlayKind::Cutscene(self.sound_owner),
        });
    }

    fn apply_actor_transforms(&self, world: &mut World, t: f32) {
        if !self.moves_actors {
            return;
        }
        for (index, (actor, object)) in self.cut.actors.iter().zip(&self.objects).enumerate() {
            if let Some(id) = *object {
                // The last move and rotate that have started, held after their last key.
                let mut moved = false;
                let mut oriented = false;
                if actor.name.eq_ignore_ascii_case("MASTER")
                    && actor.model.eq_ignore_ascii_case("tools_null")
                {
                    // Scene tracks use the hero for events such as narration. The helper's
                    // transform is independent of the hero's authored PLAYER actor.
                    continue;
                }
                if let Some(track) = active_actor_move(actor, t).filter(|tr| tr.curves.len() >= 3) {
                    let mut position = placed(actor, &track.curves, t);
                    if let Some(stage) = &self.fixed_stage {
                        position = stage.point(position);
                    }
                    if let Some(o) = world.object_mut(id) {
                        o.position = position;
                        moved = true;
                    }
                }
                if let Some(track) = last_started(&actor.tracks, t, |a| matches!(a, Action::Rotate))
                {
                    let jump = last_started(&actor.tracks, t, |a| {
                        matches!(a, Action::JumpToPlace { .. })
                    });
                    let rotation_key = latest_curve_key(track, t);
                    if jump.is_some_and(|j| {
                        j.start >= track.start && rotation_key.is_none_or(|key| key <= j.start)
                    }) {
                        // The newer stage jump supplies the actor's orientation.
                    } else if !track.curves.is_empty() {
                        let orientation = euler_at(actor, &track.curves, t).to_array();
                        let orientation = self.fixed_stage.as_ref().map_or(orientation, |stage| {
                            stage.direction(orientation)
                        });
                        if let Some(object) = world.object_mut(id) {
                            object.orientation = orientation;
                            oriented = true;
                        }
                    }
                }
                // Facing the way the move goes (39): the move's velocity, placed like the move.
                if on_track(&actor.tracks, t, RAW_ORIENTATION_FOLLOWS_CURVE).is_some() {
                    if let Some(track) =
                        last_started(&actor.tracks, t, |a| matches!(a, Action::MoveSpline))
                    {
                        if track.curves.len() >= 3 {
                            let mut slope = placed_slope(actor, &track.curves, t);
                            if let Some(stage) = &self.fixed_stage {
                                slope = (stage.rotation * Vec3::from(slope)).to_array();
                            }
                            let [x, y, z] = slope;
                            if x.hypot(y) > 1e-6 || z.abs() > 1e-6 {
                                world.face_direction(id, [x, y, 0.0]);
                                oriented = true;
                            }
                        }
                    }
                }
                if let Some((offset, rotation)) = actor_gad(actor, t) {
                    let offset = if let Some(stage) = &self.fixed_stage {
                        stage.rotation * offset
                    } else {
                        offset
                    };
                    let rotation = if let Some(stage) = &self.fixed_stage {
                        stage.rotation * rotation * stage.rotation.inverse()
                    } else {
                        rotation
                    };
                    let base = if moved {
                        None
                    } else {
                        last_started(&actor.tracks, t, |a| {
                            matches!(a, Action::JumpToPlace { .. })
                        })
                        .and_then(|tr| match &tr.action {
                            Action::JumpToPlace { place, .. } => self
                                .stage
                                .as_ref()?
                                .places
                                .iter()
                                .find(|p| p.name.eq_ignore_ascii_case(place))
                                .map(|p| p.position),
                            _ => None,
                        })
                        .or(self.gad_bases[index].map(|base| base.0))
                    };
                    let base_orientation = if oriented {
                        None
                    } else {
                        last_started(&actor.tracks, t, |a| {
                            matches!(a, Action::JumpToPlace { .. })
                        })
                        .and_then(|tr| match &tr.action {
                            Action::JumpToPlace { place, .. } => self
                                .stage
                                .as_ref()?
                                .places
                                .iter()
                                .find(|p| p.name.eq_ignore_ascii_case(place))
                                .map(|p| p.orientation),
                            _ => None,
                        })
                        .or(self.gad_bases[index].map(|base| base.1))
                    };
                    if let Some(o) = world.object_mut(id) {
                        if let Some(base) = base {
                            o.position = base;
                        }
                        if let Some(base) = base_orientation {
                            o.orientation = base;
                        }
                        o.position = (Vec3::from(o.position) + offset).to_array();
                        o.orientation = (rotation * Quat::from_array(o.orientation))
                            .normalize()
                            .to_array();
                    }
                }
                // Standing on the floor (38 and 43): the height is the floor under the actor.
                let snap = on_track(&actor.tracks, t, RAW_SNAP_TO_WALKMESH).is_some();
                if snap || on_track(&actor.tracks, t, RAW_AUTO_ADJUST_HEIGHT).is_some() {
                    if let Some(p) = world.object(id).map(|o| o.position) {
                        if let Some(z) = floor_height(world, p, snap) {
                            if let Some(o) = world.object_mut(id) {
                                o.position[2] = z;
                            }
                        }
                    }
                }
            }
        }
    }

    /// The state of the frame at the current time: the actors' places and headings, the animations,
    /// the camera and the fade.
    fn apply(&mut self, world: &mut World) {
        let t = self.time;
        let cut = Rc::clone(&self.cut);
        self.apply_actor_transforms(world, t);
        self.head_targets = cut.actors.iter().map(|actor| {
            let track = on_track(&actor.tracks, t, RAW_HEADTRACK)?;
            let Action::Headtrack { target_id, speed, .. } = &track.action else {
                return None;
            };
            let target = cut.actors.iter().position(|actor| actor.id as u64 == *target_id)?;
            self.objects[target].map(|_| (target, *speed))
        }).collect();
        self.posed_faces = self.faces_at(world, t);
        self.anims.clear();
        for (index, actor) in cut.actors.iter().enumerate() {
            let object = self.objects[index];
            // Retain all active tracks: scenes combine full-body clips, partial gestures,
            // and additive eye/lid animations at the same time.
            let mut running: Vec<(f32, Arc<AnimData>, f32, f32, bool, f32, f32, bool)> = Vec::new();
            if object.is_some() {
                if let Some(name) = self.base_poses[index].clone() {
                    if let Some(clip) = self.clip(&name) {
                        let clip_time = if clip.duration > 0.0 {
                            (t * actor.pose_speed).rem_euclid(clip.duration)
                        } else {
                            0.0
                        };
                        running.push((f32::NEG_INFINITY, clip, clip_time, 1.0, false, 0.0, UNBOUNDED, true));
                    }
                }
            }
            for track in &actor.tracks {
                let Action::Animation(anim) = &track.action else {
                    continue;
                };
                let over = track.stop < UNBOUNDED && t >= track.stop;
                if object.is_none() || anim.name.is_empty() || t < track.start || over {
                    continue;
                }
                let Some(sample) = track.animation_at(t) else {
                    continue;
                };
                if let Some(clip) = self.clip(&anim.name) {
                    let looping = *self.loop_cache.entry(Arc::as_ptr(&clip) as usize)
                        .or_insert_with(|| closes_as_loop(&clip));
                    // A track spanning at least two cycles plus matching endpoints is evidence
                    // of a loop. Short closed gestures can intentionally hold their last pose.
                    let spans_cycles = (track.stop - track.start) * anim.speed.abs() >= 2.0 * clip.duration;
                    let clip_time = if looping && spans_cycles {
                        sample.clip_time.rem_euclid(clip.duration)
                    } else {
                        sample.clip_time
                    };
                    let additive = clip.additive;
                    running.push((
                        track.start,
                        clip,
                        clip_time,
                        sample.weight,
                        additive,
                        anim.start_offset,
                        track.stop,
                        anim.play_gad && (!anim.gad_positions.is_empty() || !anim.gad_rotations.is_empty()),
                    ));
                }
            }
            running.sort_by(|a, b| a.0.total_cmp(&b.0));
            // Face and head tracks can pose an actor independently of its body animation.
            // Sample the idle beneath them, including while a head turn eases back.
            let turning_head = self.head_targets[index].is_some()
                || self.head_motion.borrow().1.get(index).is_some_and(|(turn, _)| *turn != Quat::IDENTITY);
            if !running.is_empty() || turning_head || self.posed_faces[index].is_some() {
                self.anims.push((
                    index,
                    running
                        .into_iter()
                        .map(|(track_start, c, t, w, a, start, stop, gad)| (c, t, w, a, start, track_start, stop, gad))
                        .collect(),
                ));
            }
        }
        // Resolve the current link tracks. Model cues consume the actual node matrices after posing.
        self.links.clear();
        for (index, actor) in cut.actors.iter().enumerate() {
            let Some(track) = link_track(&actor.tracks, t, cut.fps) else {
                continue;
            };
            let Action::LinkToActor {
                target_id,
                node_id,
                target_is_crust,
                use_offset,
            } = &track.action
            else {
                continue;
            };
            let Some(target) = cut.actors.iter().position(|a| a.id == *target_id) else {
                continue;
            };
            let node = if *node_id < 0 {
                LinkNode::Root
            } else if *target_is_crust {
                LinkNode::Crust(*node_id as u32)
            } else if let Some(name) = self.weapon_parts.as_deref()
                .and_then(|parts| crate::creature_model::attach_node_of(parts, *node_id as i32))
            {
                LinkNode::Named(name)
            } else {
                LinkNode::Root
            };
            let offset = if *use_offset {
                link_offset(actor, t.min(track.stop))
            } else {
                Mat4::IDENTITY
            };
            self.links.push(ActorLink { actor: index, target, offset, node });
            if self.moves_actors {
                let point = self.link_points.borrow().get(&index).copied().or_else(|| {
                    let target = world.object(self.objects[target]?)?;
                    Some(Mat4::from_rotation_translation(
                        Quat::from_array(target.orientation), Vec3::from(target.position),
                    ) * offset)
                });
                if let (Some(point), Some(id)) = (point, self.objects[index]) {
                    if let Some(o) = world.object_mut(id) {
                        let (_, orientation, position) = point.to_scale_rotation_translation();
                        o.position = position.to_array();
                        o.orientation = orientation.to_array();
                    }
                }
            }
        }
        self.places = self
            .objects
            .iter()
            .map(|object| {
                let o = world.object((*object)?)?;
                Some((Vec3::from(o.position), Quat::from_array(o.orientation)))
            })
            .collect();
        self.fog = self.fog_at(t);
        let anchor = if self.moves_actors {
            None
        } else {
            self.stage_anchor(world)
        };
        let camera = cut.active_camera(t);
        self.shot = camera.map(|actor| self.camera_shot(actor, t, anchor.as_ref()));
        self.fade = self.fade_at(t);
        self.dof = camera.and_then(|actor| cut.depth_of_field(actor, t));
        self.bloom = self.bloom_at(t);
        self.colour = self.colour_at(t);
        let blur = self.motion_blur_at(t);
        if blur.is_some() != self.motion_blur.is_some() {
            println!(
                "[cutscene] motion blur {} at {t:.1} s (blend {:?})",
                if blur.is_some() { "on" } else { "off" },
                blur
            );
        }
        self.motion_blur = blur;
        self.lights = self.lights_at(world, t);
        // The exe's rule (0x691ff0, called by the statement update 0x7cf840 in the cutscene game mode): the text is cleared
        // only when the statement's voice has started (`+0x61`) and the setting (`0xc32938 + 0x78`) is not above 0.
        // Level 1 ("dialogue only") and 2 ("and ambient dialogue", the barks) are the same for a cutscene line.
        self.subtitle = subtitle_at(world, &cut, t)
            .filter(|(_, voiced)| self.subtitles > 0 || !voiced)
            .map(|(text, _)| text);
        self.log_shot(world, t);
    }

    /// Print the shot once a second of cutscene time, when `DAO_CUTSCENE_LOG` is set: the camera,
    /// the fade and the subtitle, then each actor's object with its place, its hidden flag, its
    /// distance from the eye and its angle from the view axis (degrees), and its stored final place.
    fn log_shot(&mut self, world: &mut World, t: f32) {
        if t < self.logged + 1.0 || std::env::var_os("DAO_CUTSCENE_LOG").is_none() {
            return;
        }
        self.logged = t;
        let shot = self.shot;
        match shot {
            Some(s) => {
                let (sy, cy) = s.yaw.to_radians().sin_cos();
                let (sp, cp) = s.pitch.to_radians().sin_cos();
                println!(
                    "[shot] t={t:.2} eye=({:.2}, {:.2}, {:.2}) yaw={:.1} pitch={:.1} fov={:.1} look=({:.2}, {:.2}, {:.2}) fade={:?} fog={:?} subtitle={:?}",
                    s.eye.x, s.eye.y, s.eye.z, s.yaw, s.pitch, s.fov,
                    cp * cy, cp * sy, sp, self.fade, self.fog, self.subtitle
                );
            }
            None => println!("[shot] t={t:.2} no camera, fade={:?}", self.fade),
        }
        // The active camera: the track that names it, and the camera actor's own tracks
        let mut active: Option<(f32, i64, &str)> = None;
        for actor in &self.cut.actors {
            for track in &actor.tracks {
                if let Action::ActiveCamera { actor_id } = track.action {
                    if track.start <= t && active.is_none_or(|(s, _, _)| track.start >= s) {
                        active = Some((track.start, actor_id, actor.name.as_str()));
                    }
                }
            }
        }
        if let Some((start, id, owner)) = active {
            let target = self.cut.actors.iter().find(|a| a.id == id);
            match target {
                Some(a) => {
                    let mv = last_started(&a.tracks, t, |x| matches!(x, Action::MoveSpline));
                    let rot = last_started(&a.tracks, t, |x| matches!(x, Action::Rotate));
                    println!(
                        "[shot]   active camera: track {start:.2} on {owner}, target {} id {id} origin_pos={:?} origin_ori={:?} move={:?} rot={:?}",
                        a.name,
                        a.origin_pos,
                        a.origin_ori,
                        mv.map(|m| m.curves.iter().take(3).map(|c| c.value_at(t)).collect::<Vec<_>>()),
                        rot.map(|r| r.curves.iter().take(3).map(|c| c.value_at(t)).collect::<Vec<_>>()),
                    );
                }
                None => println!("[shot]   active camera: track {start:.2} on {owner}, target id {id} not in the cut"),
            }
        } else {
            println!("[shot]   active camera: none");
        }
        let eye = shot.map_or(Vec3::ZERO, |s| s.eye);
        let forward = shot.map(|s| {
            let (sy, cy) = s.yaw.to_radians().sin_cos();
            let (sp, cp) = s.pitch.to_radians().sin_cos();
            Vec3::new(cp * cy, cp * sy, sp)
        });
        // The sight from the eye to each bound actor's chest, against the area's collision: the
        // first surface on the way, if one stands before the chest
        let chests: Vec<Option<Vec3>> = self
            .objects
            .iter()
            .map(|o| {
                o.and_then(|id| world.object(id))
                    .map(|o| Vec3::from(o.position) + Vec3::Z * CHEST_HEIGHT)
            })
            .collect();
        let sights: Vec<Option<Hit>> = match (shot, world.area_collision()) {
            (Some(_), Some(collision)) => chests
                .iter()
                .map(|chest| {
                    let p = (*chest)?;
                    collision
                        .ray_cast(eye.to_array(), (p - eye).to_array())
                        .filter(|h| h.distance < (p - eye).length() - SIGHT_EPSILON)
                })
                .collect(),
            _ => vec![None; chests.len()],
        };
        for (index, actor) in self.cut.actors.iter().enumerate() {
            let object = self.objects[index].and_then(|id| world.object(id).map(|o| (id, o)));
            let line = match object {
                Some((id, o)) => {
                    let p = Vec3::from(o.position);
                    let d = p - eye;
                    let angle = match forward {
                        Some(f) if d.length() > 1e-6 => {
                            f.dot(d.normalize()).clamp(-1.0, 1.0).acos().to_degrees()
                        }
                        _ => f32::NAN,
                    };
                    let sight = match (shot, sights[index]) {
                        (None, _) => "n/a".to_string(),
                        (Some(_), None) => "clear".to_string(),
                        (Some(_), Some(h)) => format!(
                            "BLOCKED at {:.2} m, point ({:.2}, {:.2}, {:.2}), normal ({:.2}, {:.2}, {:.2})",
                            h.distance, h.point[0], h.point[1], h.point[2], h.normal[0], h.normal[1], h.normal[2]
                        ),
                    };
                    // A face track's pose needs the actor's clip, so the face shows only while one plays
                    let face = match (
                        &self.posed_faces[index],
                        self.anims.iter().any(|a| a.0 == index),
                    ) {
                        (None, _) => "none",
                        (Some(_), true) => "posed",
                        (Some(_), false) => "no clip",
                    };
                    format!(
                        "obj={id:?} tag={:?} world=({:.2}, {:.2}, {:.2}) hidden={} poses={} dist={:.1} angle={:.1} sight={sight} face={face}",
                        o.tag,
                        p.x,
                        p.y,
                        p.z,
                        world.is_cutscene_hidden(id),
                        self.poses[index].len(),
                        d.length(),
                        angle
                    )
                }
                None => "unbound".to_string(),
            };
            let f = actor.final_pos;
            println!(
                "[shot]   {index:2} {:<14} map={:<8} {line} cut_final=({:.2}, {:.2}, {:.2}) tracks={}",
                actor.name,
                actor.mapping_tag,
                f[0],
                f[1],
                f[2],
                actor.tracks.len()
            );
        }
    }

    /// Statements from bound actors in dialogue playback order. Explicitly skipping a line cut
    /// consumes the rest of its statements as well.
    pub(super) fn dialogue_statements(&self, skipped: bool) -> Vec<(ObjectId, String, u32)> {
        let end = if skipped { self.cut.duration } else { self.time };
        let mut statements: Vec<_> = self.cut.actors.iter().zip(&self.objects)
            .flat_map(|(actor, &object)| {
                actor.tracks.iter().filter_map(move |track| match &track.action {
                    Action::SpokenLine(line) if track.start <= end => {
                        Some((track.start, object?, line.voice()?))
                    }
                    _ => None,
                })
            })
            .collect();
        statements.sort_by(|a, b| a.0.total_cmp(&b.0));
        statements.into_iter().map(|(_, actor, (bank, line))| {
            (actor, bank.to_string(), line)
        }).collect()
    }

    /// The subtitle this frame, for the subtitle box (see `screens::subtitles`). None for none.
    pub fn subtitle(&self) -> Option<&str> {
        self.subtitle.as_deref()
    }

    /// Draw the movie the cutscene plays over `target`, if one plays (see `Playlist::draw`).
    pub fn movie(
        &mut self,
        gpu: &viewer::gpu::Gpu,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) -> bool {
        let Some(movie) = self.movie.as_mut().filter(|movie| movie.has_picture()) else {
            return false;
        };
        movie.draw(gpu, target, format, size);
        true
    }

    /// Whether a movie currently covers the world cutscene.
    pub fn movie_playing(&self) -> bool {
        self.movie.as_ref().is_some_and(Playlist::is_active)
    }

    /// Stop sounds this cutscene has already started when its movie and scene are skipped.
    /// Movie soundtracks can also be authored as independent sound tracks at time zero.
    pub fn stop_started_sounds(&self, world: &mut World) {
        world.request_sound(SoundRequest::StopCutscene { owner: self.sound_owner });
    }

    /// Stop the lip sync from statements this cut already started on its bound actors.
    pub fn stop_spoken_faces(&mut self, world: &mut World) {
        for (index, (actor, object)) in self.cut.actors.iter().zip(&self.objects).enumerate() {
            let Some(face) = object.and_then(|object| world.speaking_line(object).cloned()) else {
                continue;
            };
            if actor.tracks.iter().any(|track| {
                track.start <= self.time && matches!(&track.action,
                    Action::SpokenLine(line) if line.voice().is_some_and(|(_, id)| id == face.str_ref))
            }) {
                world.stop_line_face(&face);
                if let Some(pose) = self.posed_faces.get_mut(index) {
                    *pose = None;
                }
            }
        }
    }

    /// End the movie the cutscene plays, drawing its last image until the handoff completes.
    pub(crate) fn stop_movie_with_picture(&mut self) -> Option<FrozenPicture> {
        self.movie_end = None;
        self.movie.take()?.stop_with_picture()
    }

    pub(crate) fn take_finished_movie(&mut self) -> Option<FrozenPicture> {
        self.finished_movie.take()
    }

    /// End the movie the cutscene plays, as Escape does. True when a movie was playing.
    pub fn end_movie(&mut self) -> bool {
        let playing = self.movie_playing();
        self.movie = None;
        self.movie_end = None;
        playing
    }

    /// The fog this frame for the renderer (`Renderer::set_fog_override`): colour, density and cap. None
    /// when no fog track has started. The track's fourth value (the zenith) is not used.
    pub fn fog(&self) -> Option<(Vec3, f32, f32)> {
        self.fog
    }

    /// The object of the actor with cut id `id`, if the area has it. No actor has the id `u32::MAX`, which
    /// head tracks use for no target.
    fn actor_object(&self, cut: &Cutscene, id: u64) -> Option<ObjectId> {
        let index = cut.actors.iter().position(|a| a.id as u64 == id)?;
        self.objects[index]
    }

    /// Where a line cut's stage stands in the world (see [`StageAnchor`]): the stage places `actor1` and `actor2`, which
    /// the cut's PLAYER and OWNER actors jump to, are put on the two speakers' objects. None when the stage or either
    /// place or either object is missing, or the two stand on one spot.
    fn stage_anchor(&self, world: &World) -> Option<StageAnchor> {
        let stage = self.stage.as_ref()?;
        let speaker = |place: &str| -> Option<(Vec3, Vec3)> {
            let index = self.cut.actors.iter().position(|a| {
                a.tracks.iter().any(|t| {
                    matches!(&t.action, Action::JumpToPlace { place: p, .. } if p.eq_ignore_ascii_case(place))
                })
            })?;
            let object = world.object(self.objects[index]?)?;
            let at = stage
                .places
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(place))?;
            Some((Vec3::from(at.position), Vec3::from(object.position)))
        };
        let ((s1, w1), (s2, w2)) = (speaker("actor1")?, speaker("actor2")?);
        let (stage_dir, world_dir) = ((s2 - s1).truncate(), (w2 - w1).truncate());
        if stage_dir.length() < 1e-3 || world_dir.length() < 1e-3 {
            return None;
        }
        let yaw = world_dir.y.atan2(world_dir.x) - stage_dir.y.atan2(stage_dir.x);
        Some(StageAnchor {
            stage: s1,
            world: w1,
            yaw,
        })
    }

    /// The world-space shot of the active camera at time `t`.
    fn camera_shot(&self, actor: &Actor, t: f32, anchor: Option<&StageAnchor>) -> Shot {
        let jump = last_started(&actor.tracks, t, |a| {
            matches!(a, Action::JumpToCamera { .. })
        });
        let stage_camera = match jump.map(|track| &track.action) {
            Some(Action::JumpToCamera { camera, .. }) => {
                self.stage.as_ref().and_then(|s| stage_camera(s, camera))
            }
            _ => None,
        };

        let (mut eye, mut orientation) = match stage_camera {
            Some(c) => (Vec3::from(c.position), Quat::from_array(c.orientation)),
            None => {
                let mut eye =
                    match last_started(&actor.tracks, t, |a| matches!(a, Action::MoveSpline)) {
                        Some(track) if track.curves.len() >= 3 => {
                            Vec3::from(placed(actor, &track.curves, t))
                        }
                        _ => Vec3::from(actor.origin_pos),
                    };
                let mut orientation =
                    match last_started(&actor.tracks, t, |a| matches!(a, Action::Rotate)) {
                        Some(track) if !track.curves.is_empty() => euler_at(actor, &track.curves, t),
                        _ => Quat::from_array(actor.origin_ori),
                    };
                if let Some(stage) = &self.fixed_stage {
                    eye = Vec3::from(stage.point(eye.to_array()));
                    orientation = stage.rotation * orientation;
                }
                (eye, orientation)
            }
        };
        if let Some(anchor) = anchor.filter(|_| self.fixed_stage.is_none()) {
            // A dynamic stage carries camera splines and named cameras into the speakers' frame.
            eye = anchor.point(eye);
            orientation = Quat::from_rotation_z(anchor.yaw) * orientation;
        }
        for track in &actor.tracks {
            let Action::Shake(shake) = &track.action else { continue };
            let Some(sample) = shake_sample(track, shake, t) else { continue };
            match shake.shake_type {
                1 => orientation *= euler_rotation(sample),
                2 => {
                    let rotation = self.fixed_stage.as_ref().map_or(Quat::IDENTITY, |stage| stage.rotation);
                    let rotation = anchor.map_or(rotation, |a| Quat::from_rotation_z(a.yaw));
                    eye += rotation * sample;
                }
                _ => {}
            }
        }
        let orientation = orientation.normalize();
        let (yaw, pitch) = heading_pitch(orientation.to_array());
        let forward = orientation * Vec3::Y;
        let up = orientation * Vec3::Z;
        let (sin_yaw, cos_yaw) = yaw.to_radians().sin_cos();
        let upright = Vec3::new(sin_yaw, -cos_yaw, 0.0).cross(forward);
        let roll = forward.dot(upright.cross(up)).atan2(upright.dot(up));

        let fov = match last_started(&actor.tracks, t, |a| matches!(a, Action::Fov)) {
            Some(track) if !track.curves.is_empty() => track.curves[0].value_at(t),
            _ => stage_camera.map_or(
                DEFAULT_FOV,
                |c| if c.fov > 0.0 { c.fov } else { DEFAULT_FOV },
            ),
        };
        Shot {
            eye,
            yaw,
            pitch,
            roll,
            fov,
        }
    }

    /// The light tracks of the actors at `t` (types 33 to 35, see [`ActorLight`]), with the place of
    /// each actor's object. Only the actors with a light track that is on are listed.
    fn lights_at(&self, world: &World, t: f32) -> Vec<ActorLight> {
        let mut out = Vec::new();
        for (index, actor) in self.cut.actors.iter().enumerate() {
            let Some(id) = self.objects[index] else {
                continue;
            };
            let Some(position) = world.object(id).map(|o| o.position) else {
                continue;
            };
            let curve = |raw: u8, i: usize| {
                on_track(&actor.tracks, t, raw)
                    .and_then(|tr| tr.curves.get(i))
                    .map(|c| c.value_at(t))
            };
            let radius = curve(RAW_LIGHT_RADIUS, 0);
            let intensity = curve(RAW_LIGHT_INTENSITY, 0);
            let colour = match (
                curve(RAW_LIGHT_COLOUR, 0),
                curve(RAW_LIGHT_COLOUR, 1),
                curve(RAW_LIGHT_COLOUR, 2),
            ) {
                (Some(r), Some(g), Some(b)) => Some([r, g, b]),
                _ => None,
            };
            if radius.is_some() || intensity.is_some() || colour.is_some() {
                out.push(ActorLight {
                    position: Vec3::from(position),
                    radius,
                    intensity,
                    colour,
                });
            }
        }
        out
    }

    /// The scene's point lights with the cutscene's light tracks applied, for the renderer, or None
    /// when no actor has a light track on. `base` is the scene's own lights.
    pub fn point_lights(&self, base: &[PointLightSource]) -> Option<Vec<PointLightSource>> {
        if self.lights.is_empty() {
            return None;
        }
        let mut points = base.to_vec();
        for light in &self.lights {
            for point in points
                .iter_mut()
                .filter(|p| (p.position - light.position).length() <= LIGHT_REACH)
            {
                if let Some(radius) = light.radius {
                    point.radius = radius;
                }
                if light.colour.is_some() || light.intensity.is_some() {
                    let colour = light.colour.map_or(point.color, Vec3::from);
                    point.color = colour * light.intensity.unwrap_or(1.0);
                }
            }
        }
        Some(points)
    }

    /// The last track of the frame buffer effect `name` that has started and not stopped at `t`.
    fn effect_track_at(&self, name: &str, t: f32) -> Option<(&Track, &[EffectParam])> {
        let mut last: Option<(&Track, &[EffectParam])> = None;
        for actor in &self.cut.actors {
            for track in &actor.tracks {
                if let Action::FrameBufferEffect { effect, params } = &track.action {
                    let on = track.start <= t && (track.stop >= UNBOUNDED || t < track.stop);
                    if effect == name && on && last.is_none_or(|(l, _)| track.start >= l.start) {
                        last = Some((track, params));
                    }
                }
            }
        }
        last
    }

    /// A parameter of an effect track at `t`: its curve's value, or its own value when it has no curve, or `default`
    /// for a parameter the track does not name.
    fn effect_value(
        track: &Track,
        params: &[EffectParam],
        name: &str,
        default: f32,
        t: f32,
    ) -> f32 {
        match params.iter().find(|p| p.name.eq_ignore_ascii_case(name)) {
            Some(p) => match usize::try_from(p.curve_index)
                .ok()
                .and_then(|i| track.curves.get(i))
            {
                Some(curve) => curve.value_at(t),
                None => p.value,
            },
            None => default,
        }
    }

    /// The bloom at `t`: the last `da_bloom` track on, its parameters over the effect file's defaults (the names
    /// are the area list's, `viewer::assets::read_bloom`).
    fn bloom_at(&self, t: f32) -> Option<viewer::bloom::BloomParams> {
        let (track, params) = self.effect_track_at(BLOOM_EFFECT, t)?;
        let d = viewer::bloom::BloomParams::default();
        let value = |name: &str, default: f32| Self::effect_value(track, params, name, default, t);
        Some(viewer::bloom::BloomParams {
            brightness: value("Brightness", d.brightness),
            contrast: value("Contrast", d.contrast),
            glow_intensity: value("GlowIntensity", d.glow_intensity),
            h_blur_width: value("HBlurWidth", d.h_blur_width),
            v_blur_width: value("VBlurWidth", d.v_blur_width),
        })
    }

    /// The colour matrix at `t`: the last `da_hsvmatrix` track on, its Hue, Saturation, Brightness and Contrast (the
    /// names of `da_hsvmatrix.ffx.xml`, with its defaults 0, 1, 1, 1).
    fn colour_at(&self, t: f32) -> Option<viewer::gamma::ColourMatrix> {
        let (track, params) = self.effect_track_at(HSV_EFFECT, t)?;
        let value = |name: &str, default: f32| Self::effect_value(track, params, name, default, t);
        Some(viewer::gamma::hsl_matrix(
            value("Hue", 0.0),
            value("Saturation", 1.0),
            value("Brightness", 1.0),
            value("Contrast", 1.0),
        ))
    }

    /// The motion blur at `t`: the last `da_motionblur` track on, its `blend`.
    fn motion_blur_at(&self, t: f32) -> Option<f32> {
        let (track, params) = self.effect_track_at(MOTION_BLUR_EFFECT, t)?;
        Some(Self::effect_value(track, params, "blend", 0.0, t))
    }

    /// The motion blur this frame, for the renderer (`Renderer::set_motion_blur`). None when no `da_motionblur` track
    /// is on.
    pub fn motion_blur(&self) -> Option<f32> {
        self.motion_blur
    }

    /// The colour matrix this frame, for the renderer (`Renderer::set_colour_matrix`). None when no `da_hsvmatrix`
    /// track is on.
    pub fn colour_matrix(&self) -> Option<viewer::gamma::ColourMatrix> {
        self.colour
    }

    /// The bloom this frame, for the renderer (`Renderer::set_bloom_override`). None when no `da_bloom` track is on.
    pub fn bloom(&self) -> Option<viewer::bloom::BloomParams> {
        self.bloom
    }

    pub fn has_camera(&self) -> bool {
        self.shot.is_some()
    }

    /// The depth of field this frame, for the renderer (`viewer::dof`), in a frame of `size`. None when
    /// the cutscene has no depth of field or no camera.
    pub fn dof(&self, size: (u32, u32)) -> Option<viewer::dof::DofParams> {
        self.shot?;
        let [focus, focal_radius, near_fade, far_fade, max_blur] = self.dof?;
        Some(viewer::dof::DofParams {
            focus,
            focal_radius,
            near_fade,
            far_fade,
            max_blur,
            size,
        })
    }

    /// Both type-23 and type-44 tracks start the same retail facial player (`0x7cf992`, `0x7cea38`).
    /// Its start (`0x84eef0`) stops the previous animation before playing the new one.
    fn start_expression(&mut self, world: &mut World, object: ObjectId, str_ref: u32, start: f32) {
        let Some(set) = world.line_face_set(str_ref) else {
            return;
        };
        let Some(actor) = self.faces.actor_for(world, &set.group) else {
            return;
        };
        let Some(anim) = set.anims.into_iter().next() else {
            return;
        };
        if let Some(speech) = world.speaking_line(object).cloned() {
            world.stop_line_face(&speech);
        }
        self.expressions.insert(object, FaceExpression { start, actor, anim });
    }

    /// The face of each actor at `t`, using the active expression or the statement's speech clock.
    fn faces_at(
        &mut self,
        world: &mut World,
        t: f32,
    ) -> Vec<Option<(Arc<dragonage::facefx::Actor>, Vec<BoneDelta>)>> {
        let now = world.now();
        let lines = world.speaking_lines().to_vec();
        self.objects.iter().map(|object| {
            let object = (*object)?;
            self.expressions.get(&object)
                .and_then(|expression| {
                    let anim = &expression.anim;
                    let local = face_time(expression.start, t, anim.duration())?;
                    Some((expression.actor.clone(), expression.actor.pose_at(anim, local)))
                })
                .or_else(|| {
                    let line = lines.iter().find(|line| line.object == object)?;
                    let face = self.faces.actor_for(world, &line.anims.group)?;
                    let deltas = face.pose_at(line.anim()?, line.time_at(now));
                    Some((face, deltas))
                })
        }).collect()
    }

    /// The fog at `t`: the last set-fog track that has started, which holds until the cutscene ends.
    fn fog_at(&self, t: f32) -> Option<(Vec3, f32, f32)> {
        let mut last: Option<(f32, Fog)> = None;
        for actor in &self.cut.actors {
            for track in &actor.tracks {
                if let Action::SetFog(fog) = &track.action {
                    if track.start <= t && last.is_none_or(|(s, _)| track.start >= s) {
                        last = Some((track.start, *fog));
                    }
                }
            }
        }
        last.map(|(_, f)| (Vec3::from(f.colour), f.intensity, f.cap))
    }

    /// The fade at time `t`: the last colour fade that has started, from its start colour towards its
    /// end colour over its time to fade. It holds its end colour after that.
    fn fade_at(&self, t: f32) -> Option<[f32; 4]> {
        let mut last: Option<(&Track, &[EffectParam])> = None;
        for actor in &self.cut.actors {
            for track in &actor.tracks {
                if let Action::FrameBufferEffect { effect, params } = &track.action {
                    if effect == COLOUR_FADE
                        && track.start <= t
                        && last.is_none_or(|(l, _)| track.start >= l.start)
                    {
                        last = Some((track, params));
                    }
                }
            }
        }
        let (track, params) = last?;
        let colour = |name: &str| -> [f32; 4] {
            let mut c = [0.0; 4];
            for p in params.iter().filter(|p| p.name.eq_ignore_ascii_case(name)) {
                if (0..4).contains(&p.vector_index) {
                    c[p.vector_index as usize] = p.value;
                }
            }
            c
        };
        let (from, to) = (colour("StartColour"), colour("EndColour"));
        let time_to_fade = params
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case("TimeToFade"))
            .map(|p| p.value)
            .unwrap_or(if track.stop < UNBOUNDED {
                track.stop - track.start
            } else {
                0.0
            });
        let progress = if time_to_fade > 0.0 {
            ((t - track.start) / time_to_fade).clamp(0.0, 1.0)
        } else {
            1.0
        };
        Some(std::array::from_fn(|i| {
            from[i] + (to[i] - from[i]) * progress
        }))
    }

    /// The clip `name`, loaded once. A name with a `__N` variant suffix that the install does not
    /// have is loaded without it. None, with a note, if it does not load.
    fn clip(&mut self, name: &str) -> Option<Arc<AnimData>> {
        let rm = Arc::clone(&self.rm);
        self.clips
            .entry(name.to_string())
            .or_insert_with(|| {
                let loaded = viewer::assets::load_anim(&rm, name).or_else(|e| {
                    match name.rsplit_once("__") {
                        Some((base, variant)) if variant.bytes().all(|b| b.is_ascii_digit()) => {
                            viewer::assets::load_anim(&rm, base)
                        }
                        _ => Err(e),
                    }
                });
                match loaded {
                    Ok(clip) => Some(Arc::new(clip)),
                    Err(e) => {
                        note_once(format!(
                            "animation {name} of a cutscene does not load: {e:#}"
                        ));
                        None
                    }
                }
            })
            .clone()
    }
}

/// Cutscene and dialogue animation trees use the same state list. The `pose_N` state
/// identifies the animation for an actor's authored starting pose.
fn cutscene_pose_names(rm: &ResMan, tree: &str) -> HashMap<String, String> {
    let tree = if tree.contains('.') { tree.to_ascii_lowercase() } else { format!("{tree}.cub") };
    crate::creature_model::anb_states(rm, &tree).unwrap_or_default()
}

/// Closed clips can repeat when a CUT track outlasts the ANI. Compare every animated
/// channel, so a one-shot holds its authored final pose instead of jumping to its start.
fn closes_as_loop(clip: &AnimData) -> bool {
    !clip.tracks.is_empty() && clip.tracks.iter().all(|track| {
        let position = track.positions.first().zip(track.positions.last()).is_none_or(|(a, b)| {
            a.1.iter().zip(b.1).map(|(x, y)| (x - y) * (x - y)).sum::<f32>() < 1e-6
        });
        let rotation = track.rotations.first().zip(track.rotations.last()).is_none_or(|(a, b)| {
            let dot = a.1.iter().zip(b.1).map(|(x, y)| x * y).sum::<f32>().abs();
            // Compressed walk clips can have a small end-pose difference (the shipped
            // mov.walkf left toe is about 1.15 degrees between the first and last key).
            dot >= 1.0_f32.to_radians().cos()
        });
        let scale = track.scales.first().zip(track.scales.last()).is_none_or(|(a, b)| {
            a.1.iter().zip(b.1).map(|(x, y)| (x - y) * (x - y)).sum::<f32>() < 1e-6
        });
        position && rotation && scale
    })
}

/// Apply the same weights to the corrected root transforms as to the body clips. A clip
/// fading in must not drop the outgoing clip's root as soon as its weight becomes positive.
fn cutscene_blended_root_pose(
    skeleton: &Skeleton,
    idle: &AnimData,
    actor: &Actor,
    clips: &[&SceneClip],
) -> Option<RootPose> {
    let mut base = None;
    let mut blended = None;
    let mut authored_weight = 0.0;
    for clip in clips.iter().copied().filter(|c| !c.3 && c.2 > 0.0 && c.0.track("root").is_some()) {
        let (anim, time, weight, _, start, track_start, track_stop, gad) = clip;
        let root = if *gad {
            death_root_pose(skeleton, idle, anim, *time, *weight)
        } else {
            cutscene_stationary_root_pose(skeleton, idle, anim, *time, *weight).or_else(|| {
                // An independently animated world position already supplies the travel.
                if actor_has_moving_spline(actor, *track_start, *track_stop) {
                    return None;
                }
                posed_root_state(skeleton, idle, anim, *time, *weight)
                    .or_else(|| cutscene_root_pose(skeleton, anim, *time, *start, *weight))
            })
        };
        if *track_start == f32::NEG_INFINITY {
            base = root;
        } else {
            authored_weight += *weight;
            if let Some(root) = root {
                blended = Some(blended.map_or(root, |other| mix_root_poses(other, root)));
            }
        }
    }
    if let Some(mut base) = base {
        base.weight *= (1.0_f32 - authored_weight).max(0.0);
        if base.weight > 0.0 {
            blended = Some(blended.map_or(base, |root| mix_root_poses(base, root)));
        }
    }
    blended
}

fn mix_root_poses(mut a: RootPose, b: RootPose) -> RootPose {
    debug_assert_eq!(a.node, b.node);
    let fraction = b.weight / (a.weight + b.weight);
    a.local.translation = Vec3::from_array(a.local.translation)
        .lerp(Vec3::from_array(b.local.translation), fraction).to_array();
    a.local.rotation = quat_slerp(a.local.rotation, b.local.rotation, fraction);
    a.local.scale = Vec3::from_array(a.local.scale)
        .lerp(Vec3::from_array(b.local.scale), fraction).to_array();
    a.weight += b.weight;
    a
}

/// Layer a cutscene's partial clips over the actor's regular idle. Facial jitter and lid
/// clips are offsets, so they follow the absolute body and gesture layers.
fn cutscene_layers<'a>(
    idle: &'a AnimData,
    time: f32,
    clips: impl IntoIterator<Item = &'a SceneClip>,
) -> (Vec<(&'a AnimData, f32, f32)>, usize, usize) {
    let idle_time = if idle.duration > 0.0 {
        time.rem_euclid(idle.duration)
    } else {
        0.0
    };
    let mut layers = vec![(idle, idle_time, 1.0)];
    let mut additives = Vec::new();
    let mut body_from = layers.len();
    for clip in clips {
        let layer = (clip.0.as_ref(), clip.1, clip.2);
        if clip.3 {
            additives.push(layer);
        } else {
            layers.push(layer);
            // Base poses come first and hold underneath the authored body tracks.
            if clip.5 == f32::NEG_INFINITY {
                body_from += 1;
            }
        }
    }
    let additive_from = layers.len();
    layers.extend(additives);
    (layers, body_from, additive_from)
}

/// The text of the spoken line on at `t` (a type 23 track from its start to its stop, the last one
/// that started): its own text, or the talk table's string when it has none. None when no line is on.
/// Where a line cut's stage stands in the world: a turn about Z and a move that carry the stage place `actor1` onto
/// the first speaker and point the way from `actor1` to `actor2` along the way between the two speakers. The cut's
/// own placement of its stage is not decoded (`World::start_line_cutscene_resref`); this is the placement its two
/// speaker places suggest, with no scaling of the stage's distance between them.
#[derive(Debug, Clone, Copy, PartialEq)]
struct StageAnchor {
    stage: Vec3,
    world: Vec3,
    /// The turn about Z, in radians.
    yaw: f32,
}

impl StageAnchor {
    fn point(&self, p: Vec3) -> Vec3 {
        let d = p - self.stage;
        let (s, c) = self.yaw.sin_cos();
        self.world + Vec3::new(d.x * c - d.y * s, d.x * s + d.y * c, d.z)
    }
}

/// Full, area-bound films without a PLAYER actor only use MASTER for scene
/// actions such as cuts and narration. Keep the exploration hero out of those shots.
fn uncast_area_hero(cut: &Cutscene) -> bool {
    cut.stage.is_empty()
        && cut.area_required
        && cut.active_camera(0.0).is_some()
        && cut.actors.iter().any(|actor| {
            actor.name.eq_ignore_ascii_case("MASTER") && actor.model.eq_ignore_ascii_case("tools_null")
        })
        && !cut.actors.iter().any(|actor| actor_key(actor).eq_ignore_ascii_case("PLAYER"))
}

/// Bind named actors first, then assign numbered henchman roles from the
/// remaining active companions. Fixed stages use PLAYER for the hero and MASTER for scene tracks.
fn bind_actors(
    world: &World,
    cut: &Cutscene,
    tracked: &[(ObjectId, Vec<usize>)],
) -> Vec<Option<ObjectId>> {
    let fixed = world
        .game()
        .cutscene
        .as_ref()
        .is_some_and(|p| p.line_stage.is_some());
    // A line cut's OWNER actor is the talk's NPC: `World::start_line_cutscene_resref` gives it as the playback's
    // object (the cut files jump PLAYER to the stage place `actor1` and OWNER to `actor2`, 53450.cut). A cut a script
    // starts keeps its own binding: its OWNER stays unbound, as before.
    let line_owner = world
        .game()
        .cutscene
        .as_ref()
        .filter(|p| !p.moves_actors)
        .map(|p| p.object)
        .filter(|id| world.object(*id).is_some());
    bind_scene_actors(world, &cut.actors, tracked, fixed, line_owner)
}

fn bind_scene_actors(
    world: &World,
    actors: &[Actor],
    tracked: &[(ObjectId, Vec<usize>)],
    fixed: bool,
    line_owner: Option<ObjectId>,
) -> Vec<Option<ObjectId>> {
    const HENCHMAN_ROLES: [&str; 3] = ["HENCHMAN 1", "HENCHMAN 2", "HENCHMAN 3"];
    let hero = world.hero();
    let followers: Vec<_> = world
        .party()
        .into_iter()
        .filter(|id| Some(*id) != hero)
        .collect();
    let mut bound: Vec<Option<ObjectId>> = Vec::with_capacity(actors.len());
    for actor in actors {
        let key = actor_key(actor);
        if HENCHMAN_ROLES
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
        {
            bound.push(None);
            continue;
        }
        let free = |id: &ObjectId| !bound.contains(&Some(*id));
        let found = if key.eq_ignore_ascii_case("MASTER") {
            // The fixed-stage master supplies scene tracks. PLAYER owns the Warden's transform.
            hero.filter(|_| !fixed)
        } else if key.eq_ignore_ascii_case("PLAYER") {
            hero
        } else if key.eq_ignore_ascii_case("OWNER") && line_owner.is_some_and(|id| free(&id)) {
            line_owner
        } else if let Some((_, name)) = key
            .split_once(':')
            .filter(|(prefix, _)| prefix.eq_ignore_ascii_case("HENCH"))
        {
            followers.iter().copied().filter(free).find(|id| {
                world.object(*id).is_some_and(|o| {
                    o.tag.eq_ignore_ascii_case(name) || o.resref.eq_ignore_ascii_case(name)
                })
            })
        } else {
            tracked.iter().map(|(id, _)| *id).filter(free).find(|id| {
                world
                    .object(*id)
                    .is_some_and(|o| o.tag.eq_ignore_ascii_case(key))
            })
        };
        let found = found.or_else(|| {
            if actor.creature.is_empty() {
                return None;
            }
            tracked.iter().map(|(id, _)| *id).filter(free).find(|id| {
                world
                    .object(*id)
                    .is_some_and(|o| o.resref.eq_ignore_ascii_case(&actor.creature))
            })
        });
        bound.push(found);
    }
    let mut remaining = followers;
    remaining.retain(|id| !bound.contains(&Some(*id)));
    for (id, name) in remaining.into_iter().zip(HENCHMAN_ROLES) {
        if let Some(index) = actors
            .iter()
            .position(|actor| actor_key(actor).eq_ignore_ascii_case(name))
        {
            bound[index] = Some(id);
        }
    }
    bound
}

/// Apply the opening jumps of an embedded line while dialogue plays its voice and camera.
pub(crate) fn place_dialogue_actors(
    world: &mut World,
    rm: &ResMan,
    instance: &StageInstance,
    actors: &[Actor],
    tracked: &[(ObjectId, Vec<usize>)],
    owner: ObjectId,
) {
    let Some((stage, _)) = FixedStage::load(rm, instance) else {
        return;
    };
    let bound = bind_scene_actors(world, actors, tracked, true, Some(owner));
    for (actor, id) in actors.iter().zip(bound) {
        let Some(id) = id else { continue };
        let place = actor
            .tracks
            .iter()
            .rev()
            .find_map(|track| match &track.action {
                Action::JumpToPlace { place, .. } => stage
                    .places
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(place)),
                _ => None,
            });
        let Some(place) = place else { continue };
        let mut position = place.position;
        if actor
            .tracks
            .iter()
            .any(|track| track.raw_type == RAW_SNAP_TO_WALKMESH)
        {
            position[2] = floor_height(world, position, true).unwrap_or(position[2]);
        }
        if let Some(object) = world.object_mut(id) {
            object.position = position;
            object.orientation = place.orientation;
        }
    }
}

/// Resolve a placed stage's camera, including a place whose tag names its camera.
pub(crate) fn dialogue_stage_camera(rm: &ResMan, instance: &StageInstance, name: &str) -> Option<dragonage::cutscene::StageCamera> {
    let (stage, _) = FixedStage::load(rm, instance)?;
    stage_camera(&stage, name).cloned()
}

/// A camera action can name either a stage camera or a place whose tag names that camera.
fn stage_camera<'a>(stage: &'a Stage, name: &str) -> Option<&'a dragonage::cutscene::StageCamera> {
    stage.camera(name).or_else(|| {
        let place = stage.places.iter().find(|p| p.name.eq_ignore_ascii_case(name))?;
        stage.camera(&place.tag)
    })
}

/// Resolve the objects and authored animation states of the actors on an embedded dialogue stage.
pub(crate) fn dialogue_base_poses(
    world: &World,
    actors: &[Actor],
    tracked: &[(ObjectId, Vec<usize>)],
    owner: ObjectId,
) -> Vec<(ObjectId, String, f32)> {
    let bound = bind_scene_actors(world, actors, tracked, true, Some(owner));
    actors.iter().zip(bound).filter_map(|(actor, id)| {
        Some((id?, format!("pose_{}", actor.base_pose?), actor.pose_speed))
    }).collect()
}

/// Bind the explicitly authored headtrack actors and their target actors for a dialogue line.
pub(crate) fn dialogue_headtracks(world: &World, actors: &[Actor], tracked: &[(ObjectId, Vec<usize>)], owner: ObjectId) -> Vec<(ObjectId, ObjectId, f32, f32)> {
    let bound = bind_scene_actors(world, actors, tracked, true, Some(owner));
    actors.iter().enumerate().flat_map(|(i, actor)| {
        let bound = &bound;
        actor.tracks.iter().filter_map(move |track| {
            let Action::Headtrack { target_id, .. } = track.action else { return None };
            let target = actors.iter().position(|a| u64::try_from(a.id).ok() == Some(target_id))?;
            let (who, target) = (bound[i]?, bound[target]?);
            (who != target).then_some((who, target, track.start, track.stop))
        })
    }).collect()
}

fn actor_key(actor: &Actor) -> &str {
    if actor.mapping_tag.is_empty() {
        &actor.name
    } else {
        &actor.mapping_tag
    }
}

/// The creatures a cutscene made for its actors that go when it ends: all of them but the party's followers.
fn released_creatures(owned: &[ObjectId], followers: &[ObjectId]) -> Vec<ObjectId> {
    owned
        .iter()
        .copied()
        .filter(|id| !followers.contains(id))
        .collect()
}

/// Make a creature for each creature actor of the cutscene the world plays that no object in the
/// area drives (see [`bind_actors`]), at the actor's place in the cutscene. The play code rebuilds
/// the scene with them, then begins the cutscene with them bound, and gives them back to
/// [`CutscenePlay::release`] when the cutscene ends. Returns their ids.
pub fn spawn_unbound(world: &mut World, tracked: &[(ObjectId, Vec<usize>)]) -> Vec<ObjectId> {
    let Some(cut) = world
        .game()
        .cutscene
        .as_ref()
        .map(|p| Rc::clone(&p.cutscene))
    else {
        return Vec::new();
    };
    let bound = bind_actors(world, &cut, tracked);
    let mut spawned = Vec::new();
    for (actor, object) in cut.actors.iter().zip(&bound) {
        if object.is_some() || actor.creature.is_empty() {
            continue;
        }
        match world.spawn_cutscene_creature(&actor.creature, actor.origin_pos) {
            Ok(id) => spawned.push(id),
            Err(e) => println!("[cutscene] cannot spawn {}: {e}", actor.creature),
        }
    }
    spawned
}

/// The text of the spoken line on at `t` and whether it asks for a voice-over (the exe's "voice started": the port
/// does not look whether the bank holds the sample).
fn subtitle_at(world: &mut World, cut: &Cutscene, t: f32) -> Option<(String, bool)> {
    let (_, line) = cut
        .actors
        .iter()
        .flat_map(|a| &a.tracks)
        .filter(|tr| tr.start <= t && t < tr.stop)
        .filter_map(|tr| match &tr.action {
            Action::SpokenLine(line) => Some((tr.start, line)),
            _ => None,
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))?;
    let text = if line.text.text.is_empty() {
        world
            .string_table_text(line.text.strref as i32)
            .unwrap_or_default()
    } else {
        line.text.text.clone()
    };
    let voiced = !(line.no_vo_ingame || line.text.strref == u32::MAX || line.vobank.is_empty());
    (!text.is_empty()).then_some((text, voiced))
}

/// The last track of `tracks` matching `kind` that has started by `t`. Tracks are in queue order.
fn last_started(tracks: &[Track], t: f32, kind: impl Fn(&Action) -> bool) -> Option<&Track> {
    tracks
        .iter()
        .filter(|tr| kind(&tr.action) && tr.start <= t)
        .last()
}

fn latest_curve_key(track: &Track, t: f32) -> Option<f32> {
    let keys = || track
        .curves
        .iter()
        .take(3)
        .flat_map(|c| &c.keys);
    keys()
        .filter(|key| key.time <= t)
        .map(|key| key.time)
        .max_by(f32::total_cmp)
        .or_else(|| keys().map(|key| key.time).min_by(f32::total_cmp))
}

/// A later stage jump replaces a held move, including a jump on the last movement key.
fn active_actor_move(actor: &Actor, t: f32) -> Option<&Track> {
    let track = last_started(&actor.tracks, t, |a| matches!(a, Action::MoveSpline))?;
    let key_time = latest_curve_key(track, t).unwrap_or(track.start);
    let jump = last_started(&actor.tracks, t, |a| {
        matches!(a, Action::JumpToPlace { .. })
    });
    (!jump.is_some_and(|j| j.start >= track.start && key_time <= j.start)).then_some(track)
}

/// Sample authored animation displacement in CUT time, independently of the skeletal clip.
fn actor_gad(actor: &Actor, t: f32) -> Option<(Vec3, Quat)> {
    let (mut finished, active): (Vec<_>, Vec<_>) = actor
        .tracks
        .iter()
        .filter_map(|track| {
            let Action::Animation(anim) = &track.action else {
                return None;
            };
            let ended = track.stop < UNBOUNDED && t >= track.stop;
            (anim.play_gad
                && track.start <= t
                && (!ended || anim.extend_gad)
                && (!anim.gad_positions.is_empty() || !anim.gad_rotations.is_empty()))
            .then_some((track, anim))
        })
        .partition(|(track, _)| track.stop < UNBOUNDED && t >= track.stop);
    if finished.is_empty() && active.is_empty() {
        return None;
    }
    // Sample the finished extensions first to reconstruct the basis the live actions read.
    // Only unblended extensions with ApplyFutureGADs turn that basis (0x7d3a90, 0x7d3c80).
    finished.sort_by(|a, b| a.0.stop.total_cmp(&b.0.stop));
    let mut basis = Quat::IDENTITY;
    let mut offset = Vec3::ZERO;
    let mut direct = [Quat::IDENTITY; 2];
    let mut blended = [Vec::new(), Vec::new()];
    for (ended, (track, anim)) in finished
        .into_iter()
        .map(|pair| (true, pair))
        .chain(active.into_iter().map(|pair| (false, pair)))
    {
        let local = if ended { f32::INFINITY } else { t - track.start };
        let Some((point, turn)) = anim.gad_at(local) else {
            continue;
        };
        let point = basis * Vec3::from(point);
        let turn = Quat::from_array(turn);
        let group = usize::from(ended);
        if anim.blend_gad {
            let sample_time = if ended { track.stop } else { t };
            let weight = track.animation_at(sample_time).unwrap().weight;
            blended[group].push((point, turn, weight));
        } else {
            // The direct path adds the sample at full strength (0x7d92e0).
            offset += point;
            direct[group] = turn * direct[group];
            if ended && anim.apply_future_gads {
                basis = turn * basis;
            }
        }
    }
    // Retail applies extensions after live actions (0x7d8610), then normalizes
    // the queued blended weights to their own sum (0x7d8240).
    let [live_rotation, extended_rotation] = direct;
    let mut rotation = extended_rotation * live_rotation;
    let total: f32 = blended.iter().flatten().map(|(_, _, weight)| weight).sum();
    if total > 1e-6 {
        for (point, turn, weight) in blended.into_iter().flatten() {
            let share = weight / total;
            offset += point * share;
            rotation = Quat::IDENTITY.slerp(turn, share) * rotation;
        }
    }
    Some((offset, rotation.normalize()))
}

fn actor_has_moving_spline(actor: &Actor, start: f32, stop: f32) -> bool {
    actor
        .tracks
        .iter()
        .filter(|track| {
            matches!(track.action, Action::MoveSpline) && track.start < stop && track.stop > start
        })
        .any(|track| {
            track.curves.iter().take(3).any(|curve| {
                curve.keys.windows(2).enumerate().any(|(i, keys)| {
                    if keys[0].time >= stop || keys[1].time <= start {
                        return false;
                    }
                    (keys[1].value - keys[0].value).abs() > 1e-4
                        || curve.transitions.get(i).is_some_and(|transition| {
                            transition.kind == dragonage::cutscene::TRANSITION_BEZIER
                                && ((transition.control1.value - keys[0].value).abs() > 1e-4
                                    || (transition.control2.value - keys[0].value).abs() > 1e-4)
                        })
                })
            })
        })
}

/// The track types of the ones that are applied here but have no [`Action`] variant of their own.
const RAW_LINK_TO_ACTOR: u8 = 27;
const RAW_HEADTRACK: u8 = 28;
const RAW_SNAP_TO_WALKMESH: u8 = 38;
const RAW_ORIENTATION_FOLLOWS_CURVE: u8 = 39;
const RAW_AUTO_ADJUST_HEIGHT: u8 = 43;
const RAW_LIGHT_RADIUS: u8 = 33;
const RAW_LIGHT_INTENSITY: u8 = 34;
const RAW_LIGHT_COLOUR: u8 = 35;
/// How far from an actor a point light is taken to be the actor's, in metres (a guess: the light
/// nodes of a model are near its origin).
const LIGHT_REACH: f32 = 3.0;

/// An actor's light tracks at one time, applied to the scene's point lights near the actor. The
/// verified apply (0x7d3520, 0x7d3550, 0x7d3580) sets every light component of the actor: the radius
/// and the intensity are the curve values, the colour the three curves. How they combine with the
/// light's own colour is a guess: an intensity multiplies the colour, which is the light's own when
/// the track sets none.
#[derive(Debug, Clone, PartialEq)]
struct ActorLight {
    position: Vec3,
    radius: Option<f32>,
    intensity: Option<f32>,
    colour: Option<[f32; 3]>,
}
/// How far above a point the floor probe starts, as the world's own placement does (see
/// `dragonage::actions`, `FLOOR_PROBE`).
const FLOOR_PROBE: f32 = 2.0;

/// The place of a move at `t`: its first three curves, rotated by the actor's orientation and
/// added to its origin (verified 0x7d32f0: the curves are rotated by the object's +0xf0 quaternion
/// and offset by its +0xe0 vector). The origin and orientation are the actor's `origin` fields of
/// the cutscene, which is a guess for what the binary stores there.
fn placed(actor: &Actor, curves: &[Curve], t: f32) -> [f32; 3] {
    let v: [f32; 3] = std::array::from_fn(|i| curves.get(i).map_or(0.0, |c| c.value_at(t)));
    let rotated = Quat::from_array(actor.origin_ori).mul_vec3(Vec3::from(v));
    (rotated + Vec3::from(actor.origin_pos)).to_array()
}

/// The velocity of a move at `t`, in the frame of [`placed`]: the slopes of its first three curves,
/// rotated by the actor's orientation (not offset).
fn placed_slope(actor: &Actor, curves: &[Curve], t: f32) -> [f32; 3] {
    let v: [f32; 3] = std::array::from_fn(|i| curves.get(i).map_or(0.0, |c| c.slope_at(t)));
    Quat::from_array(actor.origin_ori)
        .mul_vec3(Vec3::from(v))
        .to_array()
}

/// The track of type `raw` that has started by `t` and has not stopped (the last one, if several).
/// The time into a face track's animation at `t`, when the track started at `start` and its animation of
/// `duration` seconds is running: `None` before the track and after the animation.
fn face_time(start: f32, t: f32, duration: f32) -> Option<f32> {
    let local = t - start;
    (0.0..=duration).contains(&local).then_some(local)
}

fn on_track(tracks: &[Track], t: f32, raw: u8) -> Option<&Track> {
    tracks
        .iter()
        .rev()
        .find(|tr| tr.raw_type == raw && tr.start <= t && (tr.stop >= UNBOUNDED || t < tr.stop))
}

/// Keep an attachment across adjacent authored samples of the same socket. Editors can
/// place the preceding track's last sample one frame before the next starts. A longer
/// gap or a link to another socket still returns the prop to its free transform.
fn link_track(tracks: &[Track], t: f32, fps: i64) -> Option<&Track> {
    if let Some(active) = on_track(tracks, t, RAW_LINK_TO_ACTOR) {
        return Some(active);
    }
    let links = || tracks.iter().filter(|track| track.raw_type == RAW_LINK_TO_ACTOR);
    let previous = links().filter(|track| track.stop <= t)
        .max_by(|a, b| a.stop.total_cmp(&b.stop))?;
    let next = links().filter(|track| t < track.start)
        .min_by(|a, b| a.start.total_cmp(&b.start))?;
    let frame_seconds = 1.0 / if fps > 0 { fps as f32 } else { 30.0 };
    let socket = |track: &Track| match track.action {
        Action::LinkToActor { target_id, node_id, target_is_crust, .. } => {
            Some((target_id, node_id, target_is_crust))
        }
        _ => None,
    };
    (next.start - previous.stop <= frame_seconds + 1.0e-4
        && socket(previous) == socket(next)).then_some(previous)
}

/// The height of the floor under an actor. SnapToWalkmesh (0x7da4f0) casts against
/// authored collision. AutoAdjustHeight uses the regular area floor probe.
fn floor_height(world: &mut World, p: [f32; 3], snap: bool) -> Option<f32> {
    let collision = world.area_collision()?;
    if snap {
        collision.snap_floor_height(p)
    } else {
        collision.floor_height(p[0], p[1], p[2] + FLOOR_PROBE)
    }
}

/// The heading (about +Z, zero along +X) and pitch, in degrees, of a quaternion's forward direction.
/// An object, a camera included, looks along its +Y (`facing::forward`; the stage `1p_200_all.stg`'s
/// camera `cam2_1_2` has its +Y towards the place `actor1` and its +X away from it).
fn heading_pitch(orientation: [f32; 4]) -> (f32, f32) {
    let q = Quat::from_array(orientation);
    let forward = q * Vec3::Y;
    (
        forward.y.atan2(forward.x).to_degrees(),
        forward.z.clamp(-1.0, 1.0).asin().to_degrees(),
    )
}

/// Retail 0x7da990 builds amplitude-weighted samples every .01 seconds. The apply
/// path selects the sample at the current track-local time. The waveform remains approximate.
fn shake_sample(track: &Track, shake: &dragonage::cutscene::Shake, t: f32) -> Option<Vec3> {
    let local = t - track.start;
    let duration = track.stop - track.start;
    if !(0.0..=duration).contains(&local) {
        return None;
    }
    let sample_time = (local * 100.0).floor() * 0.01;
    let envelope = |left: f32, length: f32| {
        if length > 0.0 { (left / length).clamp(0.0, 1.0) } else { 1.0 }
    };
    let gain = envelope(sample_time, shake.ramp_in)
        * envelope(duration - sample_time, shake.ramp_out);
    let sample = std::array::from_fn(|axis| {
        let amplitude = track.curves.get(axis).map_or(0.0, |c| c.value_at(track.start + sample_time));
        let noise_axis = if shake.correlated { 0 } else { axis as u64 };
        amplitude * gain * value_noise(shake.seed, shake.frequency, noise_axis, sample_time)
    });
    Some(Vec3::from_array(sample))
}

/// A smooth noise in [-1, 1] over time: the values at the whole periods around `t` are hashed from
/// `seed` and `axis`, and interpolated with a smoothstep. A guess at the engine's shake noise.
fn value_noise(seed: u64, frequency: f32, axis: u64, t: f32) -> f32 {
    let x = t * frequency.max(0.0) + axis as f32 * 0.37;
    let whole = x.floor();
    let fraction = x - whole;
    let smooth = fraction * fraction * (3.0 - 2.0 * fraction);
    let hash = |n: i64| -> f32 {
        let mut z = seed ^ (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ axis.rotate_left(32);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    };
    let (a, b) = (hash(whole as i64), hash(whole as i64 + 1));
    a + (b - a) * smooth
}

/// The orientation of a rotate track at `t`: the actor's origin orientation times Rz(curve 0) *
/// Rx(curve 1) * Ry(curve 2), the curves in degrees. Verified against the data: for all 109 actors
/// of `bdccs_intro` and `arl100cs_redcliffe_end` that rotate, this equals the actor's stored
/// `FinalOri` to 1e-2 (the order and the axes are the only ones that do; see NOTES.md).
fn euler_at(actor: &Actor, curves: &[Curve], t: f32) -> Quat {
    let angle = |c: usize| {
        curves
            .get(c)
            .map_or(0.0, |curve| curve.value_at(t).to_radians())
    };
    Quat::from_array(actor.origin_ori) * euler_rotation_radians(Vec3::new(angle(0), angle(1), angle(2)))
}

fn euler_rotation(degrees: Vec3) -> Quat {
    euler_rotation_radians(degrees * (std::f32::consts::PI / 180.0))
}

fn euler_rotation_radians(radians: Vec3) -> Quat {
    Quat::from_rotation_z(radians.x)
        * Quat::from_rotation_x(radians.y)
        * Quat::from_rotation_y(radians.z)
}

/// An animation that begins or ends far from upright supplies its own root pose.
/// This preserves a lying or fallen starting pose when the animation first takes
/// over, even when the separate camera stage already places the actor.
fn posed_root_state(
    skeleton: &Skeleton,
    idle: &AnimData,
    clip: &AnimData,
    time: f32,
    weight: f32,
) -> Option<RootPose> {
    let tipped = [0.0, clip.duration].into_iter().any(|frame| {
        death_root_pose(skeleton, idle, clip, frame, weight).is_some_and(|root| {
            let bind = Quat::from_array(skeleton.nodes[root.node].bind.rotation);
            let tilt = Quat::from_array(root.local.rotation) * bind.inverse();
            (tilt * Vec3::Z).z < std::f32::consts::FRAC_1_SQRT_2
        })
    });
    if tipped {
        death_root_pose(skeleton, idle, clip, time, weight)
    } else {
        None
    }
}

/// Recover the posed joint and the rotation from the model's neutral facing.
fn head_frame(skeleton: &Skeleton, palette: &[Bone]) -> Option<(usize, glam::Mat4, Quat)> {
    let head = skeleton.nodes.iter().position(|node| {
        node.bone.is_some() && node.name.eq_ignore_ascii_case("head")
    }).or_else(|| {
        skeleton.nodes.iter().position(|node| {
            node.bone.is_some() && node.name.to_ascii_lowercase().contains("head")
        })
    })?;
    let bone = skeleton.nodes[head].bone?;
    let skin = glam::Mat4::from_cols_array(palette.get(bone)?);
    let world = skin * glam::Mat4::from_cols_array(skeleton.inverse_bind.get(bone)?).inverse();
    let (_, basis, _) = skin.to_scale_rotation_translation();
    (basis.is_finite() && world.is_finite()).then_some((head, world, basis.normalize()))
}

fn eye_centre(skeleton: &Skeleton, palette: &[Bone]) -> Option<Vec3> {
    let left = bone_point(skeleton, palette, "Eye_Left")?;
    let right = bone_point(skeleton, palette, "Eye_Right")?;
    Some((left + right) * 0.5)
}

fn head_turn(direction: Vec3) -> Quat {
    let Some(toward) = direction.try_normalize() else { return Quat::IDENTITY };
    let turn = Quat::from_rotation_arc(Vec3::Y, toward);
    smooth_head_turn(Quat::IDENTITY, turn, MAX_HEAD_TURN)
}

/// Ease a correction in head-local space so changes to the underlying pose carry the gaze.
fn smooth_head_turn(previous: Quat, desired: Quat, limit: f32) -> Quat {
    let angle = previous.angle_between(desired);
    if angle <= limit || angle < 1e-5 {
        desired
    } else {
        previous.slerp(desired, limit / angle)
    }
}

#[cfg(test)]
fn aim_head(skeleton: &Skeleton, palette: &mut [Bone], target: Vec3) {
    let Some((_, head, basis)) = head_frame(skeleton, palette) else { return };
    let offset = target - head.w_axis.truncate();
    let turn = basis * head_turn(basis.inverse() * offset) * basis.inverse();
    turn_head(skeleton, palette, turn);
}

fn turn_head(skeleton: &Skeleton, palettes: &mut [Bone], turn: Quat) {
    let Some((head, world, _)) = head_frame(skeleton, palettes) else { return };
    let joint = world.w_axis.truncate();
    let about = glam::Mat4::from_translation(joint)
        * glam::Mat4::from_quat(turn)
        * glam::Mat4::from_translation(-joint);
    // The nodes come parents first, so a node is in the head's subtree when its parent is, or it is the head
    let mut in_head = vec![false; skeleton.nodes.len()];
    for (i, node) in skeleton.nodes.iter().enumerate() {
        in_head[i] = i == head || node.parent.is_some_and(|p| in_head[p]);
        if let (true, Some(b)) = (in_head[i], node.bone) {
            palettes[b] = (about * glam::Mat4::from_cols_array(&palettes[b])).to_cols_array();
        }
    }
}

fn model_actor_transform(actor: &Actor, time: f32) -> ([f32; 3], [f32; 4]) {
    let position = last_started(&actor.tracks, time, |a| matches!(a, Action::MoveSpline))
        .filter(|tr| tr.curves.len() >= 3)
        .map_or(actor.origin_pos, |tr| placed(actor, &tr.curves, time));
    let orientation = last_started(&actor.tracks, time, |a| matches!(a, Action::Rotate))
        .map_or(actor.origin_ori, |tr| euler_at(actor, &tr.curves, time).to_array());
    (position, orientation)
}

fn link_offset(actor: &Actor, time: f32) -> Mat4 {
    let (position, orientation) = model_actor_transform(actor, time);
    let origin = Quat::from_array(actor.origin_ori);
    let position = origin.inverse() * (Vec3::from(position) - Vec3::from(actor.origin_pos));
    let orientation = origin.inverse() * Quat::from_array(orientation);
    Mat4::from_rotation_translation(orientation, position)
}

fn link_node_frame(skeleton: &Skeleton, palette: &[Bone], node: &LinkNode) -> Option<Mat4> {
    let target = match node {
        LinkNode::Named(name) => skeleton.nodes.iter().find(|n| n.name.eq_ignore_ascii_case(name))?,
        LinkNode::Crust(part) => skeleton.nodes.iter().find(|n| n.crust_part == Some(*part))?,
        LinkNode::Root => return Some(Mat4::IDENTITY),
    };
    let point = crate::creature_model::attach_point(skeleton, &target.name)?;
    let skin = target.bone.or(point.bone)
        .and_then(|bone| palette.get(bone))
        .map_or(Mat4::IDENTITY, Mat4::from_cols_array);
    Some(skin * point.bind)
}

/// Where the node named `name` of `skeleton` is in the model's space, from the palettes (a bone's palette is its
/// world matrix times the inverse bind). `None` when the skeleton has no bone of that name.
fn bone_point(skeleton: &Skeleton, palettes: &[Bone], name: &str) -> Option<Vec3> {
    let bone = skeleton
        .nodes
        .iter()
        .find(|n| n.bone.is_some() && n.name.eq_ignore_ascii_case(name))?
        .bone?;
    let world = glam::Mat4::from_cols_array(palettes.get(bone)?)
        * glam::Mat4::from_cols_array(&skeleton.inverse_bind[bone]).inverse();
    Some(world.transform_point3(Vec3::ZERO))
}

fn load_stage(rm: &ResMan, name: &str) -> Option<Stage> {
    if name.is_empty() {
        return None;
    }
    let ty = aurora::filetype::from_extension("stg")?;
    let loaded = rm
        .get(name, ty)
        .map_err(anyhow::Error::from)
        .and_then(|data| Stage::parse(&data).map_err(anyhow::Error::from));
    match loaded {
        Ok(stage) => Some(stage),
        Err(e) => {
            note_once(format!("stage {name} does not load: {e:#}"));
            None
        }
    }
}

/// What the track does not play, for a note. None for the tracks that play.
fn not_played(action: &Action) -> Option<String> {
    Some(match action {
        Action::Unknown(raw) => format!("cutscene track type {raw} is not identified; not played"),
        Action::Other {
            raw: RAW_SNAP_TO_WALKMESH | RAW_ORIENTATION_FOLLOWS_CURVE | RAW_AUTO_ADJUST_HEIGHT,
            ..
        } => return None,
        Action::Other { raw: 33..=35, .. } => return None,
        Action::Other { raw: 47, .. } => return None,
        Action::FrameBufferEffect { effect, .. }
            if effect != COLOUR_FADE
                && effect != DOF_EFFECT
                && effect != BLOOM_EFFECT
                && effect != HSV_EFFECT
                && effect != MOTION_BLUR_EFFECT =>
        {
            format!("cutscene screen effect {effect} (type 19) is not played")
        }
        Action::Other { raw, class } => format!("cutscene {class} (type {raw}) is not played"),
        _ => return None,
    })
}

/// Print a note once per process, so a track type that every cutscene has is not repeated.
fn note_once(message: String) {
    static NOTED: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    let noted = NOTED.get_or_init(|| Mutex::new(BTreeSet::new()));
    let fresh = noted
        .lock()
        .map_or(true, |mut set| set.insert(message.clone()));
    if fresh {
        eprintln!("cutscene: {message}");
    }
}

/// Draws a colour over the whole frame, blended by its alpha.
pub(crate) struct Fader {
    pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    bind: wgpu::BindGroup,
}

const FADE_SHADER: &str = "
struct Fade {
    colour: vec4<f32>,
}
@group(0) @binding(0) var<uniform> fade: Fade;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corners = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(corners[index], 0.0, 1.0);
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return fade.colour;
}
";

impl Fader {
    pub(crate) fn new(gpu: &viewer::gpu::Gpu, format: wgpu::TextureFormat) -> Fader {
        let device = &gpu.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cutscene fade"),
            source: wgpu::ShaderSource::Wgsl(FADE_SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("cutscene fade"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("cutscene fade"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("cutscene fade"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cutscene fade"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cutscene fade"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        Fader {
            pipeline,
            uniform,
            bind,
        }
    }

    pub(crate) fn draw(
        &self,
        gpu: &viewer::gpu::Gpu,
        target: &wgpu::TextureView,
        colour: [f32; 4],
        regions: &[[u32; 4]],
    ) {
        let bytes: Vec<u8> = colour.iter().flat_map(|c| c.to_ne_bytes()).collect();
        gpu.queue.write_buffer(&self.uniform, 0, &bytes);
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("cutscene fade"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cutscene fade"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind, &[]);
            if regions.is_empty() {
                pass.draw(0..3, 0..1);
            } else {
                for &[x, y, width, height] in regions {
                    pass.set_scissor_rect(x, y, width, height);
                    pass.draw(0..3, 0..1);
                }
            }
        }
        gpu.queue.submit(Some(encoder.finish()));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn installed_cutscene_base_pose_uses_its_cub_state() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let cut_type = aurora::filetype::from_extension("cut").unwrap();
        let cut = Cutscene::parse(&rm.get("36451", cut_type).unwrap()).unwrap();
        let player = cut.actors.iter().find(|a| a.mapping_tag == "PLAYER").unwrap();
        assert_eq!(player.base_pose, Some(59));
        let poses = cutscene_pose_names(&rm, &cut.blendtree);
        assert_eq!(poses.get("pose_59").map(|s| s.to_ascii_lowercase()), Some("mh.wi_ly_lp.ani".to_owned()));
        assert!(viewer::assets::load_anim(&rm, &poses["pose_59"]).is_ok());
        let intro = Cutscene::parse(&rm.get("bhmcs_intro", cut_type).unwrap()).unwrap();
        let guard = intro.actors.iter().find(|a| a.name == "bhm200cr_templar").unwrap();
        let segment = guard.tracks.iter().find(|track| {
            matches!(&track.action, Action::Animation(anim) if anim.name == "cs_guard.idle__2")
        }).unwrap();
        let Action::Animation(anim) = &segment.action else { unreachable!() };
        assert!(anim.start_offset > segment.stop - segment.start);
        let from = actor_gad(guard, segment.start + 0.1).unwrap().0;
        let later = actor_gad(guard, segment.start + 2.0).unwrap().0;
        assert!(from.distance(later) > 0.2, "guard GAD should move: {from:?} {later:?}");
    }
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_get_up_clip_starts_in_its_lying_root_pose() {
        use render::anim_dragonage::{SkeletonNode, Transform, MAT4_IDENTITY};
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let rest = viewer::assets::load_anim(&rm, "mh.po_pose_a").unwrap();
        let lying = viewer::assets::load_anim(&rm, "mh.wi_ly_lp").unwrap();
        let get_up = viewer::assets::load_anim(&rm, "mh.wi_ly_ex").unwrap();
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![SkeletonNode {
                name: "root".into(),
                parent: None,
                bone: Some(0),
                crust_part: None,
                bind: Transform::default(),
            }],
            bone_nodes: vec![0],
            inverse_bind: vec![MAT4_IDENTITY],
        };
        let before = death_root_pose(&skeleton, &rest, &lying, 0.0, 1.0).unwrap();
        let start = posed_root_state(&skeleton, &rest, &get_up, 0.0, 1.0).unwrap();
        let end = posed_root_state(&skeleton, &rest, &get_up, get_up.duration, 1.0).unwrap();
        assert!(Vec3::from(start.local.translation)
            .abs_diff_eq(Vec3::from(before.local.translation), 1e-4));
        assert!(Quat::from_array(start.local.rotation)
            .dot(Quat::from_array(before.local.rotation)).abs() > 0.999);
        assert!((Quat::from_array(end.local.rotation) * Vec3::Z).z > 0.99);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dalish_cutscenes_run_both_movement_channels_and_cast_party_roles() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let rm = Arc::new(rm);
        let cut_type = aurora::filetype::from_extension("cut").unwrap();
        let intro = Cutscene::parse(&rm.get("bed100cs_intro", cut_type).unwrap()).unwrap();
        let player = intro.actors.iter().find(|a| actor_key(a) == "PLAYER").unwrap();
        let (point, _) = actor_gad(player, 41.0).unwrap();
        assert!(point.x > 2.4 && point.y > 3.0, "first movement branch was lost: {point:?}");

        let mirror = Cutscene::parse(&rm.get("bed110cs_mirror_broken", cut_type).unwrap()).unwrap();
        let mut world = World::new(rm);
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let followers = [world.create_fake_pc(), world.create_fake_pc()];
        for &id in &followers {
            world.join_party(id);
        }
        let roles = bind_scene_actors(&world, &mirror.actors, &[], false, None);
        for (id, name) in followers.into_iter().zip(["HENCHMAN 1", "HENCHMAN 2"]) {
            let index = mirror.actors.iter().position(|a| actor_key(a) == name).unwrap();
            assert_eq!(roles[index], Some(id));
            assert!(active_actor_move(&mirror.actors[index], 1.0).is_some());
        }
    }

    #[test]
    fn gad_uses_a_stable_scene_base_instead_of_accumulating_each_frame() {
        use aurora::hash::HashAlgo;
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let animation = dragonage::cutscene::Animation {
            play_gad: true,
            speed: 1.0,
            gad_positions: vec![(0.0, [0.0; 3]), (2.0, [0.0, 4.0, 0.0])],
            ..Default::default()
        };
        let cut = Cutscene {
            duration: 3.0,
            actors: vec![Actor {
                name: "PLAYER".into(),
                origin_ori: Quat::IDENTITY.to_array(),
                tracks: vec![
                    track(
                        Action::MoveSpline,
                        0.0,
                        UNBOUNDED,
                        vec![
                            curve(&[(0.0, 0.0)]),
                            curve(&[(0.0, 0.0)]),
                            curve(&[(0.0, 0.0)]),
                        ],
                    ),
                    track(Action::Animation(animation), 0.0, 2.0, vec![]),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        world.start_cutscene_with("test", hero, cut, true);
        let play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).unwrap();
        play.apply_actor_transforms(&mut world, 1.0);
        let first = world.object(hero).unwrap().position;
        play.apply_actor_transforms(&mut world, 1.0);
        assert_eq!(world.object(hero).unwrap().position, first);
        assert!((first[1] - 2.0).abs() < 1e-5, "{first:?}");
    }
    #[test]
    fn head_target_turns_at_a_bounded_frame_independent_rate() {
        let target = Quat::from_rotation_arc(Vec3::Y, Vec3::X);
        let once = smooth_head_turn(Quat::IDENTITY, target, 0.5);
        let first = smooth_head_turn(Quat::IDENTITY, target, 0.25);
        let twice = smooth_head_turn(first, target, 0.25);
        assert!(once.abs_diff_eq(twice, 1e-5));
        assert!(((once * Vec3::Y).angle_between(Vec3::Y) - 0.5).abs() < 1e-5);
        assert_eq!(smooth_head_turn(once, Quat::IDENTITY, 0.51), Quat::IDENTITY);
    }
    #[test]
    fn gad_uses_track_time_independent_of_clip_offset_and_speed() {
        let mut actor = Actor {
            tracks: vec![track(
                Action::Animation(dragonage::cutscene::Animation {
                    play_gad: true,
                    speed: 2.0,
                    start_offset: 6.666,
                    gad_positions: vec![(0.0, [0.0, 0.0, 0.0]), (2.0, [0.0, 4.0, 0.0])],
                    ..Default::default()
                }),
                0.0,
                2.0,
                vec![],
            )],
            ..Default::default()
        };
        assert!((actor_gad(&actor, 0.5).unwrap().0.y - 1.0).abs() < 1e-5);
        assert!(actor_gad(&actor, 2.0).is_none());
        if let Action::Animation(anim) = &mut actor.tracks[0].action {
            anim.extend_gad = true;
        }
        assert!((actor_gad(&actor, 2.5).unwrap().0.y - 4.0).abs() < 1e-5);
    }
    #[test]
    fn gad_combines_live_tracks_and_keeps_authored_offsets() {
        let movement = |offset, start, stop, weight, blend_gad, extend_gad| {
            track(Action::Animation(dragonage::cutscene::Animation {
                play_gad: true,
                gad_positions: vec![(0.0, offset)],
                blend_gad,
                extend_gad,
                ..Default::default()
            }), start, stop, vec![curve(&[(start, weight)])])
        };
        let actor = Actor {
            tracks: vec![
                movement([2.0, 0.0, 0.0], 0.0, 2.0, 0.0, false, true),
                movement([3.0, 0.0, 0.0], 1.0, 4.0, 50.0, false, false),
                movement([0.0, 8.0, 0.0], 1.0, 4.0, 10.0, true, false),
                movement([0.0, 0.0, 4.0], 1.0, 4.0, 30.0, true, false),
            ],
            ..Default::default()
        };
        for t in [1.5, 2.5] {
            let (offset, _) = actor_gad(&actor, t).unwrap();
            assert!(offset.abs_diff_eq(Vec3::new(5.0, 2.0, 3.0), 1e-5));
        }
        assert_eq!(actor_gad(&actor, 4.0).unwrap().0, Vec3::new(2.0, 0.0, 0.0));
    }

    #[test]
    fn an_extended_gad_turn_can_reorient_later_motion() {
        let quarter_turn = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let mut actor = Actor {
            tracks: vec![
                track(Action::Animation(dragonage::cutscene::Animation {
                    play_gad: true,
                    extend_gad: true,
                    apply_future_gads: true,
                    gad_rotations: vec![(1.0, quarter_turn.to_array())],
                    ..Default::default()
                }), 0.0, 1.0, vec![]),
                track(Action::Animation(dragonage::cutscene::Animation {
                    play_gad: true,
                    gad_positions: vec![(0.0, [0.0, 1.0, 0.0])],
                    ..Default::default()
                }), 1.0, 2.0, vec![]),
            ],
            ..Default::default()
        };
        let (offset, rotation) = actor_gad(&actor, 1.5).unwrap();
        assert!(offset.abs_diff_eq(-Vec3::X, 1e-5));
        assert!(rotation.abs_diff_eq(quarter_turn, 1e-5));
        if let Action::Animation(anim) = &mut actor.tracks[0].action {
            anim.apply_future_gads = false;
        }
        let (offset, rotation) = actor_gad(&actor, 1.5).unwrap();
        assert!(offset.abs_diff_eq(Vec3::Y, 1e-5));
        assert!(rotation.abs_diff_eq(quarter_turn, 1e-5));
    }

    #[test]
    fn actor_spline_uses_unkeyed_defaults_and_full_rotation() {
        let rm = Arc::new(ResMan::new(aurora::hash::HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let cut = Cutscene {
            duration: 3.0,
            actors: vec![Actor {
                name: "PLAYER".into(),
                origin_ori: Quat::IDENTITY.to_array(),
                tracks: vec![
                    track(Action::MoveSpline, 0.0, UNBOUNDED, vec![held(3.0), held(4.0), held(5.0)]),
                    track(Action::Rotate, 0.0, UNBOUNDED, vec![held(45.0), held(20.0), held(10.0)]),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        world.start_cutscene_with("test", hero, cut, true);
        let play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).unwrap();
        play.apply_actor_transforms(&mut world, 1.0);
        let actor = world.object(hero).unwrap();
        assert_eq!(actor.position, [3.0, 4.0, 5.0]);
        assert!(Quat::from_array(actor.orientation).abs_diff_eq(
            euler_rotation(Vec3::new(45.0, 20.0, 10.0)),
            1e-6,
        ));
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn world_scene_clips_respect_the_bound_actors_rig() {
        let path = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&path).unwrap();
        let rat = viewer::assets::load_skeleton(&rm, "c_rat_smalla_0").unwrap().unwrap();
        let person = viewer::assets::load_skeleton(&rm, "hm_arm_dwpa_0").unwrap().unwrap();
        let idle = viewer::assets::load_anim(&rm, "c_rat.pause").unwrap();
        let dog = viewer::assets::load_skeleton(&rm, "c_doga_0").unwrap().unwrap();
        let bark = viewer::assets::load_anim(&rm, "c_dog.pausebarking").unwrap();
        assert!(SkinPlan::new(&dog, &bark).rig_compatible());
        assert!(!SkinPlan::new(&person, &bark).rig_compatible());

        let cut_type = aurora::filetype::from_extension("cut").unwrap();
        let cut = Cutscene::parse(&rm.get("mouse_find", cut_type).unwrap()).unwrap();
        let owner = cut.actors.iter().find(|actor| actor.name == "OWNER").unwrap();
        assert!(SkinPlan::new(&rat, &idle).rig_compatible());
        assert!(!SkinPlan::new(&person, &idle).rig_compatible());
        for anim in owner.tracks.iter().filter_map(|track| match &track.action {
            Action::Animation(anim) => Some(anim),
            _ => None,
        }) {
            let base = anim.name.rsplit_once("__").map_or(anim.name.as_str(), |(name, _)| name);
            let clip = viewer::assets::load_anim(&rm, base).unwrap();
            assert!(!SkinPlan::new(&rat, &clip).rig_compatible(), "{base}");
            assert!(SkinPlan::new(&person, &clip).rig_compatible(), "{base}");
        }
        let humanoid_idle = viewer::assets::load_anim(&rm, "mh.po_pose_a").unwrap();
        assert!(SkinPlan::new(&person, &humanoid_idle).rig_compatible());
        assert!(!SkinPlan::new(&dog, &humanoid_idle).rig_compatible());
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dwarf_scene_uses_the_authored_crowd_and_dialogue_poses() {
        use dragonage::conversation::Conversation;
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let cut_type = aurora::filetype::from_extension("cut").unwrap();
        let intro = Cutscene::parse(&rm.get("bdccs_intro", cut_type).unwrap()).unwrap();
        assert!(uncast_area_hero(&intro));
        let crouch = viewer::assets::load_anim(&rm, "cs_dwrfbg2.beg").unwrap();
        let neutral = viewer::assets::load_anim(&rm, "mh.po_pose_a").unwrap();
        let skeleton = Skeleton {
            nodes: vec![render::anim_dragonage::SkeletonNode {
                name: "Root".into(),
                parent: None,
                bone: Some(0),
                crust_part: None,
                bind: render::anim_dragonage::Transform::default(),
            }],
            bone_nodes: vec![0],
            inverse_bind: vec![render::anim_dragonage::MAT4_IDENTITY],
            animation_scale: [1.0; 3],
        };
        let root = cutscene_stationary_root_pose(&skeleton, &neutral, &crouch, 2.0, 1.0)
            .expect("the paired crowd pose has an absolute root offset");
        assert!(Vec3::from(root.local.translation).length() > 0.7);

        let dlg_type = aurora::filetype::from_extension("dlg").unwrap();
        let conv = Conversation::parse(&rm.get("bdc210_beraht", dlg_type).unwrap()).unwrap();
        let stage = conv.nodes.iter().find(|line| line.text.strref == 39412)
            .and_then(|line| line.placed_stage.as_ref()).unwrap();
        let rica = stage.actors.iter().find(|actor| actor.mapping_tag == "bdc210cr_rica").unwrap();
        assert_eq!(rica.base_pose, Some(130));
        let trees = crate::creature_model::anb_states(&rm, &stage.blendtree).unwrap();
        assert_eq!(trees["pose_130"], "fh.wi_sit_lp_cs.ani");
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dwarf_intro_walk_repeats_for_the_whole_track() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let walk = viewer::assets::load_anim(&rm, "mov.walkf").unwrap();
        assert!(closes_as_loop(&walk));
    }

    #[test]
    fn held_move_does_not_override_a_later_stage_jump() {
        let actor = Actor {
            tracks: vec![
                track(
                    Action::MoveSpline,
                    0.0,
                    UNBOUNDED,
                    vec![curve(&[(0.0, 1.0)])],
                ),
                track(
                    Action::JumpToPlace {
                        place: "next".into(),
                        look_at: "".into(),
                    },
                    11.0,
                    UNBOUNDED,
                    vec![],
                ),
            ],
            ..Default::default()
        };
        assert!(active_actor_move(&actor, 10.0).is_some());
        assert!(active_actor_move(&actor, 11.0).is_none());
        let boundary = Actor {
            tracks: vec![
                track(Action::MoveSpline, 0.0, UNBOUNDED, vec![curve(&[(0.0, 0.0), (2.0, 1.0)])]),
                track(Action::JumpToPlace { place: "end".into(), look_at: "".into() }, 2.0, UNBOUNDED, vec![]),
            ],
            ..Default::default()
        };
        assert!(active_actor_move(&boundary, 1.9).is_some());
        assert!(active_actor_move(&boundary, 2.0).is_none());
        let future = Actor {
            tracks: vec![track(
                Action::MoveSpline,
                0.0,
                UNBOUNDED,
                vec![curve(&[(8.95, 1.0), (9.0, 2.0)])],
            )],
            ..Default::default()
        };
        assert!(active_actor_move(&future, 8.0).is_some());
        assert!(!actor_has_moving_spline(&future, 0.0, 8.0));
        assert!(actor_has_moving_spline(&future, 8.0, 10.0));
        assert!(active_actor_move(&future, 9.0).is_some());
        assert!(!actor_has_moving_spline(&future, 10.0, 11.0));
    }

    #[test]
    fn head_aim_uses_model_forward_at_rotated_bind() {
        use render::anim_dragonage::{SkeletonNode, Transform, MAT4_IDENTITY};
        let bind_rotation = Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
        let bind = glam::Mat4::from_quat(bind_rotation);
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![SkeletonNode {
                name: "Head".into(),
                parent: None,
                bone: Some(0),
                crust_part: None,
                bind: Transform {
                    rotation: bind_rotation.to_array(),
                    ..Transform::default()
                },
            }],
            bone_nodes: vec![0],
            inverse_bind: vec![bind.inverse().to_cols_array()],
        };
        let mut palette = vec![MAT4_IDENTITY];
        aim_head(&skeleton, &mut palette, Vec3::Y * 2.0);
        for (a, b) in palette[0].iter().zip(MAT4_IDENTITY) {
            assert!((a - b).abs() < 1e-5);
        }
    }
    #[test]
    fn only_matching_clip_endpoints_are_loop_candidates() {
        use render::anim_dragonage::Track as BoneTrack;
        let mut clip = AnimData {
            name: "cycle".into(), duration: 1.0, additive: false, ignore_scale: false,
            tracks: vec![BoneTrack {
                bone: "foot".into(),
                positions: vec![(0.0, [0.0; 3]), (0.5, [1.0, 0.0, 0.0]), (1.0, [0.0; 3])],
                ..Default::default()
            }], skipped: vec![], index: Default::default(),
        };
        assert!(closes_as_loop(&clip));
        clip.tracks[0].positions[2].1 = [0.1, 0.0, 0.0];
        assert!(!closes_as_loop(&clip));
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn retail_cutscene_arms_share_the_authored_crossfade_weights() {
        use render::anim_dragonage::{skin_palette_layers_planned, quat_slerp};
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let rm = Arc::new(rm);
        let cut_type = aurora::filetype::from_extension("cut").unwrap();
        let idle = viewer::assets::load_anim(&rm, "mh_m.p").unwrap();

        for (name, tag, model, times, expected_clips) in [
            ("bed100cs_intro", "bed100cr_hunter1", "hm_cth_comb", [49.42, 49.87, 50.32], 2),
            ("bed100cs_intro", "PLAYER", "hm_arm_dwpa_0", [39.42, 40.87, 42.32], 2),
            ("bhmcs_intro", "bhm100cr_door_templar_1", "hm_arm_dwpa_0", [49.42, 49.87, 50.32], 1),
        ] {
            let skeleton = viewer::assets::load_skeleton(&rm, model).unwrap().unwrap();
            let cut = Cutscene::parse(&rm.get(name, cut_type).unwrap()).unwrap();
            let actor = cut.actors.iter().position(|actor| actor_key(actor) == tag).unwrap();
            let mut world = World::new(rm.clone());
            let hero = world.create_fake_pc();
            world.enter_module(hero);
            let object = world.create_fake_pc();
            world.object_mut(object).unwrap().tag = tag.into();
            world.start_cutscene_with(name, hero, cut, true);
            let mut play = CutscenePlay::begin(&mut world, &rm, &[(object, vec![])], 0, None).unwrap();
            let wrists = ["LeftWrist", "RightWrist"];
            let mut moved_wrist = 0.0_f32;
            for time in times {
                play.time = time;
                play.apply(&mut world);
                let (_, clips) = play.anims.iter().find(|(i, _)| *i == actor).unwrap();
                let (layers, body_from, additive_from) = cutscene_layers(&idle, time, clips);
                let body = &layers[body_from..additive_from];
                assert_eq!(body.len(), expected_clips);
                let plans: Vec<_> = layers.iter().map(|(clip, _, _)| SkinPlan::new(&skeleton, clip)).collect();
                let refs: Vec<_> = plans.iter().collect();
                let sampled = std::cell::RefCell::new(Vec::new());
                let palette = skin_palette_cutscene_planned_with(
                    &skeleton, &refs, &layers, body_from, additive_from, None,
                    |index, local| {
                        sampled.borrow_mut().push(local);
                        assert_eq!(sampled.borrow().len(), index + 1);
                        local
                    },
                );
                let old = skin_palette_layers_planned(&skeleton, &refs, &layers, additive_from, None);
                for joint in ["LeftShoulder", "RightShoulder", "LeftElbow", "RightElbow", "LeftWrist", "RightWrist"] {
                    let node = skeleton.nodes.iter().position(|n| n.name.eq_ignore_ascii_case(joint)).unwrap();
                    let a = body[0].0.sample_channels(joint, body[0].1).unwrap().rotation.unwrap();
                    let expected = if body.len() == 2 {
                        let total = body[0].2 + body[1].2;
                        assert!(total >= 0.99);
                        let b = body[1].0.sample_channels(joint, body[1].1).unwrap().rotation.unwrap();
                        quat_slerp(a, b, body[1].2 / total)
                    } else {
                        a
                    };
                    let dot = Quat::from_array(expected).dot(Quat::from_array(sampled.borrow()[node].rotation)).abs();
                    assert!(dot > 0.99999, "{name} {joint} at {time}: {dot}");
                }
                for wrist in wrists {
                    let before = bone_point(&skeleton, &old, wrist).unwrap();
                    let after = bone_point(&skeleton, &palette, wrist).unwrap();
                    let distance = before.distance(after);
                    moved_wrist = moved_wrist.max(distance);
                    eprintln!("{name} {tag} {time:.2} {wrist}: {distance:.4} m, from {before:?} to {after:?}");
                }
            }
            if expected_clips == 2 {
                assert!(moved_wrist > 0.02, "the wrong idle contribution moved a wrist by {moved_wrist}");
            } else {
                assert!(moved_wrist < 1e-4, "a single full-strength pose changed by {moved_wrist}");
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn retail_cutscene_root_keeps_the_outgoing_animation_during_a_crossfade() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let cut_type = aurora::filetype::from_extension("cut").unwrap();
        let cut = Cutscene::parse(&rm.get("51666_intro_1", cut_type).unwrap()).unwrap();
        let actor = cut.actors.iter().find(|actor| actor_key(actor) == "bed100cr_hunter3").unwrap();
        let skeleton = viewer::assets::load_skeleton(&rm, "hm_cth_comb").unwrap().unwrap();
        let idle = viewer::assets::load_anim(&rm, "mh_m.p").unwrap();
        let track_clip = |track: &Track, clip: Arc<AnimData>, t| {
            let Action::Animation(anim) = &track.action else { unreachable!() };
            let sample = track.animation_at(t).unwrap();
            (
                clip, sample.clip_time, sample.weight, false, anim.start_offset, track.start,
                track.stop, anim.play_gad && (!anim.gad_positions.is_empty() || !anim.gad_rotations.is_empty()),
            )
        };
        let (walk, scared) = ("mh.dg_wander_s_ex", "mh.dg_tk_scared_v2");
        let walk_clip = Arc::new(viewer::assets::load_anim(&rm, walk).unwrap());
        let scared_clip = Arc::new(viewer::assets::load_anim(&rm, scared).unwrap());
        let track = |name| actor.tracks.iter().find(|track|
            matches!(&track.action, Action::Animation(anim) if anim.name.starts_with(name))
        ).unwrap();
        let (walk_track, scared_track) = (track(walk), track(scared));
        let t = scared_track.start + 0.005;
        let walk = track_clip(walk_track, walk_clip, t);
        let scared = track_clip(scared_track, scared_clip, t);
        assert!(walk.2 > 0.95 && scared.2 > 0.0 && scared.2 < 0.05);
        let outgoing = cutscene_blended_root_pose(&skeleton, &idle, actor, &[&walk]).unwrap();
        let incoming = cutscene_blended_root_pose(&skeleton, &idle, actor, &[&scared]).unwrap();
        let mixed = cutscene_blended_root_pose(&skeleton, &idle, actor, &[&walk, &scared]).unwrap();
        assert!((mixed.weight - outgoing.weight - incoming.weight).abs() < 1e-5);
        let outgoing_position = Vec3::from_array(outgoing.local.translation);
        let incoming_position = Vec3::from_array(incoming.local.translation);
        let mixed_position = Vec3::from_array(mixed.local.translation);
        assert!(mixed_position.distance(outgoing_position) < 0.05 * incoming_position.distance(outgoing_position));
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn retail_cutscene_keeps_broad_authored_gestures_additive() {
        let install = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&install).unwrap();
        let rm = Arc::new(rm);
        let campaigns = dragonage::campaigns::Campaigns::discover(&install);
        let campaign = campaigns.campaign("Single Player").unwrap();
        let node = campaign.area_node("bed100ar_forest_clearing").unwrap();
        let area = dragonage::area::load_area(&rm, &node.area, &node.environment).unwrap();
        let mut world = World::new(rm.clone());
        world.load_module(campaign).unwrap();
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.enter_area(&area).unwrap();
        let tamlen = world.object_with_tag_in_play("bed100cr_tamlen").unwrap();
        let hunter = world.object_with_tag_in_play("bed100cr_hunter2").unwrap();
        assert!(world.start_line_cutscene_resref("51684_intro_9", tamlen, None));
        let tracked = [(pc, vec![0]), (tamlen, vec![1]), (hunter, vec![2])];
        let mut playback = CutscenePlay::begin(&mut world, &rm, &tracked, 0, None).unwrap();
        let hunter_index = playback.objects.iter().position(|id| *id == Some(hunter)).unwrap();
        assert!(playback.advance(&mut world, 13.26));
        let clips = &playback.anims.iter().find(|(index, _)| *index == hunter_index).unwrap().1;
        let gesture = clips.iter().find(|(clip, ..)| clip.name == "mh.po_2arm_01.ani").unwrap();
        let step = clips.iter().find(|(clip, ..)| clip.name == "mh.dg_stepaside_l_lp.ani").unwrap();
        assert!(gesture.0.tracks.len() > 64 && gesture.2 >= 0.99);
        assert!(gesture.3, "the full-weight arm gesture offsets the underlying body and face");
        assert!(!step.3, "the step's authored joints supply an absolute body pose");
    }

    #[test]
    fn partial_eye_clip_preserves_idle_body_and_eye_bind() {
        use render::anim_dragonage::{SkeletonNode, Track as BoneTrack, Transform, MAT4_IDENTITY};
        let q = [
            0.0,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        ];
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![
                SkeletonNode {
                    name: "arm".into(),
                    parent: None,
                    bone: Some(0),
                    crust_part: None,
                    bind: Transform::default(),
                },
                SkeletonNode {
                    name: "eye_left".into(),
                    parent: None,
                    bone: Some(1),
                    crust_part: None,
                    bind: Transform {
                        rotation: q,
                        ..Transform::default()
                    },
                },
            ],
            bone_nodes: vec![0, 1],
            inverse_bind: vec![
                MAT4_IDENTITY,
                [
                    0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
                ],
            ],
        };
        let clip = |name: &str, track: BoneTrack| AnimData {
            name: name.into(),
            duration: 1.0,
            tracks: vec![track],
            additive: false,
            ignore_scale: false,
            skipped: vec![],
            index: Default::default(),
        };
        let idle = clip(
            "idle",
            BoneTrack {
                bone: "arm".into(),
                rotations: vec![(0.0, q)],
                ..Default::default()
            },
        );
        let mut eye = clip(
            "eye",
            BoneTrack {
                bone: "eye_left".into(),
                rotations: vec![(0.0, [0.0, 0.0, 0.0, 1.0])],
                ..Default::default()
            },
        );
        eye.additive = true;
        let additive = eye.additive;
        let clips = vec![(Arc::new(eye), 0.0, 1.0, additive, 0.0, 0.0, 1.0, false)];
        let (layers, body_from, additive_from) = cutscene_layers(&idle, 0.0, &clips);
        let plans: Vec<_> = layers
            .iter()
            .map(|(c, _, _)| SkinPlan::new(&skeleton, c))
            .collect();
        let refs: Vec<_> = plans.iter().collect();
        let palette = skin_palette_cutscene_planned_with(
            &skeleton,
            &refs,
            &layers,
            body_from,
            additive_from,
            None,
            |_, local| local,
        );
        assert!(palette[0][1] > 0.99, "the idle arm stays rotated");
        assert!(
            (palette[1][0] - 1.0).abs() < 1e-5 && palette[1][1].abs() < 1e-5,
            "identity jitter leaves the eye at bind"
        );
    }

    use super::*;
    use aurora::hash::HashAlgo;
    use dragonage::cutscene::{Actor, Curve, EffectParam, Key, Shake, SpokenLine};
    use dragonage::plot::TalkText;

    /// A quarter turn about Z (x, y, z, w), which takes +X to +Y.
    const QUARTER_Z: [f32; 4] = [
        0.0,
        0.0,
        std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
    ];

    #[test]
    fn move_is_rotated_by_the_origin_and_offset_by_it() {
        let actor = Actor {
            origin_pos: [10.0, 20.0, 1.0],
            origin_ori: QUARTER_Z,
            ..Actor::default()
        };
        // The curves give (2, 0, 0): rotated to (0, 2, 0), then offset by the origin.
        let curves = [
            curve(&[(0.0, 2.0)]),
            curve(&[(0.0, 0.0)]),
            curve(&[(0.0, 0.0)]),
        ];
        let p = placed(&actor, &curves, 0.0);
        assert!(
            (p[0] - 10.0).abs() < 1e-4 && (p[1] - 22.0).abs() < 1e-4 && (p[2] - 1.0).abs() < 1e-4,
            "{p:?}"
        );
        // With no origin the move is the curves themselves.
        let identity = Actor {
            origin_ori: [0.0, 0.0, 0.0, 1.0],
            ..Actor::default()
        };
        let plain = placed(&identity, &curves, 0.0);
        assert_eq!(plain, [2.0, 0.0, 0.0]);
        // The velocity is rotated the same way, not offset.
        let slope = [
            curve(&[(0.0, 0.0), (2.0, 4.0)]),
            curve(&[(0.0, 0.0)]),
            curve(&[(0.0, 0.0)]),
        ];
        let v = placed_slope(&actor, &slope, 1.0);
        assert!(v[0].abs() < 1e-4 && (v[1] - 2.0).abs() < 1e-4, "{v:?}");
    }

    #[test]
    fn a_rotate_turns_from_the_origin_orientation_and_a_camera_looks_along_y() {
        // Origin: a quarter turn about Z. Rotate curve 0 (about Z): another quarter turn.
        let actor = Actor {
            origin_ori: QUARTER_Z,
            ..Actor::default()
        };
        let curves = [held(90.0), held(0.0), held(0.0)];
        let q = euler_at(&actor, &curves, 0.0);
        // Two quarter turns take +Y to -Y.
        let forward = q * Vec3::Y;
        assert!((forward - Vec3::NEG_Y).length() < 1e-5, "{forward:?}");
        // The origin's own orientation: a quarter turn takes +Y to -X, a heading of 180 degrees
        // (zero along +X).
        let (yaw, pitch) = heading_pitch(QUARTER_Z);
        assert!(
            (yaw.abs() - 180.0).abs() < 1e-3 && pitch.abs() < 1e-3,
            "{yaw} {pitch}"
        );
        // Curve 1 (about X) tips the +Y direction: a pitch, not a roll.
        let identity = Actor {
            origin_ori: [0.0, 0.0, 0.0, 1.0],
            ..Actor::default()
        };
        let tipped = euler_at(&identity, &[held(0.0), held(30.0), held(0.0)], 0.0);
        let (_, pitch) = heading_pitch(tipped.to_array());
        assert!((pitch - 30.0).abs() < 1e-3, "{pitch}");
    }

    /// The tracks end on the actors' stored final place, checked on the install: a move ends at
    /// `FinalPos` (the curves rotated by the origin orientation and offset by the origin) and a
    /// rotate at `FinalOri` (the origin orientation times the Euler rotation). Measured on the two
    /// cutscenes of NOTES.md: every rotating actor matches to 1e-2.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_tracks_end_on_the_stored_final_place_in_the_install() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir))
            .expect("indexing the install");
        let cut_type = aurora::filetype::from_extension("cut").expect("cut type");
        let end = 1.0e6;
        for name in ["bdccs_intro", "arl100cs_redcliffe_end"] {
            let cut =
                Cutscene::parse(&rm.get(name, cut_type).expect("the cutscene")).expect("it parses");
            let (mut rotated, mut moved) = (0, 0);
            for actor in &cut.actors {
                let rotate = last_started(&actor.tracks, end, |a| matches!(a, Action::Rotate));
                if let Some(track) = rotate.filter(|t| t.curves.len() >= 3) {
                    let q = euler_at(actor, &track.curves, end);
                    let f = Quat::from_array(actor.final_ori);
                    assert!(q.dot(f).abs() > 0.9999, "{name} {}", actor.name);
                    rotated += 1;
                }
                let moves = last_started(&actor.tracks, end, |a| matches!(a, Action::MoveSpline));
                if let Some(track) = moves.filter(|t| t.curves.len() >= 3) {
                    let p = Vec3::from(placed(actor, &track.curves, end));
                    let f = Vec3::from(actor.final_pos);
                    assert!((p - f).length() < 0.1, "{name} {}: {p:?} {f:?}", actor.name);
                    moved += 1;
                }
            }
            println!("{name}: {rotated} rotates and {moved} moves end on their final place");
            assert!(rotated > 10 && moved > 10);
        }
    }

    #[test]
    fn a_track_is_on_from_its_start_until_its_stop() {
        let track = |raw_type, start, stop| Track {
            raw_type,
            action: Action::Other {
                raw: raw_type,
                class: "SnapToWalkmesh",
            },
            start,
            stop,
            category: 0,
            curves: Vec::new(),
        };
        let tracks = [
            track(38, 1.0, 3.0),
            track(38, 5.0, UNBOUNDED),
            track(39, 0.0, UNBOUNDED),
        ];
        assert!(on_track(&tracks, 0.5, 38).is_none());
        assert!(on_track(&tracks, 2.0, 38).is_some());
        assert!(
            on_track(&tracks, 4.0, 38).is_none(),
            "stopped before the next one starts"
        );
        assert!(on_track(&tracks, 6.0, 38).is_some());
        assert!(on_track(&tracks, 6.0, 43).is_none());
    }

    /// A curve through the given (time, value) keys.
    fn curve(keys: &[(f32, f32)]) -> Curve {
        Curve {
            base: 0.0,
            keys: keys
                .iter()
                .map(|&(time, value)| Key { time, value })
                .collect(),
            transitions: Vec::new(),
        }
    }

    /// A curve that holds `value`.
    fn held(value: f32) -> Curve {
        Curve {
            base: value,
            ..Default::default()
        }
    }

    fn track(action: Action, start: f32, stop: f32, curves: Vec<Curve>) -> Track {
        let raw_type = match action {
            Action::ActiveCamera { .. } => 11,
            Action::Fov => 13,
            Action::MoveSpline => 17,
            Action::FrameBufferEffect { .. } => 19,
            _ => 0,
        };
        Track {
            raw_type,
            action,
            start,
            stop,
            category: 0,
            curves,
        }
    }

    /// A four-second cutscene with one camera. The camera moves along X from 10 to 20 (so 12.5 at
    /// one second and 15 at two), at a height of 5 and 3 metres, with a 60 degree field of view. The
    /// screen fades from clear to black over two seconds, from the second two.
    fn synthetic() -> Cutscene {
        let fade = Action::FrameBufferEffect {
            effect: COLOUR_FADE.to_string(),
            params: vec![
                EffectParam {
                    name: "StartColour".to_string(),
                    value: 0.0,
                    curve_index: -1,
                    vector_index: 3,
                },
                EffectParam {
                    name: "EndColour".to_string(),
                    value: 1.0,
                    curve_index: -1,
                    vector_index: 3,
                },
                EffectParam {
                    name: "TimeToFade".to_string(),
                    value: 2.0,
                    curve_index: -1,
                    vector_index: -1,
                },
            ],
        };
        let camera = Actor {
            name: "Camera".to_string(),
            id: 7,
            origin_ori: [0.0, 0.0, 0.0, 1.0],
            tracks: vec![
                track(Action::ActiveCamera { actor_id: 7 }, 0.0, 0.0, Vec::new()),
                track(
                    Action::MoveSpline,
                    0.0,
                    UNBOUNDED,
                    vec![curve(&[(0.0, 10.0), (4.0, 20.0)]), held(5.0), held(3.0)],
                ),
                track(Action::Fov, 0.0, UNBOUNDED, vec![held(60.0)]),
                track(fade, 2.0, UNBOUNDED, Vec::new()),
            ],
            ..Default::default()
        };
        Cutscene {
            duration: 4.0,
            actors: vec![camera],
            ..Default::default()
        }
    }

    fn started(world: &mut World, rm: &Arc<ResMan>) -> CutscenePlay {
        world.start_cutscene("synthetic", ObjectId::INVALID, synthetic());
        CutscenePlay::begin(world, rm, &[], 0, None).expect("the world plays a cutscene")
    }

    #[test]
    fn cutscene_camera_can_name_a_stage_place() {
        let stage = Stage {
            places: vec![dragonage::cutscene::StagePlace { name: "actor2".into(), tag: "closeup".into(), ..Default::default() }],
            cameras: vec![dragonage::cutscene::StageCamera { name: "closeup".into(), ..Default::default() }],
        };
        assert_eq!(stage_camera(&stage, "actor2").unwrap().name, "closeup");
    }

    #[test]
    fn animated_camera_spline_is_placed_in_a_dynamic_dialogue_stage() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let play = started(&mut world, &rm);
        let actor = play.cut.active_camera(1.0).unwrap();
        let local = play.camera_shot(actor, 1.0, None);
        let anchor = StageAnchor {
            stage: Vec3::new(1.0, 2.0, 0.0),
            world: Vec3::new(160.0, 100.0, 25.0),
            yaw: std::f32::consts::FRAC_PI_2,
        };
        let placed = play.camera_shot(actor, 1.0, Some(&anchor));
        assert!(placed.eye.abs_diff_eq(anchor.point(local.eye), 1e-5));
        assert!((placed.yaw - local.yaw - 90.0).abs() < 1e-4);
        assert_eq!(placed.pitch, local.pitch);
    }

    #[test]
    fn camera_moves_between_its_keys_and_the_cutscene_ends() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let mut play = started(&mut world, &rm);
        // The play camera's stand-in: the orbit the play code makes before the cutscene takes it.
        let mut camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 10.0, 100.0);

        assert!(play.advance(&mut world, 1.0));
        play.camera(&mut camera, (1280, 800));
        assert!(
            (camera.eye.x - 12.5).abs() < 1e-4,
            "x at one second: {}",
            camera.eye.x
        );
        assert_eq!((camera.eye.y, camera.eye.z), (5.0, 3.0));
        assert!((camera.fov_y.to_degrees() - 37.5).abs() < 1e-3);
        assert_eq!(play.fade, None, "the fade starts at two seconds");

        assert!(play.advance(&mut world, 1.0));
        play.camera(&mut camera, (1280, 800));
        assert!(
            (camera.eye.x - 15.0).abs() < 1e-4,
            "x at two seconds: {}",
            camera.eye.x
        );

        assert!(play.advance(&mut world, 1.0));
        let alpha = play.fade.expect("a fade at three seconds")[3];
        assert!((alpha - 0.5).abs() < 1e-4, "the fade is half way: {alpha}");

        // The last second ends the cutscene: the world drops its playback, and the play is done.
        assert!(!play.advance(&mut world, 1.0));
        assert!(world.game().cutscene.is_none());
    }

    #[test]
    fn a_light_track_changes_the_lights_near_its_actor_only() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let mut play = started(&mut world, &rm);
        assert!(play.point_lights(&[]).is_none(), "no light track on");
        play.lights = vec![ActorLight {
            position: Vec3::ZERO,
            radius: Some(7.0),
            intensity: Some(2.0),
            colour: None,
        }];
        let base = [
            PointLightSource {
                position: Vec3::new(1.0, 0.0, 0.0),
                color: Vec3::ONE,
                radius: 50.0,
                characters_only: false,
                is_static: true,
                owner: 0,
                priority: 0,
            },
            PointLightSource {
                position: Vec3::new(10.0, 0.0, 0.0),
                color: Vec3::ONE,
                radius: 50.0,
                characters_only: false,
                is_static: true,
                owner: 0,
                priority: 0,
            },
        ];
        let lit = play.point_lights(&base).expect("a light is changed");
        assert_eq!(lit[0].radius, 7.0);
        assert_eq!(
            lit[0].color,
            Vec3::splat(2.0),
            "the intensity multiplies the colour"
        );
        assert_eq!(lit[1], base[1], "the light out of reach is the scene's");
    }

    /// A head track turns the head toward its target, up to 75 degrees, and leaves the body's bones alone: a spine
    /// (bone 0) and a head (bone 1, its child), both at the identity pose, so the joint is the origin.
    #[test]
    fn a_head_track_turns_the_head_and_not_the_body() {
        let node =
            |name: &str, parent: Option<usize>, bone: usize| render::anim_dragonage::SkeletonNode {
                name: name.to_string(),
                parent,
                bone: Some(bone),
                crust_part: None,
                bind: Default::default(),
            };
        let identity = glam::Mat4::IDENTITY.to_cols_array();
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![node("Bip01 Spine", None, 0), node("Bip01 Head", Some(0), 1)],
            bone_nodes: vec![0, 1],
            inverse_bind: vec![identity, identity],
        };
        let looks = |palettes: &[Bone]| {
            glam::Mat4::from_cols_array(&palettes[1]).transform_vector3(Vec3::Y)
        };
        // Past the limit: the head turns 75 degrees, so it looks 15 degrees short of the target
        let mut palettes = vec![identity, identity];
        aim_head(&skeleton, &mut palettes, Vec3::new(10.0, 0.0, 0.0));
        assert_eq!(palettes[0], identity, "the body does not turn");
        assert!(
            (looks(&palettes).angle_between(Vec3::X) - 0.2618).abs() < 1e-3,
            "15 degrees short of the target"
        );
        // Within the limit: the head looks at the target
        let mut palettes = vec![identity, identity];
        let target = Vec3::new(10.0, 10.0, 0.0);
        aim_head(&skeleton, &mut palettes, target);
        assert!(
            looks(&palettes)
                .normalize()
                .abs_diff_eq(target.normalize(), 1e-4),
            "the head looks at the target"
        );
    }

    #[test]
    fn shake_type_selects_rotation_or_translation() {
        let rm = Arc::new(ResMan::new(aurora::hash::HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let play = started(&mut world, &rm);
        let mut actor = Actor {
            origin_ori: Quat::IDENTITY.to_array(),
            tracks: vec![Track {
                raw_type: 20,
                action: Action::Shake(Shake {
                    shake_type: 1,
                    seed: 7,
                    frequency: 0.6,
                    ..Default::default()
                }),
                start: 1.0,
                stop: 3.0,
                category: 0,
                curves: vec![held(5.0), held(5.0), held(5.0)],
            }],
            ..Default::default()
        };
        let base = play.camera_shot(&actor, 0.5, None);
        let rotated = play.camera_shot(&actor, 2.0, None);
        assert_eq!(rotated.eye, base.eye);
        assert_ne!((rotated.yaw, rotated.pitch, rotated.roll), (base.yaw, base.pitch, base.roll));
        assert_eq!(play.camera_shot(&actor, 3.5, None), base);

        let Action::Shake(shake) = &mut actor.tracks[0].action else { unreachable!() };
        shake.shake_type = 2;
        let moved = play.camera_shot(&actor, 2.0, None);
        assert_eq!((moved.yaw, moved.pitch, moved.roll), (base.yaw, base.pitch, base.roll));
        assert_ne!(moved.eye, base.eye);
        assert!((moved.eye - base.eye).abs().max_element() <= 5.0);
        assert_eq!(play.camera_shot(&actor, 2.0, None), moved);
    }

    /// A conversation line without a placed stage leaves the hero at their gameplay position.
    #[test]
    fn a_line_cut_leaves_its_actors_where_they_stand() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let standing = world.object(hero).expect("the hero").position;
        let master = Actor {
            name: "MASTER".to_string(),
            origin_ori: [0.0, 0.0, 0.0, 1.0],
            tracks: vec![track(
                Action::MoveSpline,
                0.0,
                UNBOUNDED,
                vec![
                    curve(&[(0.0, 500.0), (3.0, 500.0)]),
                    curve(&[(0.0, 500.0), (3.0, 500.0)]),
                    curve(&[(0.0, 0.0), (3.0, 0.0)]),
                ],
            )],
            ..Default::default()
        };
        let cut = Cutscene {
            duration: 3.0,
            actors: vec![master],
            ..Default::default()
        };
        world.start_cutscene_with("line", hero, cut, false);
        let mut play =
            CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("the line's cut plays");
        assert!(play.advance(&mut world, 1.0));
        assert_eq!(
            world.object(hero).expect("the hero").position,
            standing,
            "the hero stands where he was during a line cut"
        );
        while play.advance(&mut world, 0.5) {}
        assert_eq!(
            world.object(hero).expect("the hero").position,
            standing,
            "and after it"
        );
    }

    #[test]
    fn an_area_bound_dialogue_cut_keeps_its_world_space_move() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let cut = Cutscene {
            area: "pre100ar_kings_camp".to_string(),
            area_required: true,
            duration: 2.0,
            actors: vec![Actor {
                name: "player_placeholder".to_string(),
                mapping_tag: "PLAYER".to_string(),
                origin_ori: Quat::IDENTITY.to_array(),
                tracks: vec![track(
                    Action::MoveSpline,
                    0.0,
                    UNBOUNDED,
                    vec![held(582.0), curve(&[(0.0, 180.0), (2.0, 240.0)]), held(0.0)],
                )],
                ..Default::default()
            }],
            ..Default::default()
        };
        world.start_cutscene_with("line", hero, cut, false);
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("playing");

        assert!(play.advance(&mut world, 1.0));
        assert_eq!(world.object(hero).unwrap().position, [582.0, 210.0, 0.0]);
        assert!(!play.advance(&mut world, 1.0));
        assert_eq!(world.object(hero).unwrap().position, [582.0, 240.0, 0.0]);
    }

    #[test]
    fn a_fixed_dialogue_stage_keeps_the_jump_and_last_move_key_after_the_cut() {
        use dragonage::cutscene::StagePlace;

        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let cut = Cutscene {
            duration: 3.0,
            actors: vec![Actor {
                name: "PLAYER".to_string(),
                origin_ori: Quat::IDENTITY.to_array(),
                tracks: vec![
                    track(
                        Action::JumpToPlace {
                            place: "player".to_string(),
                            look_at: String::new(),
                        },
                        0.0,
                        UNBOUNDED,
                        Vec::new(),
                    ),
                    track(
                        Action::MoveSpline,
                        2.0,
                        UNBOUNDED,
                        vec![curve(&[(2.0, 4.0), (3.0, 8.0)]), held(1.0), held(2.0)],
                    ),
                    track(Action::Rotate, 0.0, UNBOUNDED, vec![held(0.0); 3]),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        world.start_cutscene_with("line", hero, cut, false);
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("playing");
        let placement = FixedStage {
            origin: Vec3::new(10.0, 20.0, 0.0),
            rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
        };
        let facing = placement.direction(Quat::IDENTITY.to_array());
        play.stage = Some(Stage {
            places: vec![StagePlace {
                name: "player".to_string(),
                position: placement.point([4.0, 1.0, 2.0]),
                orientation: facing,
                ..Default::default()
            }],
            ..Default::default()
        });
        play.fixed_stage = Some(placement);
        play.moves_actors = true;

        assert!(play.advance(&mut world, 1.0));
        let hero_object = world.object(hero).expect("the hero");
        assert!(Vec3::from(hero_object.position).abs_diff_eq(Vec3::new(9.0, 24.0, 2.0), 1e-5));
        assert_eq!(hero_object.orientation, facing);
        assert!(!play.advance(&mut world, 2.0));
        let hero_object = world.object(hero).expect("the hero");
        assert!(Vec3::from(hero_object.position).abs_diff_eq(Vec3::new(9.0, 28.0, 2.0), 1e-5));
        assert_eq!(hero_object.orientation, facing);
    }

    /// A cutscene a script starts while another plays replaces it: the old player is done without
    /// moving the new cutscene's clock, and a player for the new one runs to its end.
    #[test]
    fn a_cutscene_started_during_playback_replaces_the_old_player() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let cut = |duration| Cutscene {
            duration,
            ..Default::default()
        };
        world.start_cutscene("first", ObjectId::INVALID, cut(4.0));
        let mut first = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("playing");
        assert!(first.advance(&mut world, 1.0));
        world.start_cutscene("second", ObjectId::INVALID, cut(3.0));
        assert!(!first.advance(&mut world, 1.0), "the old player is done");
        assert_eq!(
            world.game().cutscene.as_ref().map(|p| p.time),
            Some(0.0),
            "the new cutscene's clock is not moved by the old player"
        );
        let mut second = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("playing");
        assert!(second.advance(&mut world, 1.0));
        assert!(!second.advance(&mut world, 3.0), "the new one ends at 3 s");
    }

    /// MASTER and PLAYER both drive the hero, as the cutscenes name it twice (a PLAYER actor beside
    /// MASTER in 2,289 of the install's 2,585): the second one does not lose the hero. A tagged
    /// creature with no object in the area stays unbound.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn redcliffe_court_stage_instances() {
        use dragonage::{area::load_area, campaigns::Campaigns};
        let install = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let campaigns = Campaigns::discover(&install);
        let campaign = campaigns.campaign("single player").or_else(|| campaigns.campaign("DAO_PRC_CP_1")).expect("Origins campaign");
        let (resources, _) = campaigns.mount(&install, campaign).unwrap();
        let node = campaign.area_node("arl220ar_castle_main_floor").unwrap();
        let area = load_area(&resources, &node.area, &node.environment).unwrap();
        let stage = area.stages.iter().find(|s| s.tag == "eamon_court").expect("placed court stage");
        let camera = dialogue_stage_camera(&resources, stage, "eamon").expect("the place's tagged camera");
        assert_eq!(camera.name, "1_2_3");
        assert_eq!(camera.fov, 40.0);
        assert!(Vec3::from(camera.position).distance(Vec3::from(stage.position)) > 1.0);
        let mut world = World::new(Arc::new(resources));
        let dialogue = world.conversation("arl230cr_eamon").unwrap();
        let line = dialogue.nodes.iter().find(|n| n.text.strref == 117677).unwrap();
        let actors = &line.placed_stage.as_ref().unwrap().actors;
        let teagan = actors.iter().find(|a| a.name == "arl110cr_teagan").unwrap();
        assert!(teagan.tracks.iter().any(|t| matches!(t.action, Action::Headtrack { target_id: 4, .. }) && t.start > 0.59 && t.start < 0.60));
    }

    #[test]
    fn master_and_player_both_bind_the_hero() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm);
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let actor = |name: &str, mapping: &str, creature: &str| Actor {
            name: name.to_string(),
            mapping_tag: mapping.to_string(),
            creature: creature.to_string(),
            ..Default::default()
        };
        let cut = Cutscene {
            actors: vec![
                actor("MASTER", "", ""),
                actor("PLAYER", "PLAYER", ""),
                actor("player_placeholder", "PLAYER", "bed200cr_hunter_m"),
                actor("Tamlen", "bed100cr_tamlen", ""),
            ],
            ..Default::default()
        };
        let bound = bind_actors(&world, &cut, &[]);
        assert_eq!(bound, vec![Some(hero), Some(hero), Some(hero), None]);
    }

    #[test]
    #[ignore = "needs DAO_PATH with Awakening"]
    fn embedded_awakening_dialogue_places_the_warden_and_mhairi() {
        use dragonage::{area::load_area, campaigns::Campaigns};
        let install = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let campaigns = Campaigns::discover(&install);
        let campaign = campaigns.campaign("DAO_PRC_EP_1").unwrap();
        let (resources, names) = campaigns.mount(&install, campaign).unwrap();
        let resources = Arc::new(resources);
        let mut world = World::new(resources.clone());
        world.set_resource_names(&names);
        world.load_module(campaign).unwrap();
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let node = campaign.area_node("int100ar_exterior").unwrap();
        let area = load_area(&resources, &node.area, &node.environment).unwrap();
        world.enter_area(&area).unwrap();
        let owner = world.objects_with_tag("int100cr_female_warden")[0];
        let dialogue = world.conversation("int100_female_warden").unwrap();
        let line = |strref| {
            dialogue
                .nodes
                .iter()
                .find(|node| node.text.strref == strref)
                .unwrap()
        };
        assert!(line(423028).placed_stage.is_none());
        let placement = line(423044).placed_stage.as_ref().unwrap();
        let stage = area
            .stages
            .iter()
            .find(|stage| stage.tag == placement.name)
            .unwrap();
        place_dialogue_actors(&mut world, &resources, stage, &placement.actors, &[], owner);

        // Final PC and OWNER transforms from the original post-dialogue quicksave.
        let hero = world.object(hero).unwrap();
        let owner = world.object(owner).unwrap();
        for (object, position, orientation) in [
            (
                hero,
                [72.96138, 65.346886, -1.7640867],
                [0.0, 0.0, 0.42261842, 0.9063077],
            ),
            (
                owner,
                [73.544846, 66.05961, -1.7440298],
                [0.0, 0.0, 0.79335344, 0.6087613],
            ),
        ] {
            assert!(Vec3::from(object.position).abs_diff_eq(Vec3::from(position), 1e-5));
            assert!(Quat::from_array(object.orientation)
                .abs_diff_eq(Quat::from_array(orientation), 1e-6));
        }
    }

    #[test]
    fn a_stageless_cutscene_restores_the_heros_gameplay_transform() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let position = [1.0, 2.0, 3.0];
        let orientation = [0.0, 0.0, 0.0, 1.0];
        let object = world.object_mut(hero).unwrap();
        object.position = position;
        object.orientation = orientation;
        let cut = Cutscene {
            duration: 4.0,
            actors: vec![Actor {
                name: "PLAYER".into(),
                origin_ori: orientation,
                tracks: vec![
                    track(
                        Action::MoveSpline,
                        0.0,
                        UNBOUNDED,
                        vec![curve(&[(0.0, 10.0), (4.0, 20.0)]), held(5.0), held(3.0)],
                    ),
                    track(Action::Rotate, 0.0, UNBOUNDED, vec![held(45.0)]),
                    track(Action::ChangeVisibility { visible: false }, 0.5, 0.5, Vec::new()),
                    track(Action::ChangeVisibility { visible: true }, 4.0, 4.0, Vec::new()),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };

        for skip in [false, true] {
            world.start_cutscene("temporary_placement", hero, cut.clone());
            let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).unwrap();
            assert!(play.advance(&mut world, 1.0));
            let object = world.object(hero).unwrap();
            assert_eq!(object.position, [12.5, 5.0, 3.0]);
            assert_ne!(object.orientation, orientation);

            if skip {
                play.skip(&mut world);
            } else {
                assert!(!play.advance(&mut world, 3.0));
                assert!(play.actor_hidden(hero));
                assert_eq!(
                    play.actor_transform(hero).unwrap().w_axis.truncate(),
                    Vec3::new(12.5, 5.0, 3.0)
                );
            }
            let object = world.object(hero).unwrap();
            assert_eq!(object.position, position);
            assert_eq!(object.orientation, orientation);
            assert!(!world.is_cutscene_hidden(hero));
        }
    }

    #[test]
    fn standalone_cutscenes_bind_numbered_and_named_party_roles() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm);
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let followers = ["first", "second", "named"].map(|tag| {
            let id = world.create_fake_pc();
            world.object_mut(id).unwrap().tag = tag.into();
            world.join_party(id);
            id
        });
        let actors = ["HENCHMAN 2", "hench:named", "PLAYER", "HENCHMAN 1"].map(|key| Actor {
            mapping_tag: key.into(),
            ..Default::default()
        });
        assert_eq!(
            bind_scene_actors(&world, &actors, &[], false, None),
            vec![Some(followers[1]), Some(followers[2]), Some(hero), Some(followers[0])]
        );
    }

    #[test]
    fn a_follower_the_cutscene_made_stays_when_the_cutscene_ends() {
        let (a, b) = (ObjectId(10), ObjectId(11));
        assert_eq!(released_creatures(&[a, b], &[]), vec![a, b]);
        assert_eq!(released_creatures(&[a, b], &[b]), vec![a]);
        assert!(released_creatures(&[a], &[a]).is_empty());
    }

    #[test]
    fn the_subtitle_is_the_spoken_line_on_now_when_the_setting_shows_them() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let line = |start, stop, text: &str| Track {
            raw_type: 23,
            action: Action::SpokenLine(SpokenLine {
                text: TalkText {
                    strref: 0,
                    text: text.to_string(),
                },
                ..Default::default()
            }),
            start,
            stop,
            category: 0,
            curves: Vec::new(),
        };
        // The second line starts before the first one stops: the later start is the one on
        let speaker = Actor {
            name: "Speaker".to_string(),
            id: 3,
            tracks: vec![line(1.0, 2.0, "One"), line(1.5, 3.0, "Two")],
            ..Default::default()
        };
        let cut = Cutscene {
            duration: 4.0,
            actors: vec![speaker],
            ..Default::default()
        };
        world.start_cutscene("subtitles", ObjectId::INVALID, cut.clone());
        let mut hidden = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("playing");
        assert!(hidden.advance(&mut world, 1.6));
        assert_eq!(
            hidden.subtitle(),
            Some("Two"),
            "level 0 hides a voiced line only; these have no voice"
        );
        hidden.skip(&mut world);

        world.start_cutscene("subtitles", ObjectId::INVALID, cut);
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 1, None).expect("playing");
        assert!(play.advance(&mut world, 0.5));
        assert_eq!(play.subtitle(), None, "no line yet at 0.5 s");
        assert!(play.advance(&mut world, 0.7));
        assert_eq!(
            play.subtitle(),
            Some("One"),
            "at 1.2 s the first line is on"
        );
        assert!(play.advance(&mut world, 0.5));
        assert_eq!(
            play.subtitle(),
            Some("Two"),
            "at 1.7 s the later start is on"
        );
        assert!(play.advance(&mut world, 1.5));
        assert_eq!(play.subtitle(), None, "both have stopped by 3.2 s");
        assert!(!play.advance(&mut world, 1.0), "the cutscene ends at 4 s");
    }

    /// A line cut's stage stands on its two speakers: the cut jumps PLAYER to the place `actor1` and OWNER (the talk's
    /// NPC) to `actor2` (53450.cut), so the stage camera is carried by the turn that points the way between the two
    /// places along the way between the speakers.
    #[test]
    fn a_line_cuts_stage_camera_stands_on_the_two_speakers() {
        use dragonage::cutscene::{Stage, StageCamera, StagePlace};
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let npc = world.create_fake_pc();
        world.object_mut(hero).expect("the hero").position = [10.0, 20.0, 0.0];
        world.object_mut(npc).expect("the npc").position = [10.0, 22.0, 0.0];
        let jump = |place: &str| {
            track(
                Action::JumpToPlace {
                    place: place.to_string(),
                    look_at: String::new(),
                },
                0.0,
                UNBOUNDED,
                Vec::new(),
            )
        };
        let actor = |name: &str, id: i64, tracks: Vec<Track>| Actor {
            name: name.to_string(),
            id,
            tracks,
            origin_ori: [0.0, 0.0, 0.0, 1.0],
            ..Default::default()
        };
        let cut = Cutscene {
            duration: 3.0,
            actors: vec![
                actor(
                    "MASTER",
                    1,
                    vec![track(
                        Action::ActiveCamera { actor_id: 4 },
                        0.0,
                        UNBOUNDED,
                        Vec::new(),
                    )],
                ),
                actor("PLAYER", 2, vec![jump("actor1")]),
                actor("OWNER", 3, vec![jump("actor2")]),
                actor(
                    "Primary Camera",
                    4,
                    vec![track(
                        Action::JumpToCamera {
                            camera: "cam".to_string(),
                            default_camera: false,
                            henchman_camera: false,
                        },
                        0.0,
                        UNBOUNDED,
                        Vec::new(),
                    )],
                ),
            ],
            ..Default::default()
        };
        // The stage's two speakers face each other along X (heading 180 degrees); the camera is 2 m south of actor1
        let place = |name: &str, x: f32| StagePlace {
            name: name.to_string(),
            position: [x, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
            ..Default::default()
        };
        let stage = Stage {
            places: vec![place("actor1", 0.6), place("actor2", -0.45)],
            cameras: vec![StageCamera {
                name: "cam".to_string(),
                fov: 40.0,
                position: [0.6, -2.0, 1.5],
                orientation: [0.0, 0.0, 0.0, 1.0],
                ..Default::default()
            }],
        };
        world.start_cutscene_with("line", npc, cut, false);
        let mut play =
            CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("the line's cut plays");
        assert_eq!(
            play.objects[2],
            Some(npc),
            "OWNER is the talk's NPC in a line cut"
        );
        assert_eq!(play.objects[1], Some(hero), "PLAYER is the hero");
        play.stage = Some(stage);
        assert!(play.advance(&mut world, 0.5));
        let mut camera = Camera::top_down(Vec3::ZERO, 0.0, 10.0, 10.0);
        play.camera(&mut camera, (1280, 800));
        // The speakers are 2 m apart along +Y (heading 90), the stage's along -X (heading 180): a turn of -90 degrees
        // takes the stage's south (the camera's side) to the west of the hero
        let eye = camera.eye;
        assert!(
            (eye - Vec3::new(8.0, 20.0, 1.5)).length() < 1e-3,
            "eye {eye:?}"
        );
        // The stage camera looks along +Y (heading 90 degrees); the turn takes it to heading 0, along +X, at the hero
        assert!(
            camera.yaw.to_degrees().abs() < 1e-3,
            "yaw {}",
            camera.yaw.to_degrees()
        );
    }

    #[test]
    fn at_level_0_only_a_line_with_a_voice_loses_its_subtitle() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let line = |start, stop, text: &str, vobank: &str| Track {
            raw_type: 23,
            action: Action::SpokenLine(SpokenLine {
                text: TalkText {
                    strref: 7,
                    text: text.to_string(),
                },
                vobank: vobank.to_string(),
                ..Default::default()
            }),
            start,
            stop,
            category: 0,
            curves: Vec::new(),
        };
        let speaker = Actor {
            name: "Speaker".to_string(),
            id: 3,
            tracks: vec![
                line(1.0, 2.0, "Voiced", "bank"),
                line(3.0, 4.0, "Silent", ""),
            ],
            ..Default::default()
        };
        let cut = Cutscene {
            duration: 5.0,
            actors: vec![speaker],
            ..Default::default()
        };
        // (level, subtitle at 1.5 s, subtitle at 3.5 s)
        for (level, voiced, silent) in [
            (0, None, Some("Silent")),
            (1, Some("Voiced"), Some("Silent")),
            (2, Some("Voiced"), Some("Silent")),
        ] {
            world.start_cutscene("subtitles", ObjectId::INVALID, cut.clone());
            let mut play = CutscenePlay::begin(&mut world, &rm, &[], level, None).expect("playing");
            assert!(play.advance(&mut world, 1.5));
            assert_eq!(play.subtitle(), voiced, "level {level}, voiced line");
            assert!(play.advance(&mut world, 2.0));
            assert_eq!(play.subtitle(), silent, "level {level}, line with no voice");
            play.skip(&mut world);
        }
    }

    #[test]
    fn skip_ends_the_cutscene_at_once() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let hero = world.create_fake_pc();
        let mut cut = synthetic();
        cut.actors[0].tracks.push(track(
            Action::ChangeVisibility { visible: false }, 0.0, 4.0, Vec::new()
        ));
        world.start_cutscene("hide", hero, cut);
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).unwrap();
        play.objects[0] = Some(hero);
        assert!(play.advance(&mut world, 0.5));
        assert!(world.is_cutscene_hidden(hero));
        play.skip(&mut world);
        assert!(world.game().cutscene.is_none());
        assert!(!world.is_cutscene_hidden(hero));
    }

    #[test]
    fn escape_jumps_to_the_skip_marker_ahead_and_then_ends_the_cutscene() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let mut cut = synthetic();
        let marker = Action::Other {
            raw: 47,
            class: "SkipMarker",
        };
        cut.actors[0]
            .tracks
            .push(track(marker, 3.0, 3.0, Vec::new()));
        world.start_cutscene("marker", ObjectId::INVALID, cut);
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("plays");
        assert!(play.advance(&mut world, 0.5));
        assert!(play.skip_to_marker(&mut world), "a marker is ahead");
        assert_eq!(play.time, 3.0);
        assert_eq!(world.game().cutscene.as_ref().map(|c| c.time), Some(3.0));
        assert!(!play.skip_to_marker(&mut world), "none is left");
    }

    /// Pass 798: Escape to a skip marker runs the tracks on the way that set state (the gore level here) and plays none of
    /// the stretch's sounds; a normal run of the clock over the same stretch queues the sound.
    #[test]
    fn escape_to_a_skip_marker_applies_state_tracks_and_plays_no_sound() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let run = |skip: bool| {
            let mut world = World::new(rm.clone());
            let mut cut = synthetic();
            cut.actors.push(Actor {
                name: "Victim".to_string(),
                id: 9,
                origin_ori: [0.0, 0.0, 0.0, 1.0],
                tracks: vec![
                    track(Action::SetGore { amount: 0.8 }, 1.0, 1.0, Vec::new()),
                    track(
                        Action::Sound {
                            name: "gore_splat".to_string(),
                        },
                        2.0,
                        2.0,
                        Vec::new(),
                    ),
                    track(
                        Action::Other {
                            raw: 47,
                            class: "SkipMarker",
                        },
                        3.0,
                        3.0,
                        Vec::new(),
                    ),
                ],
                ..Default::default()
            });
            world.start_cutscene("gore", ObjectId::INVALID, cut);
            let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("plays");
            let victim = world.create_fake_pc();
            play.objects[1] = Some(victim);
            world.take_sound_requests();
            if skip {
                assert!(play.skip_to_marker(&mut world));
                assert_eq!(play.time, 3.0);
            } else {
                assert!(play.advance(&mut world, 3.0));
            }
            let sounds = world
                .take_sound_requests()
                .iter()
                .filter(
                    |r| matches!(r, SoundRequest::PlayAs { sound, .. } if sound == "gore_splat"),
                )
                .count();
            (world.gored_creatures(), sounds, victim)
        };
        let (gored, sounds, victim) = run(true);
        assert_eq!(
            gored,
            vec![(victim, 0.8)],
            "the gore track on the way applied"
        );
        assert_eq!(sounds, 0, "the skipped stretch is silent");
        let (gored, sounds, victim) = run(false);
        assert_eq!(gored, vec![(victim, 0.8)]);
        assert_eq!(sounds, 1, "a run of the clock plays the sound");
    }

    #[test]
    fn a_link_hangs_from_the_targets_bone_in_the_world() {
        let node = |name: &str, parent, bone, position| render::anim_dragonage::SkeletonNode {
                name: name.to_string(),
                parent,
                bone,
                crust_part: None,
                bind: render::anim_dragonage::Transform { translation: position, ..Default::default() },
            };
        let identity = glam::Mat4::IDENTITY.to_cols_array();
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![
                node("Root", None, Some(0), [0.0; 3]),
                node("RightWrist", Some(0), Some(1), [0.0; 3]),
                node("Prop01", Some(1), None, [0.5, 0.0, 0.0]),
            ],
            bone_nodes: vec![0, 1],
            inverse_bind: vec![identity, identity],
        };
        let turn = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let hand = Mat4::from_rotation_translation(turn, Vec3::Z).to_cols_array();
        let prop = link_node_frame(&skeleton, &[identity, hand], &LinkNode::Named("prop01".into()))
            .expect("the prop node is posed by the wrist");
        assert!(prop.transform_point3(Vec3::ZERO).abs_diff_eq(Vec3::new(0.0, 0.5, 1.0), 1e-5));
        assert!(prop.transform_vector3(Vec3::X).abs_diff_eq(Vec3::Y, 1e-5));
        assert!(link_node_frame(&skeleton, &[identity, hand], &LinkNode::Named("Prop02".into())).is_none());
    }

    #[test]
    fn a_same_socket_link_handoff_keeps_the_attachment_but_releases_still_detach() {
        let link = |start, stop, target_id, node_id, use_offset| Track {
            raw_type: RAW_LINK_TO_ACTOR,
            ..track(
                Action::LinkToActor {
                    target_id,
                    node_id,
                    target_is_crust: false,
                    use_offset,
                },
                start,
                stop,
                Vec::new(),
            )
        };
        let mut tracks = vec![
            link(0.0, 2.0, 1, 14, false),
            link(2.03, 4.0, 1, 14, true),
        ];
        assert_eq!(link_track(&tracks, 2.016, 30), tracks.first());
        assert_eq!(link_track(&tracks, 2.03, 30), tracks.last());
        assert!(link_track(&tracks, 4.0, 30).is_none(), "detaching at the end releases the prop");

        tracks[1] = link(2.03, 4.0, 2, 8, true);
        assert!(link_track(&tracks, 2.016, 30).is_none(), "a handoff to a new socket leaves the flight intact");
        tracks[1] = link(2.25, 4.0, 1, 14, true);
        assert!(link_track(&tracks, 2.10, 30).is_none(), "extended gaps leave the prop free");
    }

    #[test]
    fn a_bow_string_uses_the_aligned_arrow_and_hides_with_its_owner() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let mut actor = Actor::default();
        actor.tracks.push(track(
            Action::ChangeVisibility { visible: false },
            2.0,
            2.0,
            Vec::new(),
        ));
        world.start_cutscene(
            "nock",
            ObjectId::INVALID,
            Cutscene {
                duration: 4.0,
                actors: vec![
                    actor,
                    Actor { model: "w_lbw_lb01a_0".into(), ..Default::default() },
                    Actor { model: "plc_arrow_01".into(), ..Default::default() },
                    Actor { model: "plc_arrow_01".into(), ..Default::default() },
                ],
                ..Default::default()
            },
        );
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).unwrap();
        for (actor, node, point) in [(1, "Prop02", Vec3::ZERO), (2, "Prop01", Vec3::X), (3, "Prop02", Vec3::Y)] {
            play.links.push(ActorLink {
                actor,
                target: 0,
                offset: Mat4::IDENTITY,
                node: LinkNode::Named(node.into()),
            });
            play.link_points.borrow_mut().insert(actor, Mat4::from_translation(point));
        }
        play.time = 1.0;
        assert_eq!(play.prop_bow_nock(1, |point| point == Vec3::Y), Some(Vec3::Y));
        assert_eq!(play.prop_bow_nock(1, |_| false), None);
        assert!(play.model_actor_visible(1));
        assert!(play.model_actor_visible(3));

        play.time = 2.0;
        assert_eq!(play.prop_bow_nock(1, |_| true), None);
        assert!(!play.model_actor_visible(1));
        assert!(!play.model_actor_visible(3));
    }

    #[test]
    fn wetness_uses_nonanimated_rain_at_its_cutscene_position_and_lifetime() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let rain = Actor {
            origin_ori: Quat::IDENTITY.to_array(),
            model: "fxe_rain_heavy_p".into(),
            model_scale: 1.4,
            tracks: vec![
                track(Action::MoveSpline, 0.0, UNBOUNDED, vec![held(1.0), held(2.0), held(3.0)]),
                track(Action::MoveSpline, 1.0, UNBOUNDED, vec![held(3.0), held(2.0), held(3.0)]),
                track(Action::ChangeVisibility { visible: false }, 2.0, UNBOUNDED, Vec::new()),
            ],
            ..Default::default()
        };
        world.start_cutscene("rain", ObjectId::INVALID, Cutscene {
            duration: 5.0,
            actors: vec![rain],
            ..Default::default()
        });
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).unwrap();
        let was_enabled = viewer::wetness::enabled();
        viewer::wetness::set_enabled(true);
        let sample = |play: &CutscenePlay| {
            play.model_cues()
                .into_iter()
                .map(|cue| (cue.position, cue.track, cue.remaining, cue.scale))
                .collect::<Vec<_>>()
        };
        play.time = 0.5;
        let early = sample(&play);
        play.time = 1.5;
        let moved = sample(&play);
        play.time = 2.0;
        let hidden = sample(&play);
        viewer::wetness::set_enabled(was_enabled);
        assert_eq!(early.len(), 1);
        assert_eq!(moved.len(), 1);
        assert!(hidden.is_empty());
        assert_eq!(early[0].0, [1.0, 2.0, 3.0]);
        assert_eq!(moved[0], ([3.0, 2.0, 3.0], None, Some(3.5), 1.4));
    }

    #[test]
    fn a_static_linked_prop_uses_its_local_curves_and_visibility() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let rotation = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let move_curves = vec![held(0.1), held(-0.5), held(0.2)];
        let angles = vec![held(30.0), held(10.0), held(5.0)];
        let prop = Actor {
            origin_pos: [-200.0, -400.0, -500.0],
            origin_ori: rotation.to_array(),
            model: "plc_arrow_01".into(),
            model_scale: 0.8,
            tracks: vec![
                track(Action::MoveSpline, 0.0, UNBOUNDED, move_curves),
                track(Action::Rotate, 0.0, UNBOUNDED, angles),
                Track {
                    raw_type: RAW_LINK_TO_ACTOR,
                    ..track(Action::LinkToActor {
                        target_id: 1,
                        node_id: 14,
                        target_is_crust: false,
                        use_offset: true,
                    }, 0.0, 10.0, Vec::new())
                },
                track(Action::ChangeVisibility { visible: false }, 2.0, 2.0, Vec::new()),
            ],
            ..Default::default()
        };
        let offset = link_offset(&prop, 1.0);
        let (_, turn, local) = offset.to_scale_rotation_translation();
        assert!(local.abs_diff_eq(Vec3::new(0.1, -0.5, 0.2), 1e-4));
        assert!(turn.abs_diff_eq(euler_rotation(Vec3::new(30.0, 10.0, 5.0)), 1e-5));
        world.start_cutscene("link", ObjectId::INVALID, Cutscene {
            duration: 10.0,
            actors: vec![prop],
            ..Default::default()
        });
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("plays");
        play.time = 1.0;
        assert!(play.model_cues().is_empty(), "the prop is hidden until its link resolves");
        let placement = Mat4::from_translation(Vec3::new(30.0, 40.0, 3.0)) * offset;
        play.link_points.borrow_mut().insert(0, placement);
        let cues = play.model_cues();
        let [cue] = cues.as_slice() else { panic!("expected one model cue") };
        assert_eq!(cue.animation, None);
        assert_eq!(cue.scale, 0.8);
        assert!(Vec3::from(cue.position).abs_diff_eq(placement.w_axis.truncate(), 1e-5));
        play.time = 2.0;
        assert!(play.model_cues().is_empty(), "the visibility key hides the prop");
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dalish_reply_holds_both_archers_drawn_with_linked_arrows() {
        let install = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&install).unwrap();
        let rm = Arc::new(rm);
        let mut world = World::new(rm.clone());
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let tamlen = world.create_fake_pc();
        assert!(world.start_line_cutscene_resref("51671_intro_2_2", tamlen, None));
        let mut playback =
            CutscenePlay::begin(&mut world, &rm, &[(hero, vec![0]), (tamlen, vec![1])], 0, None)
                .expect("the authored reply cut");
        for actor in [hero, tamlen] {
            assert_eq!(playback.actor_weapons(actor), Some([true, true]));
        }
        assert!(playback.advance(&mut world, playback.cut.duration - 0.01));
        assert!(playback.has_camera());
        // The renderer computes these attachments from the current actor palette.
        // Mark the resolved hand frames so this test can exercise the held cues without a GPU.
        for (target, point) in [(hero, Vec3::X), (tamlen, Vec3::Y)] {
            let link = playback
                .links
                .iter()
                .find(|link| {
                    playback.objects[link.target] == Some(target)
                        && playback.cut.actors[link.actor]
                            .model
                            .to_ascii_lowercase()
                            .starts_with("plc_arrow_")
                })
                .expect("an authored arrow on each archer");
            playback
                .link_points
                .borrow_mut()
                .insert(link.actor, Mat4::from_translation(point));
        }
        assert!(!playback.advance(&mut world, 0.02));
        assert!(world.game().cutscene.is_none());
        for (actor, point) in [(hero, Vec3::X), (tamlen, Vec3::Y)] {
            assert_eq!(world.cutscene_weapons(actor), None);
            assert_eq!(playback.actor_weapons(actor), Some([true, true]));
            assert_eq!(playback.equipped_bow_nock(actor, |_| true), Some(point));
        }
        assert_eq!(
            playback.model_cues().iter().filter(|cue| cue.track.is_none()).count(),
            2
        );
    }

    #[test]
    fn a_fog_track_sets_the_fog_from_its_start_until_the_cutscene_ends() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let mut cut = synthetic();
        let fog = Fog {
            colour: [0.5, 0.25, 0.0],
            intensity: 0.02,
            cap: 0.8,
        };
        cut.actors[0]
            .tracks
            .push(track(Action::SetFog(fog), 1.0, 1.0, Vec::new()));
        world.start_cutscene("fog", ObjectId::INVALID, cut);
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("playing");
        assert!(play.advance(&mut world, 0.5));
        assert_eq!(play.fog(), None, "the fog track starts at 1 s");
        assert!(play.advance(&mut world, 1.0));
        assert_eq!(
            play.fog(),
            Some((Vec3::new(0.5, 0.25, 0.0), 0.02, 0.8)),
            "the fog is on at 1.5 s"
        );
        assert!(!play.advance(&mut world, 3.0), "the cutscene ends at 4 s");
    }

    #[test]
    fn a_face_plays_from_its_track_start_for_the_length_of_its_animation() {
        assert_eq!(face_time(2.0, 1.5, 1.0), None, "before the track");
        assert_eq!(face_time(2.0, 2.0, 1.0), Some(0.0));
        assert_eq!(face_time(2.0, 2.5, 1.0), Some(0.5));
        assert_eq!(face_time(2.0, 3.0, 1.0), Some(1.0), "the last instant");
        assert_eq!(face_time(2.0, 3.5, 1.0), None, "after the animation");
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn named_dialogue_cuts_animate_each_statement_when_it_speaks() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let rm = Arc::new(rm);
        let (mut audio, _rx) =
            crate::audio::AppAudio::offline(rm.clone(), Arc::new(names), Default::default());
        let ty = aurora::filetype::from_extension("cut").unwrap();
        let camera = Camera::top_down(Vec3::ZERO, 0.0, 10.0, 10.0);
        for (resref, bank, delay, line) in [
            ("166224_poem", "bed200cr_paivel", 12.75, 52895),
            ("39500_rotatearound", "bdc210_beraht", 15.73, 39504),
        ] {
            let mut world = World::new(rm.clone());
            let hero = world.create_fake_pc();
            world.enter_module(hero);
            let npc = world.create_fake_pc();
            let cut = Cutscene::parse(&rm.get(resref, ty).unwrap()).unwrap();
            assert!(cut.voices_line(bank, line));
            let owner_index = cut.actors.iter().position(|actor| actor.name == "OWNER").unwrap();
            world.start_cutscene_with(resref, npc, cut, false);
            let mut play = CutscenePlay::begin(&mut world, &rm, &[(npc, vec![7])], 0, None).unwrap();
            assert!(play.advance(&mut world, delay - 0.05));
            let before = world.take_sound_requests();
            assert!(!before.iter().any(|r| matches!(r, SoundRequest::LineVoice { str_ref, .. } if *str_ref == line)));
            assert!(play.advance(&mut world, 0.1));
            let requests = world.take_sound_requests();
            assert!(requests.iter().any(|r| matches!(r, SoundRequest::LineVoice { source, str_ref, .. } if *source == npc && *str_ref == line)));
            audio.update_frame(requests, &world, &camera, 0.1);
            assert!(audio.line_voice_playing(), "{resref} has a playable voice for {line}");
            let mut samples = Vec::new();
            for _ in 0..21 {
                world.tick_simulation(0.05);
                assert!(play.advance(&mut world, 0.05));
                assert_eq!(world.speaking_line(npc).map(|face| face.str_ref), Some(line));
                let (face, deltas) = play.posed_faces[owner_index].as_ref().unwrap();
                let jaw = deltas.iter().find(|d| face.bones[d.bone].model_name().eq_ignore_ascii_case("jawBone")).unwrap();
                samples.push(jaw.rotation[1]);
            }
            let range = samples.iter().copied().fold(f32::NEG_INFINITY, f32::max)
                - samples.iter().copied().fold(f32::INFINITY, f32::min);
            assert!(range > 0.01, "{resref} lip sync is stationary during {line}: {samples:?}");
            audio.skip_line_voice();
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn latest_valid_face_start_takes_over_the_actors_player() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let rm = Arc::new(aurora::dao::index_dao(std::path::Path::new(&dir)).unwrap());
        let ty = aurora::filetype::from_extension("cut").unwrap();
        for (resref, role, speech_start, statement, has_speech_face) in [
            ("73256_shade_angry", "OWNER", 0.16, 73256, true),
            ("bdn200cs_treachery_revealed", "bdn120cr_kingendrin", 34.0, 149393, true),
            ("364267_leliana_sings", "OWNER", 0.61, 364267, false),
        ] {
            let mut world = World::new(rm.clone());
            let hero = world.create_fake_pc();
            world.enter_module(hero);
            let npc = world.create_fake_pc();
            world.object_mut(npc).unwrap().tag = role.to_owned();
            let cut = Cutscene::parse(&rm.get(resref, ty).unwrap()).unwrap();
            let index = cut.actors.iter().position(|actor| actor.name == role).unwrap();
            world.start_cutscene_with(resref, npc, cut, role != "OWNER");
            let mut play = CutscenePlay::begin(&mut world, &rm, &[(npc, vec![7])], 0, None).unwrap();
            assert!(play.advance(&mut world, speech_start - 0.05));
            assert!(play.expressions.contains_key(&npc), "{resref} starts with an expression");
            assert!(play.advance(&mut world, 0.1));
            assert_eq!(play.expressions.contains_key(&npc), !has_speech_face, "{resref}");
            if has_speech_face {
                let mut samples = Vec::new();
                for _ in 0..20 {
                    world.tick_simulation(0.05);
                    assert!(play.advance(&mut world, 0.05));
                    assert_eq!(world.speaking_line(npc).map(|face| face.str_ref), Some(statement));
                    let (face, deltas) = play.posed_faces[index].as_ref().unwrap();
                    let jaw = deltas.iter().find(|d| face.bones[d.bone].model_name().eq_ignore_ascii_case("jawBone")).unwrap();
                    samples.push(jaw.rotation[1]);
                }
                assert!(samples.windows(2).any(|pair| (pair[0] - pair[1]).abs() > 0.005));
                assert!(!play.expressions.contains_key(&npc));
            } else {
                assert!(play.posed_faces[index].is_some(), "{resref} retains its song's face");
                assert!(world.speaking_line(npc).is_none());
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_face_only_track_drives_the_cutscene_pose() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let rm = Arc::new(aurora::dao::index_dao(std::path::Path::new(&dir)).unwrap());
        let mut world = World::new(Arc::clone(&rm));
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let actor = Actor {
            name: "PLAYER".to_string(),
            tracks: vec![Track {
                raw_type: 44,
                ..track(
                    Action::AnimateFace {
                        text: dragonage::plot::TalkText { strref: 370280, text: String::new() },
                        fa_head_move: 0,
                    },
                    0.0,
                    10.0,
                    Vec::new(),
                )
            }],
            ..Default::default()
        };
        let cut = Cutscene { duration: 10.0, actors: vec![actor], ..Default::default() };
        world.start_cutscene_with("face only", hero, cut, true);
        let mut play = CutscenePlay::begin(&mut world, &rm, &[(hero, vec![7])], 0, None).unwrap();
        assert!(play.advance(&mut world, 0.5));
        assert!(play.posed_faces[0].is_some());
        assert!(play.driven_poses().contains(&7));
        assert!(play.anims[0].1.is_empty(), "idle is the face track's body pose");
    }

    #[test]
    fn a_movie_that_does_not_open_does_not_hold_the_cutscene() {
        // The test's resource manager has no movies, so the movie cannot open and the cutscene goes on.
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let mut cut = synthetic();
        let movie = Action::PlayMovie {
            name: "no_such_movie".to_string(),
        };
        cut.actors[0]
            .tracks
            .push(track(movie, 1.0, 1.0, Vec::new()));
        world.start_cutscene("movie", ObjectId::INVALID, cut);
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("playing");
        assert!(play.advance(&mut world, 1.5), "the movie starts at 1 s");
        assert!(play.movie.is_some(), "the movie is queued");
        assert!(play.advance(&mut world, 0.25));
        assert!(
            play.movie.is_none(),
            "the movie that cannot open is dropped"
        );
        assert!(
            play.time > 1.7,
            "the cutscene's clock runs on, at {}",
            play.time
        );
        assert!(!play.end_movie(), "no movie plays");
    }

    #[test]
    fn a_finished_movie_resumes_at_its_end_on_the_cutscene_clock() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        world.start_cutscene("movie", ObjectId::INVALID, synthetic());
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("playing");
        assert!(play.advance(&mut world, 0.5));
        play.movie = Some(Playlist::new(rm.clone(), &[], None));
        play.movie_end = Some(2.0);
        assert!(play.advance(&mut world, 0.25));
        assert_eq!(play.time, 2.25);
    }

    /// A `da_bloom` track sets the bloom from its start: its curve or value over the effect file's defaults.
    #[test]
    fn a_bloom_track_sets_the_bloom_while_it_is_on() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let mut cut = synthetic();
        let param = |name: &str, value: f32, curve_index: i64| EffectParam {
            name: name.to_string(),
            value,
            curve_index,
            vector_index: -1,
        };
        let bloom = Action::FrameBufferEffect {
            effect: BLOOM_EFFECT.to_string(),
            params: vec![param("GlowIntensity", 0.0, 0), param("Brightness", 0.9, -1)],
        };
        cut.actors[0]
            .tracks
            .push(track(bloom, 1.0, 3.0, vec![held(0.75)]));
        world.start_cutscene("bloom", ObjectId::INVALID, cut);
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("playing");
        assert!(play.advance(&mut world, 0.5));
        assert_eq!(play.bloom(), None, "the track starts at 1 s");
        assert!(play.advance(&mut world, 1.0));
        let on = play.bloom().expect("on at 1.5 s");
        assert_eq!((on.glow_intensity, on.brightness), (0.75, 0.9));
        assert_eq!(on.contrast, viewer::bloom::BloomParams::default().contrast);
        assert!(play.advance(&mut world, 2.0));
        assert_eq!(play.bloom(), None, "off at 3.5 s");
    }

    /// A `da_hsvmatrix` track gives the colour matrix while it is on, its parameters over the effect file's defaults.
    #[test]
    fn a_hsv_matrix_track_sets_the_colour_matrix_while_it_is_on() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let mut cut = synthetic();
        let param = EffectParam {
            name: "Saturation".to_string(),
            value: 0.0,
            curve_index: -1,
            vector_index: -1,
        };
        let effect = Action::FrameBufferEffect {
            effect: HSV_EFFECT.to_string(),
            params: vec![param],
        };
        cut.actors[0].tracks.push(track(effect, 1.0, 3.0, vec![]));
        world.start_cutscene("hsv", ObjectId::INVALID, cut);
        let mut play = CutscenePlay::begin(&mut world, &rm, &[], 0, None).expect("playing");
        assert!(play.advance(&mut world, 0.5));
        assert_eq!(play.colour_matrix(), None, "the track starts at 1 s");
        assert!(play.advance(&mut world, 1.0));
        let on = play.colour_matrix().expect("on at 1.5 s");
        assert_eq!(on, viewer::gamma::hsl_matrix(0.0, 0.0, 1.0, 1.0));
        assert!(play.advance(&mut world, 2.0));
        assert_eq!(play.colour_matrix(), None, "off at 3.5 s");
    }
}
