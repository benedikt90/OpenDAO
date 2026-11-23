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
//!   pitch and curve 2 its roll (not drawn). Its field of view (13) is in degrees. A jump to a
//!   stage camera (24) takes that camera's place and orientation (also +Y forward) instead.
//! - A move (17) sets an actor's position from its curves: rotated by the actor's origin orientation
//!   and offset by its origin (verified 0x7d32f0, and against every actor's stored `FinalPos`). A
//!   rotate (18) sets its heading from the same Euler angles, after the origin orientation. A jump to a place (25) sets
//!   the actor to the stage place.
//! - Snap to the walkmesh (38) and auto-adjust height (43) put the actor on the floor under it, the
//!   nearest upward surface of the area's collision (apply unverified). Orientation follows the
//!   curve (39) faces the move's velocity (apply unverified).
//! - A shake (20) moves the camera's eye while it runs, when its actor is the active camera (verified
//!   0x7d0ed0: the amplitudes are the curves; the noise shape is a guess, see [`shake_offset`]).
//! - Lights (33 to 35) change the scene's point lights within [`LIGHT_REACH`] of the actor: radius, and
//!   colour times intensity (verified the curves' targets; the mapping to the point lights is a guess).
//! - Head tracking (28) turns the head of an actor whose animation plays toward its target's object
//!   (first version: the head bone's subtree is turned about the head's joint, up to [`MAX_HEAD_TURN`];
//!   the speed and the realign flags are not used, see [`aim_head`]; the target is turned into the looker's model space,
//!   the space of its palettes).
//! - A link to an actor (27) places the actor at its target's node while the track is on: the bone `link_bone` names
//!   (the crust hook's bone, from the target's palettes of the last pose; `0x7d3cf0` attaches the model to the node, the
//!   mapping of node ids to bones is GUESSED, the offset is not used). With no bone it takes the target's origin.
//! - Blood and gore (45) set the creature's gore level, as SetCreatureGoreLevel does (pass 798: drawn as a dark red decal over the body, `vfx_play::gore_material`, GUESSED look).
//! - Fog (46) sets the area's fog from the track's start until the cutscene ends (first version: colour,
//!   density and cap as `AtmoData` has them; the track's zenith value is not used, see [`CutscenePlay::fog`]).
//! - A face animation (44) plays the FaceFX animation of the talk line it names on the actor's face bones,
//!   from the track's start for the length of the animation (first version: added to the actor's pose by
//!   [`face_palette_into`], as a speaker's is; the head move is not used, and only an actor whose animation
//!   plays has its face shown; see [`CutscenePlay::posed_faces`]).
//! - A movie (42) pauses the cutscene while the Bink movie it names plays, drawn over the scene by the play
//!   code ([`CutscenePlay::movie`]). Escape ends it (see [`CutscenePlay::end_movie`]); with `--skip-videos` it is
//!   logged and the cutscene goes on.
//! - The skip marker (47) does nothing while the cutscene plays (verified: its apply `0x738c90` is a bare return);
//!   Escape runs the clock to the next one before it ends the cutscene ([`CutscenePlay::skip_to_marker`], GUESSED); the
//!   state tracks on the way (places, weapons, visibility, gore) apply, the sounds, voices and movies do not (pass 798).
//! - An animation (4) plays its clip on the actor's models from the track's start, at its speed.
//!   The weight curve (curve 0 over 100, verified `0x7db400`) cross-fades it with the animation before it while it is
//!   below 1 (a per-bone lerp of the two palettes, GUESSED); the blend tree is not used. An actor's own idle is kept otherwise.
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
use dragonage::facefx::{AnimSet, BoneDelta};
use dragonage::facing;
use dragonage::game_state::{PlayKind, SoundRequest};
use dragonage::physics::Hit;
use dragonage::spawn::Placement;
use dragonage::world::World;
use glam::{Quat, Vec3};
use media::mixer::Commands;
use nwscript::ObjectId;
use render::anim_dragonage::{skin_palette_planned, AnimData, Mat4 as Bone, Skeleton, SkinPlan};
use viewer::camera::Camera;
use viewer::scene::{PointLightSource, Scene};
use viewer::window::Live;

use crate::face::{face_palette_into, FaceDriver};
use crate::video::Playlist;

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
    fov: f32,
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
    /// Seconds into the cutscene.
    time: f32,
    shot: Option<Shot>,
    /// The objects a show-and-hide track (type 32) has hidden: shown again when the cutscene ends.
    hidden: Vec<ObjectId>,
    /// The creatures a draw-weapon track armed, holstered again when the cutscene ends.
    armed: Vec<ObjectId>,
    /// The animations playing this frame: the actor's index, its clip, and the time in the clip.
    anims: Vec<(usize, Arc<AnimData>, f32)>,
    /// The sampling plan of each clip on each skeleton it poses, by the addresses of the two, with
    /// the skeleton's node count to check the plan still fits (see `pose`). Built once: a plan
    /// looks up each node's track, which the uncached sampling did by name for every node of every
    /// pose every frame.
    plans: RefCell<HashMap<(usize, usize), (usize, SkinPlan)>>,
    /// Scratch space of the sampling, kept between frames.
    scratch: RefCell<Vec<Bone>>,
    /// The screen fade this frame, as a colour with alpha, if one has been set.
    fade: Option<[f32; 4]>,
    clips: HashMap<String, Option<Arc<AnimData>>>,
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
    /// Per actor with two animations running: the older clip, its time, and the weight of the newer one (the blend).
    under: HashMap<usize, (Arc<AnimData>, f32, f32)>,
    /// Per actor this frame: where its head track looks, the target's head in the looker's model space (the space of
    /// its palettes), if one is on.
    aims: Vec<Option<Vec3>>,
    /// Per actor after this frame's tracks: its place in the world, a position and an orientation (the model's transform).
    places: Vec<Option<(Vec3, Quat)>>,
    /// The link tracks (27) on this frame: the linked actor, its target actor and the bone of the target they hang from.
    links: Vec<(usize, usize, &'static str)>,
    /// Per linked actor: the world place of its link's bone, from the target's palette of the last pose (see `pose`).
    link_points: RefCell<HashMap<usize, Vec3>>,
    /// The cutscene time of the last shot logged (see [`CutscenePlay::log_shot`]).
    logged: f32,
    /// The movie a movie track (42) started, while it plays: the cutscene waits for it to end.
    movie: Option<Playlist>,
    /// The audio the movies play through, if the play has any.
    audio: Option<Commands>,
    /// Plays the face tracks' bone deltas (the FaceFX actors are cached in it), and the face animation
    /// sets they read, by talk string ref (`None` for a line with no `.fxe`).
    faces: FaceDriver,
    face_sets: HashMap<u32, Option<Arc<AnimSet>>>,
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
        // The cutscene moves the actors, so the commands they were given before it started stop. The
        // ones its script gave after LoadCutscene stay (the party's jump in the third door's trigger).
        for id in objects.iter().flatten() {
            world.clear_commands_queued_before(*id, &queued);
        }
        world.hold_commands_for_cutscene(objects.iter().flatten().copied().collect());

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

        Some(CutscenePlay {
            rm: rm.clone(),
            cut,
            stage,
            moves_actors,
            fixed_stage,
            world_line,
            started_by,
            hidden: Vec::new(),
            skipping: false,
            armed: Vec::new(),
            objects,
            actor_placements,
            owned: Vec::new(),
            poses,
            time: 0.0,
            shot: None,
            anims: Vec::new(),
            plans: RefCell::new(HashMap::default()),
            scratch: RefCell::new(Vec::new()),
            fade: None,
            clips: HashMap::default(),
            fader: None,
            subtitles,
            subtitle: None,
            dof: None,
            bloom: None,
            colour: None,
            motion_blur: None,
            lights: Vec::new(),
            under: HashMap::default(),
            aims: Vec::new(),
            places: Vec::new(),
            links: Vec::new(),
            link_points: RefCell::new(HashMap::default()),
            logged: -1.0,
            movie: None,
            audio,
            faces: FaceDriver::default(),
            face_sets: HashMap::default(),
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
                for id in self.hidden.drain(..) {
                    world.set_cutscene_hidden(id, false);
                }
                for id in self.armed.drain(..) {
                    world.set_cutscene_armed(id, false);
                }
                self.restore_actor_placements(world);
                self.release(world);
                return false;
            }
        }
        // A movie the cutscene started holds its clock until the movie is over, or skipped
        if let Some(movie) = self.movie.as_mut() {
            movie.update(dt);
            if movie.is_active() {
                return true;
            }
            self.movie = None;
        }
        let from = self.time;
        let end = world.advance_cutscene(dt);
        // A cutscene that ends takes its playback with it, so its last events are all due.
        let to = match world.game().cutscene.as_ref() {
            Some(playback) => playback.time,
            None => f32::INFINITY,
        };
        let cut = Rc::clone(&self.cut);
        for event in cut.events_at(from, to) {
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
                    // The voice is `<strref>_m` of the line's bank (the engine's rule)
                    if let Some(id) = object {
                        world.queue_spoken_line_voice(id, line);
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
                // Draw or holster the weapons: the creature stands ready, as in combat (`Play::update_stance`)
                Action::DrawWeapon { main, off } => {
                    if let Some(id) = object {
                        println!(
                            "[cutscene] {} weapons: main {main}, off {off}, at {:.1} s",
                            cut.actors[index].name, event.time
                        );
                        world.set_cutscene_armed(id, *main || *off);
                        self.armed.retain(|&a| a != id);
                        if *main || *off {
                            self.armed.push(id);
                        }
                    }
                }
                // A face: its line's `.fxe` is read by `faces_at`, each frame
                Action::AnimateFace { text, .. } => {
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
                    self.movie = Some(Playlist::new(
                        self.rm.clone(),
                        &[name.as_str()],
                        self.audio.clone(),
                    ));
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
        if to.is_finite() {
            self.time = to;
        }

        if end.is_some() || world.game().cutscene.is_none() {
            if end.is_some() && (self.fixed_stage.is_some() || self.world_line) {
                self.apply_actor_transforms(world, cut.duration);
            }
            for id in self.hidden.drain(..) {
                world.set_cutscene_hidden(id, false);
            }
            for id in self.armed.drain(..) {
                world.set_cutscene_armed(id, false);
            }
            self.restore_actor_placements(world);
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
    pub fn camera(&self, camera: &mut Camera) {
        let Some(shot) = self.shot else {
            return;
        };
        camera.eye = shot.eye;
        camera.yaw = shot.yaw.to_radians();
        camera.pitch = shot.pitch.to_radians();
        camera.fov_y = shot.fov.to_radians();
    }

    /// The scene poses that `pose` writes this frame. The play code does not sample them itself,
    /// since `pose` replaces their palettes.
    pub fn driven_poses(&self) -> dragonage::det::HashSet<usize> {
        self.anims
            .iter()
            .flat_map(|(actor, _, _)| self.poses[*actor].iter().copied())
            .collect()
    }

    /// Write the palettes of the animated actors. The play code calls this after it has posed the
    /// models, so these palettes are the ones drawn.
    pub fn pose(&self, live: &Live<'_>, scene: &Scene, mirror: &mut [Bone]) {
        let mut plans = self.plans.borrow_mut();
        let mut world = self.scratch.borrow_mut();
        // The first pose of each skeleton, clip and time: the others of the same copy its palette
        let mut first: HashMap<(usize, usize, u32), usize> = HashMap::default();
        // The palettes written this frame: their mirror ranges
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (actor, clip, local) in &self.anims {
            for &p in &self.poses[*actor] {
                let Some(pose) = scene.poses.get(p) else {
                    continue;
                };
                let skeleton = &pose.animation.skeleton;
                let bones = skeleton.bone_count();
                let end = pose.base + bones;
                if end > mirror.len() {
                    continue;
                }
                let skeleton_key = Arc::as_ptr(&pose.animation) as usize;
                let clip_key = Arc::as_ptr(clip) as usize;
                // A posed head is turned at its own target, so its palettes are not a copy of another pose's
                let aim = self.aims.get(*actor).copied().flatten();
                let face = self.posed_faces.get(*actor).and_then(Option::as_ref);
                let blend = self.under.get(actor);
                let shared = first
                    .get(&(skeleton_key, clip_key, local.to_bits()))
                    .copied()
                    .filter(|_| aim.is_none() && face.is_none() && blend.is_none());
                match shared {
                    Some(at) => mirror.copy_within(at..at + bones, pose.base),
                    None => {
                        let entry = plans.entry((skeleton_key, clip_key)).or_insert_with(|| {
                            (skeleton.nodes.len(), SkinPlan::new(skeleton, clip))
                        });
                        // A key is an object's address, which another clip can take once this one is freed.
                        if entry.0 != skeleton.nodes.len() || !entry.1.fits(skeleton, clip) {
                            *entry = (skeleton.nodes.len(), SkinPlan::new(skeleton, clip));
                        }
                        match face {
                            Some((face_actor, deltas)) => face_palette_into(
                                skeleton,
                                &entry.1,
                                clip,
                                face_actor,
                                deltas,
                                *local,
                                &mut world,
                                &mut mirror[pose.base..end],
                            ),
                            None => skin_palette_planned(
                                skeleton,
                                &entry.1,
                                clip,
                                *local,
                                &mut world,
                                &mut mirror[pose.base..end],
                            ),
                        }
                        if let Some((older, older_local, weight)) = blend {
                            let key = (skeleton_key, Arc::as_ptr(older) as usize);
                            let under = plans.entry(key).or_insert_with(|| {
                                (skeleton.nodes.len(), SkinPlan::new(skeleton, older))
                            });
                            if under.0 != skeleton.nodes.len() || !under.1.fits(skeleton, older) {
                                *under = (skeleton.nodes.len(), SkinPlan::new(skeleton, older));
                            }
                            let mut other = vec![Bone::default(); bones];
                            skin_palette_planned(
                                skeleton,
                                &under.1,
                                older,
                                *older_local,
                                &mut world,
                                &mut other,
                            );
                            for (mix, old) in mirror[pose.base..end].iter_mut().zip(&other) {
                                for (m, o) in mix.iter_mut().zip(old) {
                                    *m = o + (*m - o) * weight;
                                }
                            }
                        }
                        match aim {
                            Some(target) => aim_head(skeleton, &mut mirror[pose.base..end], target),
                            None if blend.is_some() => {}
                            None => {
                                first.insert((skeleton_key, clip_key, local.to_bits()), pose.base);
                            }
                        }
                    }
                }
                spans.push((pose.base, end));
            }
        }
        viewer::profile::count("cutscene palettes sampled", first.len() as u32);
        // The link tracks' bones, in the world, from the palettes just written (the linked actor reads them next frame)
        let mut points = self.link_points.borrow_mut();
        for &(actor, target, bone) in &self.links {
            let (Some(&p), Some(Some((at, turn)))) =
                (self.poses[target].first(), self.places.get(target))
            else {
                continue;
            };
            let Some(pose) = scene.poses.get(p) else {
                continue;
            };
            let skeleton = &pose.animation.skeleton;
            if let Some(point) = bone_point(skeleton, &mirror[pose.base..], bone) {
                points.insert(actor, *at + *turn * point);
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

    /// End the cutscene now, as a skip does, and run its end script.
    pub fn skip(mut self, world: &mut World) {
        self.restore_actor_placements(world);
        if let Some(script) = world.end_cutscene() {
            let event =
                Event::new(EventType::INVALID, self.started_by, self.started_by).into_value();
            world.run_script(&script, &event);
        }
        self.release(world);
    }

    /// Give the creatures made for the cutscene's actors to the cutscene (see [`spawn_unbound`]):
    /// they are removed when it ends or is skipped.
    pub fn own(&mut self, creatures: Vec<ObjectId>) {
        self.owned = creatures;
    }

    /// The native cleanup restores the binding's saved transform (0x7e1513) before the game resumes.
    fn restore_actor_placements(&mut self, world: &mut World) {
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
            kind: PlayKind::Cutscene,
        });
    }

    fn apply_actor_transforms(&self, world: &mut World, t: f32) {
        if !self.moves_actors {
            return;
        }
        for (actor, object) in self.cut.actors.iter().zip(&self.objects) {
            if let Some(id) = *object {
                // The last move and rotate that have started, held after their last key.
                if let Some(track) =
                    last_started(&actor.tracks, t, |a| matches!(a, Action::MoveSpline))
                {
                    // A move with no keys on its three curves holds nothing to move to (the intro
                    // cutscene's hero track is like that), so the actor stays where it stands.
                    // Guess: the engine's treatment of an empty move is not decoded.
                    let keyed = track.curves.iter().take(3).any(|c| !c.keys.is_empty());
                    if track.curves.len() >= 3 && keyed {
                        let mut position = placed(actor, &track.curves, t);
                        if let Some(stage) = &self.fixed_stage {
                            position = stage.point(position);
                        }
                        if let Some(o) = world.object_mut(id) {
                            o.position = position;
                        }
                    }
                }
                if let Some(track) = last_started(&actor.tracks, t, |a| matches!(a, Action::Rotate))
                {
                    if let Some(stage) = &self.fixed_stage {
                        // An empty rotate on a placed stage lets the stage place set facing.
                        if track.curves.iter().any(|curve| !curve.keys.is_empty()) {
                            if let Some(object) = world.object_mut(id) {
                                object.orientation =
                                    stage.direction(euler_at(actor, &track.curves, t).to_array());
                            }
                        }
                    } else if !track.curves.is_empty() {
                        let direction =
                            facing::forward(euler_at(actor, &track.curves, t).to_array());
                        world.face_direction(id, direction);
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
                            }
                        }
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
        self.anims.clear();
        for (index, actor) in cut.actors.iter().enumerate() {
            let object = self.objects[index];
            // The animation that started last and is still running plays; while its weight curve is below 1 the one
            // before it shows through (the blend, as the engine's blend weight of `0x7db400`; the mix is GUESSED
            // to be a plain per-bone lerp of the two palettes).
            let mut running: Vec<(f32, Arc<AnimData>, f32, f32)> = Vec::new();
            for track in &actor.tracks {
                let Action::Animation(anim) = &track.action else {
                    continue;
                };
                let over = track.stop < UNBOUNDED && t >= track.stop;
                if object.is_none() || anim.name.is_empty() || t < track.start || over {
                    continue;
                }
                // The clip time as the engine's apply computes it (verified 0x7db400)
                let Some(sample) = track.animation_at(t) else {
                    continue;
                };
                if let Some(clip) = self.clip(&anim.name) {
                    running.push((track.start, clip, sample.clip_time, sample.weight));
                }
            }
            running.sort_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, clip, local, weight)) = running.pop() {
                // A weight of 0 is a track that has not faded in yet: it blends in from nothing, not out to the other
                match running.pop() {
                    Some((_, older, older_local, _)) if weight < 1.0 => {
                        self.under.insert(index, (older, older_local, weight));
                    }
                    _ => {
                        self.under.remove(&index);
                    }
                }
                self.anims.push((index, clip, local));
            } else {
                self.under.remove(&index);
            }
        }
        // A link (27) places its actor at the target's node, and a head track (28) aims at the target's head.
        // Both read the targets after this frame's moves, so they follow the shot's own places.
        self.links.clear();
        for (index, actor) in cut.actors.iter().enumerate() {
            let Some(track) = on_track(&actor.tracks, t, RAW_LINK_TO_ACTOR) else {
                continue;
            };
            let Action::LinkToActor {
                target_id,
                node_id,
                target_is_crust,
                ..
            } = &track.action
            else {
                continue;
            };
            let place = self
                .actor_object(&cut, *target_id as u64)
                .and_then(|target| world.object(target).map(|o| o.position));
            // The node's bone, as the last pose of the target placed it, when the target is animated; else its origin
            let node = cut.actors.iter().position(|a| a.id == *target_id as _);
            let bone = link_bone(*node_id, *target_is_crust);
            if let (Some(node), Some(bone)) = (node, bone) {
                self.links.push((index, node, bone));
            }
            let place = self
                .link_points
                .borrow()
                .get(&index)
                .map(|p| p.to_array())
                .or(place);
            if let (Some(id), Some(place)) =
                (self.objects[index].filter(|_| self.moves_actors), place)
            {
                if let Some(o) = world.object_mut(id) {
                    o.position = place;
                }
            }
        }
        {
            let links = &self.links;
            self.link_points
                .borrow_mut()
                .retain(|actor, _| links.iter().any(|l| l.0 == *actor));
        }
        self.aims = cut
            .actors
            .iter()
            .enumerate()
            .map(|(index, actor)| {
                let track = on_track(&actor.tracks, t, RAW_HEADTRACK)?;
                let Action::Headtrack { target_id, .. } = &track.action else {
                    return None;
                };
                let target = self.actor_object(&cut, *target_id)?;
                let me = world.object(self.objects[index]?)?;
                let head = Vec3::from(world.object(target)?.position) + Vec3::Z * HEAD_HEIGHT;
                // The palettes are in the looker's model space: the target goes there from the world
                Some(Quat::from_array(me.orientation).inverse() * (head - Vec3::from(me.position)))
            })
            .collect();
        self.places = self
            .objects
            .iter()
            .map(|object| {
                let o = world.object((*object)?)?;
                Some((Vec3::from(o.position), Quat::from_array(o.orientation)))
            })
            .collect();
        self.posed_faces = self.faces_at(world, &cut, t);
        self.fog = self.fog_at(t);
        let anchor = if self.moves_actors {
            None
        } else {
            self.stage_anchor(world)
        };
        self.shot = self.camera_shot(t, anchor.as_ref());
        self.fade = self.fade_at(t);
        self.dof = self.dof_at(t);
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
    ) {
        if let Some(movie) = self.movie.as_mut() {
            movie.draw(gpu, target, format, size);
        }
    }

    /// End the movie the cutscene plays, as Escape does. True when a movie was playing.
    pub fn end_movie(&mut self) -> bool {
        let playing = self.movie.as_ref().is_some_and(Playlist::is_active);
        self.movie = None;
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

    /// The camera at time `t`, from the actor the last active camera track names.
    fn camera_shot(&self, t: f32, anchor: Option<&StageAnchor>) -> Option<Shot> {
        let cut = &self.cut;
        let mut active: Option<(f32, i64)> = None;
        for actor in &cut.actors {
            for track in &actor.tracks {
                if let Action::ActiveCamera { actor_id } = track.action {
                    if track.start <= t && active.is_none_or(|(s, _)| track.start >= s) {
                        active = Some((track.start, actor_id));
                    }
                }
            }
        }
        let (_, actor_id) = active?;
        let actor = cut.actors.iter().find(|a| a.id == actor_id)?;

        let jump = last_started(&actor.tracks, t, |a| {
            matches!(a, Action::JumpToCamera { .. })
        });
        let stage_camera = match jump.map(|track| &track.action) {
            Some(Action::JumpToCamera { camera, .. }) => {
                self.stage.as_ref().and_then(|s| s.camera(camera))
            }
            _ => None,
        };

        let (eye, yaw, pitch) = match stage_camera {
            Some(c) => {
                let (yaw, pitch) = heading_pitch(c.orientation);
                match anchor {
                    Some(a) => (
                        a.point(Vec3::from(c.position)),
                        yaw + a.yaw.to_degrees(),
                        pitch,
                    ),
                    None => (Vec3::from(c.position), yaw, pitch),
                }
            }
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
                        Some(track) if !track.curves.is_empty() => {
                            euler_at(actor, &track.curves, t).to_array()
                        }
                        _ => actor.origin_ori,
                    };
                if let Some(stage) = &self.fixed_stage {
                    eye = Vec3::from(stage.point(eye.to_array()));
                    orientation = stage.direction(orientation);
                }
                let (yaw, pitch) = heading_pitch(orientation);
                (eye, yaw, pitch)
            }
        };
        // The camera's own shakes move its eye (see `shake_offset`)
        let eye = eye + Vec3::from(shake_offset(actor, t));

        let fov = match last_started(&actor.tracks, t, |a| matches!(a, Action::Fov)) {
            Some(track) if !track.curves.is_empty() => track.curves[0].value_at(t),
            _ => stage_camera.map_or(
                DEFAULT_FOV,
                |c| if c.fov > 0.0 { c.fov } else { DEFAULT_FOV },
            ),
        };
        Some(Shot {
            eye,
            yaw,
            pitch,
            fov,
        })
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

    /// The depth of field at `t`: the last `da_dof` track that has started and not stopped, with its
    /// parameters read from its curves (or its values when a parameter has no curve). Defaults are used
    /// for a parameter the track does not name.
    fn dof_at(&self, t: f32) -> Option<[f32; 5]> {
        let (track, params) = self.effect_track_at(DOF_EFFECT, t)?;
        let value = |name: &str, default: f32| Self::effect_value(track, params, name, default, t);
        Some([
            value("FocusDistance", 1.0),
            value("FocalRadius", 0.0),
            value("NearFade", 1.0),
            value("FarFade", 1.0),
            value("MaxBlur", 1.0),
        ])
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

    /// The face of each actor at `t`: the FaceFX actor and the bone deltas of the face track on it (see
    /// [`face_time`]). The track's line is the talk string it names, its `.fxe` (`World::line_face_set`).
    /// None for an actor with no face track on, a line with no `.fxe`, or a face past its end.
    fn faces_at(
        &mut self,
        world: &World,
        cut: &Cutscene,
        t: f32,
    ) -> Vec<Option<(Arc<dragonage::facefx::Actor>, Vec<BoneDelta>)>> {
        let mut out = Vec::with_capacity(cut.actors.len());
        for actor in &cut.actors {
            let track = actor
                .tracks
                .iter()
                .rev()
                .find(|tr| tr.raw_type == RAW_ANIMATE_FACE && tr.start <= t);
            let Some(Action::AnimateFace { text, .. }) = track.map(|tr| &tr.action) else {
                out.push(None);
                continue;
            };
            let set = self
                .face_sets
                .entry(text.strref)
                .or_insert_with(|| world.line_face_set(text.strref).map(Arc::new))
                .clone();
            let posed = set.and_then(|set| {
                let anim = set.anims.first()?;
                let local = face_time(track?.start, t, anim.duration())?;
                let face = self.faces.actor_for(world, &set.group)?;
                let deltas = face.pose_at(anim, local);
                Some((face, deltas))
            });
            out.push(posed);
        }
        out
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

/// Bind named actors first, then assign a placed dialogue's numbered henchman roles from the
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
    let followers: Vec<_> = if fixed {
        world
            .party()
            .into_iter()
            .filter(|id| Some(*id) != hero)
            .collect()
    } else {
        Vec::new()
    };
    let mut bound: Vec<Option<ObjectId>> = Vec::with_capacity(actors.len());
    for actor in actors {
        let key = actor_key(actor);
        if fixed
            && HENCHMAN_ROLES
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
            .filter(|(prefix, _)| fixed && prefix.eq_ignore_ascii_case("HENCH"))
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
    if fixed {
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
    stage.camera(name).or_else(|| {
        let place = stage.places.iter().find(|p| p.name.eq_ignore_ascii_case(name))?;
        stage.camera(&place.tag)
    }).cloned()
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

/// The track types of the ones that are applied here but have no [`Action`] variant of their own.
const RAW_LINK_TO_ACTOR: u8 = 27;
const RAW_HEADTRACK: u8 = 28;
const RAW_ANIMATE_FACE: u8 = 44;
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
        forward.z.asin().to_degrees(),
    )
}

/// The camera shake of the actor's shake tracks (type 20) at `t`, in metres, added to the eye.
/// Verified (0x7d0ed0): a track applies while its local time is within its length; its three
/// curves are amplitudes; and the shake moves the actor's own object, the camera record's offset when
/// the actor is the active camera (shake type 1) or its node (type 2). The per-axis noise is not
/// decoded (the constructor builds its tables), so the shape here is a guess: a smooth value noise
/// seeded by the track's seed, at the track's frequency in hertz.
fn shake_offset(actor: &Actor, t: f32) -> [f32; 3] {
    let mut offset = [0.0f32; 3];
    for track in &actor.tracks {
        let Action::Shake(shake) = &track.action else {
            continue;
        };
        let local = t - track.start;
        if local < 0.0 || local > track.stop - track.start {
            continue;
        }
        for (axis, value) in offset.iter_mut().enumerate() {
            let amplitude = track.curves.get(axis).map_or(0.0, |c| c.value_at(t));
            *value += amplitude * value_noise(shake.seed, shake.frequency, axis as u64, t);
        }
    }
    offset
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
    Quat::from_array(actor.origin_ori)
        * Quat::from_rotation_z(angle(0))
        * Quat::from_rotation_x(angle(1))
        * Quat::from_rotation_y(angle(2))
}

/// Turn the head of a posed model toward `target` (metres, in the world), for a head track (28). The head is the
/// first bone node named like `head`; the palettes of its subtree are turned about its joint, by the angle from its
/// forward (+Y, as every object faces) to the target, up to [`MAX_HEAD_TURN`]. The body's bones are not touched.
/// Guess: the engine's head tracking solves its own angles and speed (not decoded); the head is found by name.
fn aim_head(skeleton: &Skeleton, palettes: &mut [Bone], target: Vec3) {
    let Some(head) = skeleton
        .nodes
        .iter()
        .position(|n| n.bone.is_some() && n.name.to_ascii_lowercase().contains("head"))
    else {
        return;
    };
    let Some(bone) = skeleton.nodes[head].bone else {
        return;
    };
    let world = glam::Mat4::from_cols_array(&palettes[bone])
        * glam::Mat4::from_cols_array(&skeleton.inverse_bind[bone]).inverse();
    let joint = world.transform_point3(Vec3::ZERO);
    let forward = world.transform_vector3(Vec3::Y).normalize_or_zero();
    let toward = (target - joint).normalize_or_zero();
    if forward == Vec3::ZERO || toward == Vec3::ZERO {
        return;
    }
    let angle = forward.angle_between(toward);
    let turn = Quat::IDENTITY.slerp(
        Quat::from_rotation_arc(forward, toward),
        (MAX_HEAD_TURN / angle).min(1.0),
    );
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

/// The bone a link track (27) hangs its actor from: the target's node `node` (a crust hook when the target is a crust,
/// `crust_hook_bone`'s table; the hands, hooks 10 and 14, and every non-crust node, are GUESSED to be the same table).
fn link_bone(node: i64, crust: bool) -> Option<&'static str> {
    let _ = crust;
    match node {
        10 => Some("RightWrist"),
        14 => Some("LeftWrist"),
        n if n > 0 => crate::creature_model::crust_hook_bone(&format!("CrustHook{n}")),
        _ => None,
    }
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
    fn camera_moves_between_its_keys_and_the_cutscene_ends() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let mut world = World::new(rm.clone());
        let mut play = started(&mut world, &rm);
        // The play camera's stand-in: the orbit the play code makes before the cutscene takes it.
        let mut camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 10.0, 100.0);

        assert!(play.advance(&mut world, 1.0));
        play.camera(&mut camera);
        assert!(
            (camera.eye.x - 12.5).abs() < 1e-4,
            "x at one second: {}",
            camera.eye.x
        );
        assert_eq!((camera.eye.y, camera.eye.z), (5.0, 3.0));
        assert!((camera.fov_y.to_degrees() - 60.0).abs() < 1e-3);
        assert_eq!(play.fade, None, "the fade starts at two seconds");

        assert!(play.advance(&mut world, 1.0));
        play.camera(&mut camera);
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
    fn a_shake_moves_the_eye_within_its_amplitudes_while_it_runs() {
        let shake = Track {
            raw_type: 20,
            action: Action::Shake(Shake {
                seed: 7,
                frequency: 0.6,
                ..Default::default()
            }),
            start: 1.0,
            stop: 3.0,
            category: 0,
            curves: vec![held(0.1), held(0.2), held(0.3)],
        };
        let actor = Actor {
            id: 7,
            tracks: vec![shake],
            ..Default::default()
        };
        assert_eq!(shake_offset(&actor, 0.5), [0.0; 3], "before the shake");
        assert_eq!(shake_offset(&actor, 3.5), [0.0; 3], "after the shake");
        let mut moved = false;
        for step in 0..60 {
            let t = 1.0 + step as f32 * 0.033;
            let o = shake_offset(&actor, t);
            for (axis, amplitude) in [0.1f32, 0.2, 0.3].iter().enumerate() {
                assert!(
                    o[axis].abs() <= *amplitude + 1e-6,
                    "axis {axis} at {t}: {o:?}"
                );
            }
            moved |= o.iter().any(|v| v.abs() > 1e-4);
        }
        assert!(moved, "the shake moves the eye while it runs");
        assert_eq!(
            shake_offset(&actor, 2.0),
            shake_offset(&actor, 2.0),
            "deterministic"
        );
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
            }
            let object = world.object(hero).unwrap();
            assert_eq!(object.position, position);
            assert_eq!(object.orientation, orientation);
        }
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
        play.camera(&mut camera);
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
        let mut play = started(&mut world, &rm);
        assert!(play.advance(&mut world, 0.5));
        play.skip(&mut world);
        assert!(world.game().cutscene.is_none());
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
            nodes: vec![node("Root", None, 0), node("RightWrist", Some(0), 1)],
            bone_nodes: vec![0, 1],
            inverse_bind: vec![identity, identity],
        };
        let hand = glam::Mat4::from_translation(Vec3::new(0.5, 0.0, 1.0)).to_cols_array();
        let point = bone_point(&skeleton, &[identity, hand], "rightwrist");
        assert_eq!(point, Some(Vec3::new(0.5, 0.0, 1.0)));
        assert_eq!(bone_point(&skeleton, &[identity, hand], "LeftWrist"), None);
        assert_eq!(link_bone(10, true), Some("RightWrist"));
        assert_eq!(link_bone(-1, false), None);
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
