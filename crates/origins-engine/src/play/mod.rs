//! The playable area: the hero moves by click-to-move, the camera follows it, and clicks on
//! objects use them or start conversations.
//!
//! [`Play`] is a window host that owns the world while an area is played. Each frame it runs the
//! world at a fixed step, moves the models of the objects to their transforms, poses the hero
//! (idle blended into walk or run), orbits the camera around the hero, picks the object under the
//! cursor and highlights it, and applies the scripted input. Movement is the command queue of the
//! world: a click queues a walk on the navmesh, and a click on an object walks into range and then
//! uses it (the USE event) or starts its conversation. A script's area transition loads the next
//! area after a frame that shows a loading screen.
//!
//! Controls: left click walks (hold Shift to run) or uses what is clicked, right drag turns the
//! camera, the mouse wheel zooms, W/A/S/D walk the hero relative to the camera, and a number key
//! picks a reply in a conversation. A conversation is drawn on the game's dialogue screen (the
//! `conversation` movie): the NPC's line, and the replies as clickable responses. Without the
//! screen (it failed to open), the lines go to the console only.
//!
//! The play is split by concern into submodules, each an `impl Play` block: [`ops`] (the
//! `--script-input` ops: the parser and the executor), [`talk`] (conversations and the dialogue
//! screen), [`combat`], [`anim`] (locomotion, poses and placeable animation), [`camera`] (follow
//! and picking), [`input`] (clicks, keys and orders), [`hud`], [`transition`] (area changes, travel
//! and the camp), [`requests`] (the screens the world asks for), [`status`] (the scripted runs'
//! status line), and [`frame`] (the world's step and the GPU setup). This file keeps the state of
//! the play ([`Play`], [`Setup`]), its construction, and the window host.

mod anim;
#[cfg(test)]
mod blink_dumps;
mod camera;
mod combat;
mod frame;
mod hud;
mod input;
#[cfg(test)]
mod morph_dumps;
mod motion;
mod navbar;
mod ops;
mod preview;
mod requests;
mod status;
#[cfg(test)]
mod sway_dumps;
mod talk;
mod talk_look;
mod transition;

pub use ops::{parse_script, Op};

use std::collections::VecDeque;

use dragonage::det::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use aurora::resman::ResMan;
use dragonage::actions::Handle;
use dragonage::area::Area;
use dragonage::campaign::Campaign;
use dragonage::conversation::{Conversation, Line, ScriptCallbacks};
use dragonage::creature::Creature;
use dragonage::events::{Event, EventType};
use dragonage::hud_backend::{HudArea, HudFeed};
use dragonage::plot::PlotFlags;
use dragonage::world::{object_type, World};
use glam::{Mat4, Quat, Vec3};
use nwscript::ObjectId;
use render::anim_dragonage::{AnimData, Mat4 as Bone, SkinPlan};
use viewer::assets;
use viewer::camera::{Camera, Frustum};
use viewer::gpu::Gpu;
use viewer::gui::GuiRenderer;
use viewer::picking::Picker;
use viewer::profile;
use viewer::scene::{Aabb, Animation, Scene};
use viewer::window::{CursorImage, FrameTime, Host, Live};
use winit::event::{ElementState, MouseScrollDelta, WindowEvent};
use winit::keyboard::{KeyCode, PhysicalKey};

use crate::anim_events::Sounds;
use crate::area_scene::{Appearances, AreaScene, Instance, InstanceKind};
use crate::audio::AppAudio;
use crate::combat_anim::Library;
use crate::conversation_camera::{ChosenShot, Shot};
use crate::creature_model::CreatureTrees;
use crate::cutscene_play::CutscenePlay;
use crate::face::FaceDriver;
use crate::frontend::GameImages;
use crate::gui_manager::GuiManager;
use crate::screen_shake::ScreenShake;
use crate::screens::chanters::Chanters;
use crate::screens::crafting::Crafting;
use crate::screens::inventory::Inventory;
use crate::screens::itemupgrade::ItemUpgrade;
use crate::screens::party::PartyPicker;
use crate::screens::store::Store as Shop;
use crate::screens::subtitles::Subtitles;
use crate::screens::worldmap::TravelPath;
use crate::screens::{Floaties, GameScreens};
use crate::Sky;

use anim::wrap;

/// The worn items of all modelled creatures (see `Play::scene_equipment`).
type SceneEquipment = Vec<(ObjectId, Vec<dragonage::creature::EquippedItem>)>;

/// The conversation's screen: the game's dialogue movie, with the messages it has sent.
const DIALOGUE_SCREEN: &str = "Conversation";
/// The epilogue's slideshow screen (`BeginSlideshow`), which takes the same lines.
const SLIDESHOW_SCREEN: &str = "slideshow";
/// The message a response sends the game: its index in the replies, from zero.
/// The message the slideshow's key and mouse handlers send: the player skips the line shown.
const SKIP_DIALOG: &str = "GameModeController.SkipDialogMessage";
const SELECT_RESPONSE: &str = "Conversation.SelectResponse";
/// The game mode the movie takes for a conversation (its CONVERSATION_GAMEMODE, 4).
const CONVERSATION_GAME_MODE: f64 = 4.0;
/// Milliseconds of one frame of a GUI movie (60 frames a second).
const FRAME_MS: u32 = 17;

/// Seconds of game time per world step. The world ticks at this fixed rate.
const STEP: f32 = 1.0 / 30.0;
/// Most world steps in one frame, so a long frame does not stall the game.
const MAX_STEPS: u32 = 5;
/// Seconds for the walk or run blend to take the full weight.
const BLEND_SECONDS: f32 = 0.2;
/// Seconds after a creature's last move that it still counts as moving (see `Loco::moving_until`).
const MOVE_GRACE: f32 = 0.1;
/// Metres a walk or a run covers in one stride of its animation (unverified). Only the fallback
/// for a creature with no walk or run of its own (see `Play::locomotion_clip`).
const WALK_STRIDE: f32 = 1.4;
const RUN_STRIDE: f32 = 2.2;
/// Metres walked by a key press, which steers the hero ahead of it.
const STEER_METRES: f32 = 2.0;
/// How far the arrow keys pan the camera's look point per second, as a fraction of the camera distance (unverified).
const PAN_PER_SECOND: f32 = 0.8;
/// The most a held key's direction may turn (degrees) before the key walk is ordered again. A smaller turn keeps
/// the walk under way, so the hero does not stop and start at every key change.
const STEER_TURN_DEGREES: f32 = 2.0;

/// Frames between the picks of the object under the cursor (see `Play::update`): a pick draws the
/// cursor's pixel (the objects it can reach) and is read back on a later frame, with no wait.
const HOVER_FRAMES: u64 = 4;
/// Camera defaults: heading, elevation above the hero, and distance in metres.
const DEFAULT_YAW: f32 = 35.0;
// The initial polar angle is 85 degrees (0x76f890, 0x76f550). Elevation is its complement.
const DEFAULT_PITCH: f32 = 5.0;
// The explore controller starts at its upper zoom bound, the close endpoint.
const DEFAULT_DISTANCE: f32 = MIN_DISTANCE;
/// The start camera (heading, elevation, distance). `ORIGINS_CAM=yaw,pitch,distance` replaces the
/// defaults, to put the camera where a reference screenshot has it (lighting comparisons). A yaw
/// of `behind` puts the camera behind the hero, looking where the hero faces (the second value
/// of the tuple is then true).
/// Whether the HUD is drawn: not in a dialogue, a cutscene or the loading screen, which is pushed alone (pass 696: the
/// port drew the HUD above and below the loading sheet, in a real transition and in `play loadhint`; that the
/// original shows the movie alone is the brief's rule, not read in the exe).
fn hud_drawn(shown: bool, dialogue: bool, cutscene: bool, loading: bool) -> bool {
    shown && !dialogue && !cutscene && !loading
}

fn start_camera() -> (f32, f32, f32, bool) {
    let text = std::env::var("ORIGINS_CAM").unwrap_or_default();
    let parts: Vec<&str> = text.split(',').map(str::trim).collect();
    let numbers: Vec<f32> = parts.iter().filter_map(|p| p.parse().ok()).collect();
    match (parts.first().copied(), &numbers[..]) {
        (Some("behind"), [pitch, distance, ..]) => (DEFAULT_YAW, *pitch, *distance, true),
        (_, [yaw, pitch, distance, ..]) => (*yaw, *pitch, *distance, false),
        // Behind the hero, as the game's camera starts (the saves' screenshots, NOTES.md).
        _ => (DEFAULT_YAW, DEFAULT_PITCH, DEFAULT_DISTANCE, true),
    }
}

/// Harness-only extras of `ORIGINS_CAM=behind,pitch,distance[,height[,yaw_offset[,fov]]]`, for matching a
/// reference screenshot: the height above the hero's feet that the camera looks at (default from the appearance row),
/// degrees added to the heading behind the hero, and the vertical field of view in degrees (default the view's).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CameraExtras {
    pub height: Option<f32>,
    pub yaw_offset: f32,
    pub fov: Option<f32>,
}

fn camera_extras_of(text: &str) -> CameraExtras {
    let numbers: Vec<f32> = text
        .split(',')
        .filter_map(|p| p.trim().parse().ok())
        .collect();
    // For `behind,...` the numbers are pitch, distance, then the extras; for yaw,pitch,distance one more leads
    let skip = if text.trim_start().starts_with("behind") {
        2
    } else {
        3
    };
    let extra = |i: usize| numbers.get(skip + i).copied();
    CameraExtras {
        height: extra(0),
        yaw_offset: extra(1).unwrap_or(0.0),
        fov: extra(2),
    }
}

/// The extras of `ORIGINS_CAM`, read once.
pub(crate) fn camera_extras() -> CameraExtras {
    static EXTRAS: std::sync::OnceLock<CameraExtras> = std::sync::OnceLock::new();
    *EXTRAS.get_or_init(|| camera_extras_of(&std::env::var("ORIGINS_CAM").unwrap_or_default()))
}
const MIN_PITCH: f32 = -60.0;
const MAX_PITCH: f32 = 60.0;
/// The doors `auto` uses for one walk before it gives up on the walk.
const MAX_AUTO_DOORS: usize = 6;
/// How far from a failed walk `auto` looks for the door that stopped it, in metres.
const DOOR_REACH: f32 = 15.0;
// CameraControllerExplore (0x7714b0) supplies the endpoints of the spherical orbit.
const MIN_DISTANCE: f32 = 3.0;
const MAX_DISTANCE: f32 = 20.0;
/// The clip planes are sized for a view this far, in metres, so the area stays in view.
const FAR_RADIUS: f32 = 300.0;
/// A press and release this close together, in pixels, is a click rather than a drag.
const CLICK_SLOP: f64 = 5.0;
/// Degrees of heading and elevation per pixel of right drag.
const TURN_PER_PIXEL: f32 = 0.3;

/// The party camp's area, the entrance waypoint the travel enters it at, and the module local that stores the area
/// the party came from (`sp_module_travel`).
const CAMP_AREA: &str = "cam100ar_camp_plains";
const CAMP_ENTRANCE: &str = "cam100wp_entrance";
/// The camp before the final battle and its arrival waypoint (GUESSED, see `transition_to`).
const ENDGAME_CAMP: &str = "cam900ar_endgame";
const ENDGAME_CAMP_ENTRANCE: &str = "cam900wp_entrance";
const CAMP_STORED_AREA: &str = "WORLD_MAP_STORED_PRE_CAMP_AREA";

/// What the hero is walking to do once it arrives.
enum Then {
    Nothing,
    /// Start the conversation `resref` with `npc`.
    Talk {
        npc: ObjectId,
        resref: String,
    },
    /// Click the party member `npc` (its DIALOGUE event; its script starts the talk).
    Click {
        npc: ObjectId,
    },
}

/// The source pin and travel parameters for BEGIN_TRAVEL (`DAOrigins.exe` 0x7006f0): the terrain of the pin
/// the party is at (integer 0) and of the pin it goes to (1), and the id of the pin's map (2; `sp_module_travel`
/// switches on it: 1 the wide open world, 5 the Fade).
#[derive(Debug)]
struct TripPins {
    source: ObjectId,
    source_area: String,
    target_index: usize,
    from_terrain: i32,
    to_terrain: i32,
    map_id: i32,
}

/// The seconds a trail may run before its trip goes on whatever the movie reports. A guard only: the trip waits for
/// the movie's path to end (`GetTravelling` true, then false), and a movie that never reports it would hold the trip.
// A guard for a movie that never completes its animation.
const TRAIL_SECONDS: f32 = 30.0;

/// A trip the world map shows as a trail first: the movie draws the path and animates it, and the trip goes on
/// when the path has ended (`Play::advance_trail`).
struct Trail {
    area: String,
    waypoint: String,
    path: TravelPath,
    encounter: bool,
    requested: bool,
    loaded: bool,
    /// Whether the movie was seen travelling, so that its end can be told apart from its start.
    travelling: bool,
    notified: bool,
    /// The seconds since the trail started (see [`TRAIL_SECONDS`]).
    seconds: f32,
}

/// A hero order that may start a conversation when it completes.
struct Arrival {
    handle: Handle,
    then: Then,
}

#[derive(Clone, Copy)]
enum LineCutEnd {
    Embedded(f32),
    Playback,
}

/// A conversation in progress: its line and the replies offered to the hero.
struct Talk {
    conv: Rc<Conversation>,
    npc: ObjectId,
    /// The other participant supplied by the conversation request.
    partner: ObjectId,
    /// The current line, or None before the first line.
    line: Option<usize>,
    /// The lines the hero can reply with, in the order they are numbered.
    replies: Vec<usize>,
    /// Current line's FaceFX, retained for its authored neutral expression at a reply menu.
    held_expression: Option<dragonage::facefx::SpeakingLine>,
    /// Speaker that RevertAnim returns to idle when this statement finishes.
    revert_speaker: Option<ObjectId>,
    /// The camera's shot, chosen for the speakers' positions it was chosen at.
    shot: Option<ChosenShot>,
    /// The talk is the epilogue's slideshow (`BeginSlideshow`), on the slideshow screen.
    slideshow: bool,
    /// The depth of field the last NPC line with an embedded cut asked for (`Line::shot`): focus distance, focal
    /// radius, near fade, far fade and max blur. It holds over the hero's replies.
    dof: Option<[f32; 5]>,
    /// Optional smoothing for automatically focused shots.
    focus_pull: crate::conversation_camera::FocusPull,
    /// Only an automatic camera can use a default depth of field and smooth its focus.
    focus_pull_allowed: bool,
    /// The stage camera the last line with an embedded cut names (`Line::shot`, `LineShot::camera`), and the one the
    /// chosen shot was made for: a change chooses the shot again (see `conversation_camera::style`).
    camera: String,
    shot_camera: String,
    /// The authored camera of the last line cut that had one (`LineShot::place`, carried by
    /// `conversation_camera::authored_shot`): it replaces the computed shot while it is set.
    authored: Option<crate::conversation_camera::Authored>,
    /// A camera in a stage explicitly placed by the area.
    fixed_shot: Option<(crate::conversation_camera::Shot, Option<f32>)>,
    /// The last rendered shot and actor poses while this line waits for a reply.
    held_cut: Option<CutscenePlay>,
    /// Authored statements already delivered or skipped by the last named dialogue cut.
    cut_statements: Vec<(ObjectId, String, u32)>,
    /// Original and staged positions of a temporarily placed conversation participant.
    staged_partner: Option<(Vec3, Vec3)>,
    /// Explicit staged headtracks: actor, target, start and stop in the line.
    stage_headtracks: Vec<(ObjectId, ObjectId, f32, f32)>,
    /// Looping base poses supplied by the current embedded dialogue stage.
    stage_poses: HashMap<ObjectId, (Arc<AnimData>, f32)>,
    /// The shots the current line's cut still switches to (`Line::later_shots`), earliest first, and the seconds the
    /// line has played: a shot is taken when the clock reaches its start.
    later_shots: Vec<(f32, dragonage::cutscene::LineShot)>,
    line_clock: f32,
    /// The current line has pending speech or a dialogue-owned cut. Replies are hidden until it finishes.
    line_in_progress: bool,
    /// Embedded staging follows the line clock. A separately loaded CUT has its own clock,
    /// which can be held by a movie, seeked by Escape, or finished by a script.
    cut_end: Option<LineCutEnd>,
}

/// Runs a conversation's scripts through the world. The event is the speaker's dialogue event,
/// with the hero as the triggerer. A script's parameter is not passed.
struct Scripts<'w> {
    world: &'w mut World,
    area: &'w Area,
    npc: ObjectId,
    hero: ObjectId,
}

impl Scripts<'_> {
    fn run(&mut self, script: &str) -> bool {
        let event = Event::new(EventType::DIALOGUE, self.hero, self.npc).into_value();
        self.world.run_script(script, &event)
    }
}

impl ScriptCallbacks for Scripts<'_> {
    fn condition(&mut self, script: &str, _param: i64) -> bool {
        self.run(script)
    }

    fn action(&mut self, script: &str, _param: i64) {
        self.run(script);
    }

    fn plot_flags(&mut self) -> &mut PlotFlags {
        self.world.plot_flags_mut()
    }

    fn plot_flag(&mut self, guid: &str, flag: i64) -> bool {
        dragonage::script::funcs_plot::plot_flag_value(self.world, guid, flag)
    }

    fn plot_set(&mut self, guid: &str, flag: i64, value: bool) {
        dragonage::script::funcs_plot::signal_plot_set_by(
            self.world,
            guid,
            flag as i32,
            value as i32,
            Some(self.npc),
        );
    }

    /// A line with an embedded cutscene is shown: the cutscene starts for the talk's NPC (the conversation's owner,
    /// the object the engine's cut keeps as its owner). The talk waits for it: the screen, the replies and the
    /// automatic answers are held while a cutscene plays (see `Play::cutscene`).
    fn line_cutscene(&mut self, line: &Line) {
        if !self.world.line_cuts() {
            return;
        }
        let cut = &line.cut_resref;
        let stage = if line.stage_at_location == 0 && !line.stage_name.is_empty() {
            self.area
                .stages
                .iter()
                .find(|stage| stage.active && stage.tag.eq_ignore_ascii_case(&line.stage_name))
        } else {
            None
        };
        let started = self.world.start_line_cutscene_resref(cut, self.npc, stage);
        if started {
            println!("[talk] cutscene {cut}");
        } else {
            println!("[talk] cutscene {cut} is not in the install: the line plays without it");
        }
    }

    fn set_active(&mut self, tag: &str, active: bool) {
        let ids = self.world.objects_with_tag(tag).to_vec();
        for id in ids {
            if let Some(object) = self.world.object_mut(id) {
                object.active = active;
                if object.object_type & dragonage::world::object_type::CREATURE != 0 {
                    object.static_creature = !active;
                }
            }
        }
    }
}

/// The conversation screen while a talk runs. The screen reads its responses as a list of
/// `Conversation.Responses.<i>` values, counted from index 0.
struct Dialogue {
    screens: GuiManager,
    /// How many of the screen's messages have been read.
    seen: usize,
    /// How many responses the screen was last given.
    shown: usize,
    /// Whether the screen shows its continue instead of responses. As the movie decides it, a line
    /// with no responses, or with one response whose text is empty, has the continue.
    continues: bool,
    /// Whether a pointer press began on this response page.
    pressed: bool,
    /// Counts the lines shown, so the screen reads its responses again for each one.
    serial: u32,
}

/// The view of a frame, for culling and for distance: the frustum and the camera's eye.
struct View {
    frustum: Frustum,
    view_proj: Mat4,
    eye: Vec3,
}

/// Metres from the eye within which a posed model is sampled every frame. Beyond it and up to
/// [`MID_POSE`] it is sampled every second frame, and beyond that every fourth.
const NEAR_POSE: f32 = 25.0;
const MID_POSE: f32 = 60.0;

/// An object of the area and where its models are in the scene.
/// A placeable's box for the walk planner and sight: object, min and max corners, whether it
/// blocks, and whether it is a door.
type PlaceableBox = (
    ObjectId,
    [f32; 3],
    [f32; 3],
    bool,
    bool,
    Option<dragonage::physics::PlaceableShape>,
);

struct Tracked {
    /// True when the authored model consists only of subpixel proxy geometry.
    tiny_proxy: bool,
    /// Appearance supplies a visual effect for this microscopic proxy.
    appearance_crust: bool,
    height: Option<f32>,
    object: ObjectId,
    kind: InstanceKind,
    /// Each draw, with its transform relative to the placement the models were built with.
    draws: Vec<(usize, Mat4)>,
    /// The poses of its skinned models, as indices of `Scene::poses`.
    poses: Vec<usize>,
    /// The model transform last written to the draws, so unchanged objects are not rewritten.
    last: Option<Mat4>,
    /// How far a creature is into its walk or run: idle blended into locomotion while it moves.
    loco: Loco,
    /// The animation trees of a creature, and its weapons: the draws in the hand and the copies
    /// sheathed on the back or hip (a creature shows one set, see `drawn`).
    trees: CreatureTrees,
    wielded: Vec<usize>,
    sheathed: Vec<usize>,
    /// The hand slot of each weapon draw (see `area_scene::Instance::weapon_slots`).
    weapon_slots: Vec<(usize, u32)>,
    /// The crust hooks of its weapons' models (see `creature_model::WeaponHooks`).
    weapon_hooks: Vec<crate::creature_model::WeaponHooks>,
    /// Whether the weapons in the hands are shown (else the sheathed copies are).
    drawn: bool,
    /// A draw or sheathe under way: the time the weapons change hands, and what they change to.
    swap: Option<(f32, bool)>,
    /// The clip of the combat stance, kept while it blends in and out (see `stance`).
    ready: Option<Arc<AnimData>>,
    /// Whether the creature is meant to stand in its combat stance.
    ready_on: bool,
    /// How much of the stance is over the idle, 0 to 1: it blends in over [`BLEND_SECONDS`] when a
    /// fight starts and out when it ends, so the idle is not swapped for the stance in one frame.
    stance: f32,
    /// The walk and run clips of its movement tree.
    gait: Gait,
    /// Whether its skeleton has eyelid bones, so the idle blink plays on it (see `anim::blink_layer`).
    blink: bool,
}

/// An animation state playing over a creature's idle (a swing, a hit, a death, a cast): the clips
/// in turn, each at its speed, then the clip it holds (a death loop) or none.
struct Acting {
    /// This state is a weapon swing, rather than an idle, hit reaction or cast.
    weapon_swing: bool,
    /// Seconds from the start of the full action to the bow release, after playback scaling.
    bow_string_release: Option<f32>,
    /// A restored ambient loop yields to subsequent movement or animation commands.
    saved_loop: bool,
    /// A line gesture can be reset to idle at its authored RevertAnim boundary.
    dialogue: bool,
    start: f32,
    segments: Vec<(Arc<AnimData>, f32)>,
    /// The clip played in a loop once the segments are over. With none, a death holds the last
    /// pose (`hold`) and anything else ends.
    after: Option<Arc<AnimData>>,
    hold: bool,
    /// Whether this is a death: its root moves the body to the lying pose (see `anim::layer_job`).
    dying: bool,
    /// The pose of the state this one replaced when it began: its clip, the time in it, its
    /// weight, and the play time it was replaced at. It is held and faded out over [`ACT_FADE`],
    /// so a swing cut short by a hit does not snap to the idle.
    from: Option<Replaced>,
}

/// The pose of a replaced state, frozen at the time it was replaced (see [`Acting::from`]).
#[derive(Clone)]
struct Replaced {
    clip: Arc<AnimData>,
    time: f32,
    weight: f32,
    since: f32,
    dialogue: bool,
}

/// Seconds a state takes to blend in, and out at its end.
const ACT_FADE: f32 = 0.12;

impl Acting {
    fn new(start: f32, segments: Vec<(Arc<AnimData>, f32)>) -> Acting {
        Acting {
            weapon_swing: false,
            bow_string_release: None,
            saved_loop: false,
            dialogue: false,
            start,
            segments,
            after: None,
            hold: false,
            dying: false,
            from: None,
        }
    }

    /// The replaced state's pose at play time `now`, fading out over [`ACT_FADE`] from when it
    /// was replaced. None once it has faded.
    fn fading(&self, now: f32) -> Option<(Arc<AnimData>, f32, f32)> {
        let from = self.from.as_ref()?;
        let fade = 1.0 - ((now - from.since).max(0.0) / ACT_FADE);
        (fade > 0.0).then(|| (Arc::clone(&from.clip), from.time, from.weight * fade))
    }

    fn total(&self) -> f32 {
        self.segments
            .iter()
            .map(|(clip, speed)| clip.duration / speed.max(0.05))
            .sum()
    }

    /// The clip, its time and its weight at time `now`. `None` once it is over.
    fn at(&self, now: f32) -> Option<(Arc<AnimData>, f32, f32)> {
        let rel = (now - self.start).max(0.0);
        let total = self.total();
        let fade_in = (rel / ACT_FADE).min(1.0);
        if rel < total {
            let mut left = rel;
            for (i, (clip, speed)) in self.segments.iter().enumerate() {
                let length = clip.duration / speed.max(0.05);
                if left < length {
                    let last = i + 1 == self.segments.len();
                    let out = if last && self.after.is_none() && !self.hold {
                        ((total - rel) / ACT_FADE).min(1.0)
                    } else {
                        1.0
                    };
                    return Some((Arc::clone(clip), left * speed, fade_in.min(out)));
                }
                left -= length;
            }
        }
        if let Some(after) = &self.after {
            return Some((Arc::clone(after), wrap(rel - total, after.duration), 1.0));
        }
        if self.hold {
            let (clip, _) = self.segments.last()?;
            return Some((Arc::clone(clip), clip.duration, 1.0));
        }
        None
    }

    fn over(&self, now: f32) -> bool {
        self.after.is_none() && !self.hold && now - self.start >= self.total()
    }
}

/// The locomotion state of a creature, the hero included.
#[derive(Clone, Copy)]
struct MovementSample {
    position: [f32; 3],
    orientation: [f32; 4],
}

impl MovementSample {
    fn of(object: &dragonage::world::Object) -> Self {
        Self {
            position: object.position,
            orientation: object.orientation,
        }
    }

    fn between(self, current: Self, fraction: f32) -> Self {
        let before = Vec3::from(self.position);
        let after = Vec3::from(current.position);
        // A placement, snap across floors or area transition must take effect immediately.
        let distance = before.distance(after);
        if !(1e-5..0.65).contains(&distance) || fraction >= 1.0 {
            return current;
        }
        let start = glam::Quat::from_array(self.orientation).normalize();
        let end = glam::Quat::from_array(current.orientation).normalize();
        Self {
            position: before.lerp(after, fraction).to_array(),
            orientation: if start.is_finite() && end.is_finite() {
                start.slerp(end, fraction).to_array()
            } else {
                current.orientation
            },
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Loco {
    left_step: bool,
    last: Option<Vec3>,
    /// The last simulation interval, for presenting motion at the display frame rate.
    step: Option<(MovementSample, MovementSample)>,
    /// 0 is the idle, 1 the walk or run.
    blend: f32,
    /// Metres walked, which sets the phase of the cycle.
    travelled: f32,
    running: bool,
    /// The play time until which the creature counts as moving. The world steps at 30 Hz and the
    /// window draws at 60, so a creature's position changes on every other frame: moving is judged
    /// over this short grace, not frame by frame.
    moving_until: f32,
    /// The sound material under the feet (`creature+0xb6c`, low nibble): the last floor the downward query found, 0
    /// before any (see [`anim_events::sticky_surface`]).
    surface: u32,
    /// The play time of the last footstep sound that played, walk and run each (`creature+0x940`, `+0x944`).
    last_step: [Option<f32>; 2],
}

impl Loco {
    fn present(&self, current: MovementSample, fraction: f32) -> MovementSample {
        self.step
            .filter(|(_, after)| after.position == current.position && after.orientation == current.orientation)
            .map_or(current, |(before, _)| before.between(current, fraction))
    }

    /// Record the creature's position `here` at play time `now`. Returns the distance moved since
    /// the last call and whether the creature is moving (see `moving_until`).
    fn observe(&mut self, here: Vec3, now: f32) -> (f32, bool) {
        let moved = self.last.map_or(0.0, |last| (here - last).length());
        self.last = Some(here);
        self.travelled += moved;
        if moved > 1e-4 {
            self.moving_until = now + MOVE_GRACE;
        }
        (moved, now < self.moving_until)
    }
}

/// The walk and run clips of a creature, from its movement tree (`walkf` and `runf`), and the speeds
/// those clips were made for. A creature whose tree has no such states walks and runs with the
/// hero's clips (`Locomotion`).
#[derive(Clone, Default)]
struct Gait {
    walk: Option<Arc<AnimData>>,
    run: Option<Arc<AnimData>>,
    walk_contacts: Vec<f32>,
    run_contacts: Vec<f32>,
    /// Metres a second, from the appearance row; 0 when the row has none.
    walk_speed: f32,
    run_speed: f32,
}

impl Tracked {
    /// Whether the object moves with its position. Waypoints are markers, drawn where they are.
    fn moves(&self) -> bool {
        !matches!(self.kind, InstanceKind::Waypoint(_))
    }
}

/// The hero's animation clips besides the idle: the walk and the run.
struct Locomotion {
    walk: Arc<AnimData>,
    run: Arc<AnimData>,
    walk_contacts: Vec<f32>,
    run_contacts: Vec<f32>,
}

/// A track plan of the layered or ambient palettes, kept with the animation and the clip it was made for (see
/// `Play::layer_plans`).
type LayerPlan = (Arc<Animation>, Arc<AnimData>, Arc<SkinPlan>);

/// The playable area and the controller of its hero.
pub struct Play {
    motion: motion::Motion,
    rm: Arc<ResMan>,
    placeable_sets: crate::anim_events::PlaceableSets,
    /// The resource names the GUI movies resolve their strings with.
    names: Vec<(String, u16)>,
    campaign: Campaign,
    world: World,
    audio: Option<AppAudio>,
    area: Area,
    /// The hero's creature, whose models are rebuilt in each area. None: the player blueprint.
    hero_creature: Option<Creature>,
    /// The HUD over the view (portraits, quick bar, minimap), fed from the world each frame.
    hud: Option<GuiManager>,
    hud_area: HudArea,
    hud_feed: HudFeed,
    /// The facial animation of the creatures that speak a line.
    face: FaceDriver,
    /// Whether the HUD is drawn (H toggles it). It is also hidden in conversations and cutscenes.
    pub hud_shown: bool,
    /// A debug fly camera in place of the follow camera: the host moves the camera itself.
    pub free_camera: bool,
    /// Recorded camera for a scripted comparison. Gameplay input continues normally.
    reference_camera: Option<Camera>,
    tracked: Vec<Tracked>,
    /// The boxes of the placeables, which block the conversation camera's sight. The area's
    /// collision has no placeables.
    props: Vec<Aabb>,
    /// The conversation camera's shot as it is now, while it moves to a new one. None while it
    /// is the hero's orbit.
    view: Option<Shot>,
    /// The hero's object, and the poses of its models in the scene.
    hero: ObjectId,
    /// The followers whose models the scene has, in the order of `InstanceKind::Follower`.
    followers: Vec<ObjectId>,
    /// The appearance rows the scene's creatures were built with (a shape change gives the hero one, `SetAppearanceType`).
    shown_appearances: Appearances,
    /// What the scene's models wear when the scene was built (see `scene_equipment`); None before a scene is built. A change
    /// of gear (an equip, a switch of the weapon set) builds the party's models again.
    shown_worn: Option<SceneEquipment>,
    /// The animation states of the trees, and the ones playing over the idles.
    anim: Library,
    /// The footstep and weapon impact sounds of the animations (see [`crate::anim_events`]).
    sounds: Sounds,
    acting: HashMap<ObjectId, Acting>,
    /// Seconds of the window's clock, as the last frame gave them.
    elapsed: f32,
    /// The hostile the hero keeps attacking (set by a click on it, cleared by any other order).
    attacking: Option<ObjectId>,
    /// The hostile the target keys selected (`cycle_target`): the ability's target while the hero is not attacking.
    selected: Option<ObjectId>,
    /// The camera's view and projection of the last frame, for the target keys' on-screen test (`cycle_target`).
    target_view: Mat4,
    /// The scripted `attack TAG` order: when the target dies, the nearest hostile creature whose tag starts with
    /// this goes next (a player who keeps clicking on the next rat). Cleared by any other order.
    attack_prefix: Option<String>,
    /// The scene's palette as the GPU holds it. Only the matrices that change are uploaded.
    mirror: Vec<Bone>,
    /// The frame each pose was last sampled, if it has been.
    posed_at: Vec<Option<u64>>,
    /// Scratch for sampling: the world matrices of a skeleton, the poses due this frame, and the
    /// first bone of each animation sampled this frame, keyed by the animation's address.
    scratch: Vec<Bone>,
    due: Vec<usize>,
    sampled: HashMap<usize, usize>,
    locomotion: Locomotion,
    /// The clips of the animations creatures play for their commands (ambient idles).
    ambient: crate::ambient_play::AmbientAnims,
    /// The idle blink of the eyelid bones (`mh_o.eyelids`), an always-on overlay on every creature
    /// with eyelid bones. None if the archive lacks the clip.
    blink: Option<Arc<AnimData>>,
    /// The blink of each face actor (`humanmale` ...): the timing of `blink` at the amplitude of the
    /// actor's `Blink` node (see `face::facefx_blink_clip`). A creature whose actor has none takes `blink`.
    blinks: HashMap<String, Arc<AnimData>>,
    /// The track plans of the layered and ambient palettes, by the addresses of an animation and a clip (see
    /// `anim::Play::plan_of`). Cleared with the area.
    layer_plans: HashMap<(usize, usize), LayerPlan>,
    /// The visual effects in play and the area's emitters, see [`crate::vfx_play`].
    vfx: crate::vfx_play::VfxPlay,
    sky: Vec<Sky>,
    sky_radius: f32,
    picker: Option<Picker>,
    /// The object under the cursor: an index of `tracked`.
    hover: Option<usize>,
    hover_fallback: Option<usize>,
    /// The cursor the pointer shows, by its file's name (see [`crate::cursor::SHOWN`]), decided each frame.
    pointer: &'static str,
    /// The object last shown as highlighted, and the draws that were highlighted for it. The
    /// draws are kept (not looked up again through `tracked`), so the highlight is always cleared
    /// from the draws it was set on, even after `tracked` has been rebuilt.
    hover_shown: Option<usize>,
    hover_draws: Vec<usize>,
    /// The draws lit by the loot shimmer's pulse (`GameOptions.LootShimmer`, see `update_loot_shimmer`).
    shimmer_draws: Vec<usize>,
    /// The cycled target (`selected`) shown as highlighted, and its draws (pass 54: the target keys had no mark on the
    /// creature; the hover highlight is the port's only one, so the target takes it too). See `update_highlight`.
    target_shown: Option<ObjectId>,
    target_draws: Vec<usize>,
    /// The frame of the last hover pick (see `HOVER_FRAMES`).
    hover_frame: Option<u64>,
    cursor: Option<(f64, f64)>,
    press: Option<(f64, f64)>,
    orbit_from: Option<(f64, f64)>,
    clicks: Vec<input::WorldClick>,
    right_press: Option<(f64, f64)>,
    selection_drag: bool,
    left_on_hud: bool,
    selection_overlay: Option<crate::cutscene_play::Fader>,
    /// A right press went to a HUD button (its release goes there too, and the camera does not orbit).
    right_on_hud: bool,
    /// The quickbar was told a drag of a book screen is on (see `Play::sync_drag`).
    hud_drag: bool,
    /// The quickbar carries an ability a drop displaced (see `Play::sync_drag`).
    bar_holds: bool,
    /// A left press the navbar took over a book screen: its release is the navbar's too (see `bar_over_book`).
    bar_press: bool,
    /// A left press on a quickbar slot while a book screen is open: its release is the quickbar's too (a click uses the slot).
    slot_press: bool,
    /// The ability waiting for a target: set when the leader's ability has no target in reach, and the
    /// next click on a creature gives it one (a right click or Escape cancels). See `hud::target_click`.
    targeting: Option<i32>,
    /// A script's RequestTarget awaits a valid point or object for its callback.
    script_target: Option<input::ScriptTarget>,
    /// The scene draw of the aiming preview (the marker after the waypoints, see `area_scene`), if the scene has one.
    aim_draw: Option<usize>,
    preview: Option<viewer::particles::ParticleBatch>,
    /// The size of the view, in pixels.
    size: (u32, u32),
    /// Physical pixels per logical display pixel, used for HUD layout.
    hud_scale: f64,
    /// Set the heading behind the hero at the first follow (`ORIGINS_CAM=behind,...`).
    behind_pending: bool,
    yaw: f32,
    pitch: f32,
    distance: f32,
    /// The fraction of the camera distance the walls leave (1: all of it), smoothed over the
    /// frames (`Play::follow`).
    camera_clearance: f32,
    /// The arrow keys' pan of the camera's look point, from the hero's position (zero: the hero is in the centre).
    pan: Vec3,
    /// ToggleRunWalk: whether the party's orders run by default (Shift does the other, see `input::runs`).
    run_default: bool,
    keys: HashSet<KeyCode>,
    /// The ground direction of the walk that the held W/A/S/D keys ordered (`steer`), None when the last order
    /// was not a key walk.
    steer_heading: Option<Vec3>,
    choices: VecDeque<usize>,
    /// Replies the script asked for by string ref (`reply STRREF`), each taken at the next menu that offers it. Menus
    /// that do not offer the waiting reply are answered as before (`auto`), so the conversation goes on.
    pending_replies: VecDeque<talk::PendingReply>,
    /// The owner and kind of the script's dialog box on screen, for the POPUP_RESULT event when it is answered
    /// The movie that was on top of the screen stack last frame (the tutorial's screen events, `note_training_screen`).
    last_top_movie: Option<String>,
    /// Conversations are answered by their first reply (`auto`), a second apart.
    auto_talk: bool,
    /// HARNESS ONLY: `play autofight R` (see `Op::Autofight`): the reach in metres, None when off.
    autofight: Option<f32>,
    /// HARNESS ONLY: the Attack autofight watches (its target, the hero's impact count and the time it last changed).
    autofight_watch: Option<(ObjectId, usize, std::time::Duration)>,
    /// HARNESS ONLY: the hostile autofight last ordered the hero onto (kept while it is in reach).
    autofight_last: Option<ObjectId>,
    /// HARNESS ONLY: hostiles whose Attack ended with no route, with the time until which autofight leaves them alone
    /// (a click on a hostile that cannot be reached does nothing, and the player turns to something else), and the
    /// address of the failed command handled last.
    autofight_skip: Vec<(ObjectId, std::time::Duration)>,
    autofight_failed_seen: usize,
    /// HARNESS ONLY: the ability autofight queued last (its command, the ability, the target), read once the command ends,
    /// and the abilities that made no progress on a target (held for a while, see `combat::Unready`).
    autofight_try: Option<(Handle, i32, ObjectId, combat::Measure)>,
    autofight_unready: Vec<combat::Unready>,
    /// HARNESS ONLY: when autofight last tried one of the hero's abilities, and last drank a poultice.
    autofight_cast_at: Option<std::time::Duration>,
    autofight_drink_at: Option<std::time::Duration>,
    /// HARNESS ONLY: when autofight last drank a poultice (the heal is still coming), and until when it holds its
    /// orders for a fall back.
    autofight_drunk_at: Option<std::time::Duration>,
    autofight_retreat_until: Option<std::time::Duration>,
    /// HARNESS ONLY: when autofight last had a companion drink a poultice (the heal is still coming), per member.
    autofight_member_drunk: Vec<(ObjectId, std::time::Duration)>,
    /// Time since the auto policy last answered, in seconds.
    auto_clock: f32,
    /// The conversation's input lock (`this+0x258` of the exe's conversation object): the update (`0x68ddd0`) counts it
    /// down by the frame time; a reply click (`0x68d050`) and the continue action (`0x68dc10`) are ignored while it is
    /// above 0. A voice-over's end that auto-selects a lone empty reply sets it to 1 s.
    reply_lock: f32,
    /// The point the last order walked to, and the doors `auto` has used for it: a failed walk
    /// (a closed door stops it at the door's face) uses the nearest door it has not used for this
    /// goal, and walks on. The list is cleared when another goal is ordered or the goal is reached.
    auto_goal: Option<[f32; 3]>,
    auto_doors: Vec<ObjectId>,
    /// Seconds until the walk to `auto_goal` is ordered again, after a door was used.
    auto_again: Option<f32>,
    arrival: Option<Arrival>,
    talk: Option<Talk>,
    /// Conversations scripts began while another talk ran: the NPC and the resref, in order. Each
    /// starts when the talk before it ends. Cleared by an area change.
    pending_talks: frame::TalkQueue,
    /// `ShowStartMenu` was called: the game goes back to the start menu (`take_back_to_menu`). Some(true) waits for
    /// the credits it opened first (the argument 1) to be closed.
    start_menu: Option<bool>,
    /// The ambient conversations playing: lines said over the speakers' heads while the game goes on (see
    /// [`talk::AmbientTalk`]). Cleared by an area change.
    ambient_talks: Vec<talk::AmbientTalk>,
    ambient_look: talk_look::AmbientLook,
    dialogue_look: talk_look::AmbientLook,
    dialogue_eye_contact: bool,
    /// The cutscene the world is playing, while one plays (see [`crate::cutscene_play`]).
    cutscene: Option<CutscenePlay>,
    /// Last cinematic picture while the next frame is being prepared.
    movie_handoff: Option<crate::video::FrozenPicture>,
    /// The cutscene movie (letterbox and subtitles), made by the first cutscene and kept for the next.
    subtitles: Option<Subtitles>,
    /// The conversation screen, made by the first talk and kept for the next. None while no
    /// talk has opened it, or when it failed to open (the talk then goes to the console only).
    dialogue: Option<Dialogue>,
    /// The GUI screens over the world (the Escape menu, the screens the UI routines open), made when
    /// first opened. See [`crate::screens`].
    game_screens: Option<GameScreens>,
    /// Whether the death screen was opened for the party's present death. Cleared when a member is alive
    /// again, so the screen opens once per wipe (see [`Play::screens_frame`]).
    death_shown: bool,
    /// The floaty messages on screen, drawn by the HUD's floaty layer (see [`crate::screens::floaty`]).
    floaties: Floaties,
    /// The camera's eye at the last frame, for the floaty range test (`DisplayFloatyMessage` is dropped when its
    /// object is out of range of the camera). None until the first frame: every floaty is in range then.
    camera_eye: Option<Vec3>,
    /// The critical hit's screen shake, moved onto the camera each frame (see [`crate::screen_shake`]).
    shake: ScreenShake,
    /// The inventory screen (the `I` key, OpenInventory), fed and answered each frame. See [`crate::screens::inventory`].
    inventory: Inventory,
    /// The store screen (OpenStore). See [`crate::screens::store`].
    shop: Shop,
    /// The crafting screen (ShowCraftingGUI). See [`crate::screens::crafting`].
    crafting: Crafting,
    /// The chanters' board (ShowChantersGUI). See [`crate::screens::chanters`].
    chanters: Chanters,
    /// The item upgrade screen (OpenItemUpgradeGUI). See [`crate::screens::itemupgrade`].
    itemupgrade: ItemUpgrade,
    /// The party picker (`ShowPartyPickerGUI`), open over the world while it is on display.
    party_picker: PartyPicker,
    /// The left clicks that fell on no button of the party picker's screen: a click on a creature in the 3D view puts
    /// that candidate in the party (`SelectPartyMemberUnderCursor`). Taken in the frame's picking.
    picker_clicks: Vec<(f64, f64)>,
    /// A trip from the world map is under way: its area is entered by the travel scripts (see `Play::travel`), and
    /// WORLDMAP_POST_TRANSITION fires when the area is built.
    travelling: bool,
    /// The area and waypoint of a trip that an encounter interrupted: the trip resumes there when the encounter
    /// completes (`WorldMapCompleteRandomEncounter`).
    trip_resume: Option<(String, String, TravelPath)>,
    travel_rng: u32,
    /// HARNESS ONLY: the `travel-resolve` op's encounter in progress (see `Play::travel_resolve_step`).
    travel_resolve: Option<transition::TravelResolve>,
    /// HARNESS ONLY: consecutive calm frames seen by `calm` (see `Op::Calm`).
    calm_frames: u32,
    /// A trip out of a camp that waits for the party picker to close (see `travel`).
    camp_trip: Option<(String, String)>,
    /// The trip a pin click starts with its trail on the map, until the trail ends (see `Trail`).
    trail: Option<Trail>,
    /// The `play pick` orders not yet applied: a tag to select, and a tag to unselect first (see `queue_pick`).
    picker_picks: Vec<(String, Option<String>)>,
    /// The candidates the picker's scene posed (pass 796), put back to their own animation when the picker closes.
    picker_posed: Vec<ObjectId>,
    /// A scripted press on the conversation screen, whose release is the next frame's.
    dialogue_release: Option<(f64, f64)>,
    /// A press on a HUD button (the portraits, the quickbar), whose release is the next frame's.
    hud_release: Option<(f64, f64)>,
    /// The atlases of the GUI and the renderer of its movies, made when the screen first draws.
    images: Option<GameImages>,
    gui: Option<GuiRenderer>,
    /// An area transition the script asked for: the area resref and the waypoint tag. Loaded on
    /// the frame after the loading screen.
    pending_switch: Option<(String, String)>,
    /// Frames the loading screen is still held before `pending_switch` is built (pass 641: the exe's area-transition
    /// mode pushes the screen in its first tick and builds the area in its third; [`LOADING_HOLD_FRAMES`]).
    switch_hold: u32,
    /// The cutscene's own creatures, made for its actors no object of the area drives, once the
    /// cutscene is about to begin (see `cutscene_frame`). None until then.
    cutscene_owned: Option<Vec<ObjectId>>,
    cutscene_props: Vec<crate::area_scene::CutsceneProp>,
    /// The scene of a new area, for the window to upload.
    pending_scene: Option<Scene>,
    /// The draws of each room's models by `EnvRoomID`, and the fog of war each room shows now (see `update_room_fog`).
    room_draws: Vec<(i32, Vec<usize>)>,
    room_fog: HashMap<i32, f32>,
    loading: bool,
    gpu_setup: bool,
    /// Area-file creatures removed by a save restore have no world object to drive their draws.
    orphan_draws: Vec<usize>,
    script: VecDeque<(u64, Op)>,
    frame: u64,
    accumulator: f32,
    /// The player paused the game with Space (`TogglePause`): the world is not stepped, and the floaty layer shows its
    /// PAUSED border and text from `Client.Paused`, with this as `Client.UserPaused` (see [`Play::game_paused`],
    /// `Floaties::pause`).
    user_paused: bool,
    /// HARNESS ONLY (`hovertag`): an object the world tooltip shows although no pointer rests on it.
    pub(super) hover_pinned: Option<ObjectId>,
    /// The party holds its ground (`ToggleHoldParty`, H): each follower's `FollowPartyLeader` from before the hold, put
    /// back when the hold ends. None when the party follows.
    held: Option<Vec<(ObjectId, i32)>>,
    updates: u32,
    update_time: f64,
}

/// What [`Play::new`] needs: the entered world, the area and its built scene, and the hero.
pub struct Setup {
    pub rm: Arc<ResMan>,
    pub campaign: Campaign,
    pub world: World,
    pub area: Area,
    pub scene: AreaScene,
    pub hero: ObjectId,
    pub audio: Option<AppAudio>,
    pub script: Vec<(u64, Op)>,
    /// The GUI's resource names, for the HUD.
    pub names: Vec<(String, u16)>,
    /// The entry waypoint for a new session (empty uses the area's start). A restored party already has its positions.
    pub waypoint: Option<String>,
    /// The hero's creature, if it is not the player blueprint.
    pub hero_creature: Option<Creature>,
    /// Whether the HUD is built.
    pub hud: bool,
}

impl Play {
    pub(crate) fn set_hud_scale(&mut self, scale: f64) {
        let scale = if scale.is_finite() { scale.max(1.0) } else { 1.0 };
        if self.hud_scale != scale {
            self.hud_scale = scale;
            if let Some(hud) = self.hud.as_mut() {
                hud.set_viewport_scale(self.size, scale);
            }
        }
    }

    /// The play host for `setup`, and the scene to show first.
    pub fn new(setup: Setup) -> Result<(Play, Scene)> {
        let Setup {
            rm,
            campaign,
            world,
            area,
            scene,
            hero,
            audio,
            script,
            names,
            waypoint,
            hero_creature,
            hud,
        } = setup;
        // `DAO_SCRIPT_SEED` (the harness) restarts the scripts' Random, so a scenario rolls its random encounters
        // differently per seed; unset, the generator keeps its fixed start (the runs are repeatable).
        let mut world = world;
        if let Some(seed) = std::env::var("DAO_SCRIPT_SEED")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            dragonage::script::funcs_state::seed_script_random(&mut world, seed);
        }
        let locomotion = Locomotion {
            walk: Arc::new(assets::load_anim(&rm, "cmov.walkf").context("the walk animation")?),
            run: Arc::new(assets::load_anim(&rm, "cmov.runf").context("the run animation")?),
            walk_contacts: crate::combat_anim::foot_contacts(&rm, "cmov.walkf"),
            run_contacts: crate::combat_anim::foot_contacts(&rm, "cmov.runf"),
        };
        // `ORIGINS_NO_BLINK=1` (harness): no eyelid overlay, to see the lids' own pose.
        let blink = if std::env::var_os("ORIGINS_NO_BLINK").is_some() {
            None
        } else {
            assets::load_anim(&rm, "mh_o.eyelids").ok().map(Arc::new)
        };
        // `ORIGINS_BLINK_RAW=1` (harness): the install's idle clip as it is, at its own amplitude.
        let blinks = blink
            .as_deref()
            .filter(|_| std::env::var_os("ORIGINS_BLINK_RAW").is_none())
            .map(|timing| crate::face::blink_clips(&world, timing))
            .unwrap_or_default();
        let far = Camera::orbit(Vec3::ZERO, 0.0, 0.0, DEFAULT_DISTANCE, FAR_RADIUS).far;
        let hud_area = HudArea::new(&rm, &area);
        let mut world = world;
        // A scripted run (`--menu-script`) answers a talk on frames the script counted, so the cutscenes of a talk's lines
        // (`play linecuts on`) are off in it unless the script asks for them
        if !script.is_empty() {
            world.set_line_cuts(false);
        }
        let mut hud_feed = HudFeed::default();
        let hud = hud
            .then(|| crate::hud::build(&rm, &names, &mut world, &hud_area, &mut hud_feed))
            .flatten();
        let anim = Library::new(Arc::clone(&rm));
        let ambient_look = talk_look::AmbientLook::new(&rm);
        let dialogue_look = talk_look::AmbientLook::dialogue(&rm);
        let dialogue_eye_contact =
            !std::env::var("ORIGINS_DIAGNOSTIC_NO_DIALOGUE_GAZE").is_ok_and(|v| v == "1");
        let sounds = Sounds::new(&rm);
        let mut play = Play {
            rm,
            placeable_sets: Default::default(),
            names,
            campaign,
            world,
            audio,
            area,
            hero_creature,
            hud,
            hud_area,
            hud_feed,
            face: FaceDriver::default(),
            hud_shown: std::env::var_os("ORIGINS_NO_HUD").is_none(),
            free_camera: false,
            reference_camera: None,
            tracked: Vec::new(),
            props: Vec::new(),
            view: None,
            hero,
            followers: Vec::new(),
            shown_appearances: Appearances::default(),
            shown_worn: None,
            anim,
            sounds,
            acting: HashMap::default(),
            elapsed: 0.0,
            attacking: None,
            selected: None,
            target_view: Mat4::IDENTITY,
            attack_prefix: None,
            mirror: Vec::new(),
            posed_at: Vec::new(),
            scratch: Vec::new(),
            due: Vec::new(),
            sampled: HashMap::default(),
            locomotion,
            ambient: Default::default(),
            blink,
            blinks,
            layer_plans: HashMap::default(),
            sky: Vec::new(),
            sky_radius: far * 0.8,
            picker: None,
            hover: None,
            hover_fallback: None,
            pointer: "standard",
            hover_shown: None,
            hover_draws: Vec::new(),
            shimmer_draws: Vec::new(),
            target_shown: None,
            target_draws: Vec::new(),
            hover_frame: None,
            cursor: None,
            press: None,
            orbit_from: None,
            clicks: Vec::new(),
            right_press: None,
            selection_drag: false,
            left_on_hud: false,
            selection_overlay: None,
            right_on_hud: false,
            hud_drag: false,
            bar_holds: false,
            bar_press: false,
            slot_press: false,
            targeting: None,
            script_target: None,
            aim_draw: None,
            preview: None,
            motion: motion::Motion::default(),
            size: (1024, 768),
            hud_scale: 1.0,
            behind_pending: start_camera().3,
            yaw: start_camera().0,
            pitch: start_camera().1,
            distance: start_camera().2,
            camera_clearance: 1.0,
            pan: Vec3::ZERO,
            run_default: true,
            keys: HashSet::default(),
            steer_heading: None,
            choices: VecDeque::new(),
            pending_replies: VecDeque::new(),
            last_top_movie: None,
            auto_talk: false,
            autofight: None,
            autofight_watch: None,
            autofight_last: None,
            autofight_skip: Vec::new(),
            autofight_failed_seen: 0,
            autofight_try: None,
            autofight_unready: Vec::new(),
            autofight_cast_at: None,
            autofight_drink_at: None,
            autofight_drunk_at: None,
            autofight_retreat_until: None,
            autofight_member_drunk: Vec::new(),
            auto_clock: 0.0,
            reply_lock: 0.0,
            auto_goal: None,
            auto_doors: Vec::new(),
            auto_again: None,
            arrival: None,
            talk: None,
            pending_talks: frame::TalkQueue::default(),
            start_menu: None,
            ambient_talks: Vec::new(),
            ambient_look,
            dialogue_look,
            dialogue_eye_contact,
            cutscene: None,
            movie_handoff: None,
            subtitles: None,
            dialogue: None,
            game_screens: None,
            death_shown: false,
            floaties: Floaties::default(),
            camera_eye: None,
            shake: ScreenShake::default(),
            inventory: Inventory::default(),
            shop: Shop::default(),
            crafting: Crafting::default(),
            chanters: Chanters::default(),
            itemupgrade: ItemUpgrade::default(),
            party_picker: PartyPicker::default(),
            picker_clicks: Vec::new(),
            travelling: false,
            trip_resume: None,
            travel_rng: std::env::var("DAO_SCRIPT_SEED")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(1),
            travel_resolve: None,
            camp_trip: None,
            trail: None,
            picker_picks: Vec::new(),
            picker_posed: Vec::new(),
            dialogue_release: None,
            hud_release: None,
            images: None,
            gui: None,
            pending_switch: None,
            switch_hold: 0,
            calm_frames: 0,
            cutscene_owned: None,
            cutscene_props: Vec::new(),
            pending_scene: None,
            room_draws: Vec::new(),
            room_fog: HashMap::default(),
            vfx: Default::default(),
            loading: false,
            gpu_setup: true,
            orphan_draws: Vec::new(),
            script: script.into(),
            frame: 0,
            accumulator: 0.0,
            user_paused: false,
            hover_pinned: None,
            held: None,
            updates: 0,
            update_time: 0.0,
        };
        play.shown_worn = Some(play.scene_equipment());
        play.adopt(scene, waypoint.as_deref(), false);
        let first = play.pending_scene.take().context("the area has no scene")?;
        Ok((play, first))
    }

    /// The tracked objects of an area: the world's objects of each kind, in the area's order,
    /// with the draws and poses the scene gives each instance.
    fn track(&mut self, instances: &[Instance], scene: &Scene) -> Vec<Tracked> {
        self.orphan_draws.clear();
        let objects = self.world.area_instances();
        let of_type = |ty: u32| -> Vec<ObjectId> {
            objects
                .iter()
                .copied()
                .filter(|&id| self.world.object(id).is_some_and(|o| o.object_type == ty))
                .collect()
        };
        let waypoints = of_type(object_type::WAYPOINT);
        let placeables = of_type(object_type::PLACEABLE);
        let creatures = of_type(object_type::CREATURE);

        let mut tracked = Vec::new();
        let appearance_rm = self.rm.clone();
        let mut appearance_sheets = crate::area_scene::Sheets::new(&appearance_rm);
        for instance in instances {
            let object = match instance.kind {
                InstanceKind::Waypoint(k) => waypoints.get(k).copied(),
                InstanceKind::Placeable(k) => placeables.get(k).copied(),
                // By the creature's index in the area (its `are_index`), not its place in the id order: a creature a
                // save restores first (a corpse kept as a record) has a lower id than its index (`dead260`)
                InstanceKind::Creature(k) => creatures
                    .iter()
                    .copied()
                    .find(|&id| self.world.object(id).and_then(|o| o.are_index) == Some(k)),
                InstanceKind::Hero => Some(self.hero),
                InstanceKind::Follower(k) => self.followers.get(k).copied(),
            };
            let Some(object) = object else {
                if matches!(instance.kind, InstanceKind::Creature(_)) {
                    self.orphan_draws.extend(instance.draws.iter().copied());
                }
                // The marker past the last waypoint is the aiming preview: kept as a draw, not tracked
                if let InstanceKind::Waypoint(k) = instance.kind {
                    if k >= waypoints.len() {
                        self.aim_draw = instance.draws.first().copied();
                    }
                }
                continue;
            };
            let inverse = if instance.placement.determinant().abs() > 1e-12 {
                instance.placement.inverse()
            } else {
                Mat4::IDENTITY
            };
            let draws = instance
                .draws
                .iter()
                .map(|&d| (d, inverse * scene.draws[d].transform))
                .collect();
            tracked.push(Tracked {
                tiny_proxy: !instance.draws.is_empty() && instance.draws.iter().all(|&d| scene.draw_bounds(d).is_some_and(|b| b.radius() < 0.05)),
                appearance_crust: appearance_sheets.by_id(2)
                    .and_then(|t| t.find_row("ID", &self.world.appearance_type(object).to_string())
                        .map(|r| r.int("Crust_Effect") > 0)).unwrap_or(false),
                height: instance.height,
                object,
                kind: instance.kind,
                draws,
                poses: instance.poses.clone(),
                last: None,
                loco: Loco::default(),
                trees: instance.trees.clone(),
                wielded: instance.wielded.clone(),
                sheathed: instance.sheathed.clone(),
                weapon_slots: instance.weapon_slots.clone(),
                weapon_hooks: instance.weapon_hooks.clone(),
                // A creature that can sheathe starts with its weapons away
                drawn: !instance.trees.sheathes,
                swap: None,
                ready: None,
                ready_on: false,
                stance: 0.0,
                gait: self.gait_of(&instance.trees),
                blink: !matches!(
                    instance.kind,
                    InstanceKind::Waypoint(_) | InstanceKind::Placeable(_)
                ) && instance.poses.iter().any(|&p| {
                    scene
                        .poses
                        .get(p)
                        .is_some_and(|pose| anim::has_eyelids(&pose.animation.skeleton))
                }),
            });
        }
        tracked
    }

    fn log(&self, message: impl std::fmt::Display) {
        println!("[play] {message}");
    }

    /// Print the party's members with their area (`DAO_PARTY_LOG`): where each one is, for the area changes.
    fn log_party(&self, when: &str) {
        if std::env::var_os("DAO_PARTY_LOG").is_none() {
            return;
        }
        let current = self.world.current_area();
        let members: Vec<String> = self
            .world
            .party()
            .into_iter()
            .map(|id| {
                let o = self.world.object(id);
                format!(
                    "{}({id:?}, area {:?}{})",
                    o.map_or(String::new(), |o| o.resref.clone()),
                    o.and_then(|o| o.area),
                    if self.world.in_area(id) {
                        ", in area"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        self.log(format_args!(
            "party {when} (current {current:?}): {}",
            members.join("; ")
        ));
    }

    /// The member of the party the player leads: the selected one, else the hero. The camera
    /// follows it, the followers follow it and clicks order it.
    fn lead(&self) -> ObjectId {
        self.world.party_leader().unwrap_or(self.hero)
    }

    /// The object a `play hurt`/`play kill` tag names: `hero` is the party's hero (the blueprint tag is not
    /// the save's, so the hero has no tag to find); any other tag is looked up in play.
    fn tagged_or_hero(&self, tag: &str) -> Option<ObjectId> {
        if tag == "hero" {
            Some(self.hero)
        } else {
            self.world.object_with_tag_in_play(tag)
        }
    }
}

/// Move the cutscene's rigid props after posing their targets.
fn place_cutscene_props(
    live: &Live<'_>,
    props: &[crate::area_scene::CutsceneProp],
    cues: &[crate::cutscene_play::CutsceneModelCue<'_>],
    cut: Option<&CutscenePlay>,
) {
    for prop in props {
        let placement = cues
            .iter()
            .find(|cue| cue.actor == prop.actor && cue.animation.is_none())
            .map(|cue| Mat4::from_scale_rotation_translation(
                Vec3::splat(cue.scale),
                Quat::from_array(cue.orientation),
                Vec3::from(cue.position),
            ));
        for &(draw, local) in &prop.draws {
            live.set_hidden(draw, placement.is_none());
            if let Some(world) = placement {
                live.set_transform(draw, world * local);
            }
        }
        if let Some(string) = &prop.bowstring {
            let nock = placement.and_then(|world| {
                cut?.prop_bow_nock(prop.actor, |nock| string.accepts_nock(world, nock))
            });
            string.place(live, placement, nock);
        }
    }
}

/// Minimap headings are degrees anticlockwise from north; the camera looks along +X at zero.
fn camera_heading(camera: &Camera) -> f32 {
    let forward = camera.forward();
    forward.y.atan2(forward.x).to_degrees() - 90.0
}

#[cfg(test)]
mod camera_heading_tests {
    use super::*;

    #[test]
    fn minimap_heading_follows_the_composed_camera() {
        for (yaw, expected) in [(0.0, -90.0), (90.0, 0.0), (180.0, 90.0), (-90.0, -180.0)] {
            let camera = Camera::orbit(Vec3::ZERO, yaw, 30.0, 4.0, 10.0);
            let delta = (camera_heading(&camera) - expected + 180.0).rem_euclid(360.0) - 180.0;
            assert!(
                delta.abs() < 0.001,
                "yaw {yaw}: heading {}",
                camera_heading(&camera)
            );
        }
        // A recorded camera can disagree with the orbit, as in reference-camera replays.
        let camera = Camera::orbit(Vec3::ZERO, 81.0, 5.0, 4.0, 10.0);
        assert!((camera_heading(&camera) + 9.0).abs() < 0.001);
    }
}

impl Host for Play {
    fn set_size(&mut self, size: (u32, u32)) {
        self.size = size;
        if let Some(hud) = self.hud.as_mut() {
            hud.set_viewport_scale(size, self.hud_scale);
        }
    }

    fn update(&mut self, time: FrameTime, scene: &Scene, camera: &mut Camera, live: &Live<'_>) {
        let started = Instant::now();
        self.target_view = camera.view_proj(crate::options_file::view_aspect(self.size));
        // The portrait pictures the HUD and the party picker show are rendered here too, so the offscreen runs
        // (which have no window loop) render them. In the window the frontend pumps as well: a harmless extra pass.
        crate::portrait::pump(live.gpu, live.renderer, &self.rm, time.dt);
        if self.frame.is_multiple_of(10)
            && !self.cinematic_active()
            && !self.loading
            && self.pending_switch.is_none()
            && (self.extra_followers() != self.followers
                || self.appearances_of(&self.followers) != self.shown_appearances
                || self
                    .shown_worn
                    .as_ref()
                    .is_some_and(|shown| shown.iter().any(|(id, gear)| {
                        !self.world.equipment_matches(*id, gear)
                    })))
        {
            self.rebuild_party();
            return;
        }
        // Rebuild for any actors and props the cut needs. Bind it on the replacement scene
        // before that scene is drawn.
        // A cutscene cleared before it began leaves its creatures: they go now
        if self.cutscene.is_none() && self.world.game().cutscene.is_none() {
            for id in self.cutscene_owned.take().unwrap_or_default() {
                self.world.destroy_object(id);
            }
        }
        if self.cutscene.is_none()
            && self.cutscene_owned.is_none()
            && self.world.game().cutscene.is_some()
        {
            let tracked = self.tracked_objects();
            let spawned = crate::cutscene_play::spawn_unbound(&mut self.world, &tracked);
            let has_props = self.world.game().cutscene.as_ref()
                .is_some_and(|p| crate::cutscene_play::static_props(&p.cutscene).next().is_some());
            let rebuild = !spawned.is_empty() || has_props;
            self.cutscene_owned = Some(spawned);
            if rebuild {
                self.rebuild_party();
                return;
            }
        }
        if self.pending_switch.is_some() && self.switch_hold > 0 {
            self.switch_hold -= 1;
            return;
        }
        if let Some((area, waypoint)) = self.pending_switch.take() {
            // The loading frame was shown with the old scene. Build the new one now.
            self.switch_area(&area, &waypoint);
            return;
        }
        if self.gpu_setup {
            self.setup_gpu(live);
        }
        let frame = self.frame;
        self.frame += 1;
        // ORIGINS_MEM_LOG=1: the sizes of the main collections every 300 frames, so a growing one
        // shows which collection it is
        if frame.is_multiple_of(300) && std::env::var_os("ORIGINS_MEM_LOG").is_some() {
            let counts: Vec<String> = self
                .world
                .mem_counts()
                .into_iter()
                .map(|(name, n)| format!("{name} {n}"))
                .collect();
            eprintln!(
                "[mem] frame {frame} acting {} tracked {} {}",
                self.acting.len(),
                self.tracked.len(),
                counts.join(" ")
            );
        }
        self.elapsed = time.elapsed;
        profile::time("play scripts", || self.run_script(frame));
        profile::time("world tick", || self.step_world(time.dt));
        profile::time("play animate", || {
            self.animate_combat();
            self.animate_placeables();
        });
        // The bone palettes written this frame (`Live::set_palette`) go to the GPU with the next
        // submission. A headless run submits nothing else, so the writes and their staging buffers
        // piled up (about 80 MB a second in a fight, with the rats animating): flush them here.
        live.gpu
            .queue
            .submit(std::iter::empty::<wgpu::CommandBuffer>());
        profile::time("play cutscene", || self.cutscene_frame(time.dt));
        profile::time("play dialogue", || self.dialogue_frame(time.dt));
        profile::time("play hud", || {
            let hovered = self.hover
                .and_then(|i| self.object_of(i as u32 + 1))
                .map(|i| self.tracked[i].object)
                .or(self.hover_pinned);
            if let Some(hud) = self.hud.as_mut() {
                hud.update((time.dt * 1000.0) as u32);
                // The tooltip of the object under the pointer, unless a screen covers the world or a drag runs
                let hovered = hovered.filter(|_| {
                        !self.game_screens.as_ref().is_some_and(GameScreens::modal)
                            && !hud.is_dragging()
                    });
                crate::hud::feed_world_tooltip(hud, &mut self.world, hovered);
            }
            self.feed_bar_page();
        });

        profile::time("play locomotion", || {
            if self.talk.is_none() && self.cutscene.is_none() {
                self.steer();
                self.pan_camera(time.dt);
            }
            self.finish_arrival();
            self.update_locomotion(time.dt);
            // A cutscene pauses the talk: its replies and automatic answers wait until it ends
            if self.cutscene.is_none() {
                // A waiting reply is taken at the menu that offers it, before the automatic answer would pick the first
                // reply. A menu is answered once: the automatic answer is skipped in the frame it is taken.
                let taken = self.take_pending_reply();
                if self.auto_talk && !taken {
                    self.auto_choose(time.dt);
                }
                self.auto_fight();
                while !self.dialogue_line_in_progress() {
                    let Some(number) = self.choices.pop_front() else {
                        break;
                    };
                    // A reply that starts a line's cutscene ends the menu: the answers queued behind it were for
                    // the menu it closed, and the talk waits for the cutscene.
                    if self.world.game().cutscene.is_some() {
                        self.choices.clear();
                        break;
                    }
                    self.choose(number);
                }
            }
        });

        profile::time("play follow", || self.follow(camera, time.dt));
        profile::time("play shake", || {
            let started = self.world.take_screen_shakes();
            let offset = self.shake.frame(&self.rm, &started, time.dt);
            if !started.is_empty() {
                self.log(format_args!(
                    "screen shake: rows {started:?} start, first offset across {:.4} up {:.4} m",
                    offset[0], offset[1]
                ));
            }
            if self.cutscene.is_none() {
                crate::screen_shake::apply(camera, offset);
            }
        });
        camera.include_scene_depth(scene.bounds);
        self.camera_eye = Some(camera.eye);
        if let Some(hud) = self.hud.as_mut() {
            self.hud_feed.view_heading = Some(camera_heading(camera));
            crate::hud::feed(hud, &mut self.world, &self.hud_area, &mut self.hud_feed);
        }
        profile::time("play screens", || self.screens_frame(time.dt, camera));
        // Retail shows the selected party reticle and hostile reticles during combat.
        // Ground height follows the area's collision floor; dimensions are an approximation.
        let reticles: Vec<_> = if self.hud_shown
            && self.cutscene.is_none()
            && self.world.in_combat_mode()
        {
            let chosen = self.world.selected_members();
            self.tracked.iter().filter_map(|t| {
                if !matches!(t.kind, InstanceKind::Hero | InstanceKind::Follower(_) | InstanceKind::Creature(_))
                    || self.world.is_dead(t.object) || self.world.is_cutscene_hidden(t.object) { return None; }
                let party = chosen.contains(&t.object);
                if !party && !self.world.is_hostile_to(self.hero, t.object) { return None; }
                let object = self.world.object(t.object)?;
                if !object.active || object.static_creature || self.world.creature_alpha(t.object) <= 0.0 { return None; }
                let p = Vec3::from(object.position);
                let floor = self.world.area_collision().and_then(|c| c.floor_height(p.x, p.y, p.z + 0.1)).unwrap_or(p.z);
                ((p.z - floor).abs() < 0.3).then_some((Vec3::new(p.x, p.y, floor + 0.03), party))
            }).collect()
        } else { Vec::new() };
        let size = self.size;
        let cinematic_input_blocked = self.world_pointer_blocked();
        let world_hover_blocked = self.world_hover_blocked();
        let picker_clicks = std::mem::take(&mut self.picker_clicks);
        for at in picker_clicks
            .into_iter()
            .filter(|_| !cinematic_input_blocked)
        {
            if let Some(index) = self.pick(live, camera, at) {
                let object = self.tracked[index].object;
                self.pick_candidate_in_scene(object);
            }
        }
        let clicks = std::mem::take(&mut self.clicks);
        // A cutscene takes the clicks: the hero does not walk or use anything while it plays.
        let clicks = if world_hover_blocked {
            Vec::new()
        } else {
            clicks
        };
        let hud_release = self.hud_release.take();
        if let Some(at) = hud_release.filter(|_| !cinematic_input_blocked) {
            let size = self.size;
            if let Some(hud) = self.hud.as_mut() {
                hud.pointer(at, size, Some(false));
            }
            // A press on a portrait selects the member it is on (`select_hovered_member`)
            self.select_hovered_member();
        }
        self.hold_button();
        self.sync_drag();
        self.hud_messages();
        let hud_on = self.hud_active();
        profile::time("picking", || {
            for click in clicks {
                use input::WorldClick;
                let at = match click {
                    WorldClick::Select(at) | WorldClick::Order(at) | WorldClick::Replay(at) => at,
                };
                if hud_on && matches!(click, WorldClick::Replay(_)) {
                    let on_button = self
                        .hud
                        .as_mut()
                        .is_some_and(|hud| hud.pointer(at, size, Some(true)));
                    if on_button {
                        self.hud_release = Some(at);
                        continue;
                    }
                }
                if self.script_target.is_some() {
                    let index = self.pick(live, camera, at);
                    let floor = self.floor_at(camera, size, at);
                    self.confirm_script_target(index, floor);
                    continue;
                }
                if let Some(ability) = self.targeting {
                    let index = self.pick(live, camera, at);
                    let floor = self.floor_at(camera, size, at);
                    self.target_click(ability, index, floor);
                    continue;
                }
                let picked = self.pick(live, camera, at);
                if matches!(click, WorldClick::Select(_)) {
                    if let Some(index) = picked {
                        let target = self.tracked[index].object;
                        if matches!(self.tracked[index].kind, InstanceKind::Placeable(_))
                            || (self.world.is_dead(target) && self.world.is_lootable(target))
                        {
                            self.interact(index);
                        } else {
                            self.select_member(target);
                        }
                    }
                    continue;
                }
                if let (WorldClick::Order(_), Some(index)) = (click, picked) {
                    let target = self.tracked[index].object;
                    if matches!(self.tracked[index].kind, InstanceKind::Placeable(_))
                        && self.world.has_secondary_examination(target)
                    {
                        self.examine_placeable(target);
                        continue;
                    }
                }
                if std::env::var_os("ORIGINS_PICK_LOG").is_some() {
                    let what = picked.map(|i| {
                        let object = self.tracked[i].object;
                        let lead = self.lead();
                        (
                            object,
                            self.tracked[i].kind,
                            self.world.object(object).map(|o| o.tag.clone()),
                            self.world.is_hostile_to(lead, object),
                            self.world.is_dead(object),
                        )
                    });
                    self.log(format_args!(
                        "click {at:?} picks {what:?} (object, kind, tag, hostile, dead)"
                    ));
                    for (i, t) in self.tracked.iter().enumerate() {
                        if let (InstanceKind::Creature(_) | InstanceKind::Follower(_), Some(o)) =
                            (t.kind, self.world.object(t.object))
                        {
                            self.log(format_args!(
                                "  tracked {i} {:?} {} at {:.1},{:.1} draws {:?} dead {}",
                                t.object,
                                o.tag,
                                o.position[0],
                                o.position[1],
                                t.draws.iter().map(|d| d.0).collect::<Vec<_>>(),
                                self.world.is_dead(t.object)
                            ));
                        }
                    }
                }
                match picked {
                    Some(index) => self.interact(index),
                    None => {
                        if let Some(point) = self.floor_at(camera, size, at) {
                            self.walk_to(point);
                        }
                    }
                }
            }
            // The hover's pick is started every HOVER_FRAMES frames, and lands on a later frame once
            // the GPU has read it back (`hover_poll` never waits). The highlight lags by a frame or
            // two, and no pick starts while one is in flight.
            if world_hover_blocked {
                self.press = None;
                self.right_press = None;
                self.orbit_from = None;
                self.selection_drag = false;
                self.hover = None;
                self.hover_fallback = None;
                self.hover_frame = None;
                self.hover_forget();
            } else {
                profile::time("hover poll", || self.hover_poll(live));
                match self.cursor {
                    Some(at) => {
                        let due = self
                            .hover_frame
                            .is_none_or(|last| frame.saturating_sub(last) >= HOVER_FRAMES);
                        if due
                            && profile::time("hover submit", || self.hover_submit(live, camera, at))
                        {
                            self.hover_frame = Some(frame);
                        }
                    }
                    None => {
                        self.hover = None;
                        self.hover_frame = None;
                        self.hover_forget();
                    }
                }
            }
            let pointer = self.pointer_name(camera, size);
            if pointer != self.pointer && std::env::var_os("ORIGINS_CURSOR_LOG").is_some() {
                // `screenshot` does not carry the OS cursor: a window run reads the cursor the port sets from here
                self.log(format_args!("cursor: {} -> {pointer}", self.pointer));
            }
            self.pointer = pointer;
            self.aim_preview(live, camera, size);
        });
        let aspect = crate::options_file::view_aspect(size);
        let view = View {
            frustum: Frustum::new(camera.view_proj(aspect)),
            view_proj: camera.view_proj(aspect),
            eye: camera.eye,
        };
        profile::time("play move models", || {
            self.move_models(live, scene, &view, time.elapsed);
        });
        profile::time("play vfx", || {
            let cut = self.cutscene.as_ref().or_else(|| self.talk.as_ref()?.held_cut.as_ref());
            let cues = cut.map_or_else(Vec::new, |cut| cut.model_cues());
            place_cutscene_props(live, &self.cutscene_props, &cues, cut);
            // Rigid props hold with the shot. Timed effects finish when the cut's clock stops.
            self.vfx.cutscene_models(&self.rm, if self.cutscene.is_some() { &cues } else { &[] });
            let (tracked, mirror) = (&self.tracked, &self.mirror);
            self.vfx.frame(
                time.dt,
                &mut self.world,
                &self.rm,
                live,
                camera,
                &|object, hook| anim::hook_world(tracked, mirror, scene, object, hook),
                &|object, slot| {
                    let tracked = tracked.iter().filter(|t| t.object == object);
                    match slot {
                        // A weapon's own decal: the draws of the weapon in that hand
                        Some(slot) => tracked
                            .flat_map(|t| t.weapon_slots.iter())
                            .filter(|&&(_, s)| s == slot)
                            .map(|&(draw, _)| draw)
                            .collect(),
                        None => tracked
                            .flat_map(|t| t.draws.iter().map(|&(draw, _)| draw))
                            .collect(),
                    }
                },
                &reticles,
                self.tracked
                    .iter()
                    .flat_map(|t| {
                        let swing = self
                            .acting
                            .get(&t.object)
                            .filter(|a| a.weapon_swing && a.at(self.elapsed).is_some())
                            .map(|a| a.start.to_bits());
                        anim::weapon_trail_edges(t, mirror, scene)
                            .into_iter()
                            .filter_map(move |(weapon, edge, duration)| {
                                swing.map(|id| (t.object, weapon, id, edge, duration))
                            })
                    })
                    .collect(),
                self.elapsed,
                &|id, start| self.acting.get(&id).is_some_and(|a| {
                    a.start == start && a.bow_string_release.is_some()
                }),
            );
            if crate::ground::enabled() {
                let mut data = viewer::gpu::Interactions::default();
                if viewer::features::BRUSH_PLANTS.on() {
                    for (slot, id) in data.actors.iter_mut().zip(self.world.party()) {
                        if let Some(o) = self.world.object(id).filter(|o| o.active) {
                            let [x, y, z] = o.position;
                            *slot = [x, y, z, 1.];
                        }
                    }
                }
                self.vfx.ground.present(live, self.elapsed, data);
            }
            if let Some(batch) = self.preview.take() {
                live.renderer.add_overlay(batch);
            }
        });
        for sky in &self.sky {
            live.set_transform(sky.draw, sky.transform(camera.eye));
        }
        profile::time("play highlight", || self.update_highlight(live));
        self.update_room_fog(live, time.dt);

        profile::time("play audio", || {
            let requests = self.world.take_sound_requests();
            let paused = self.game_paused() || self.trail.is_some();
            let world = &self.world;
            if let Some(audio) = self.audio.as_mut() {
                audio.pause_barks(paused);
                audio.update_frame(requests, world, camera, time.dt);
            }
        });
        self.line_voice_finished();
        self.updates += 1;
        self.update_time += started.elapsed().as_secs_f64();
    }

    fn overlay(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) {
        if self.draw_cinematic_movie(gpu, target, format, size) {
            return;
        }
        if let Some(rect) = self.selection_box() {
            let x = rect.left.clamp(0.0, size.0 as f64) as u32;
            let y = rect.top.clamp(0.0, size.1 as f64) as u32;
            let right = rect.right.ceil().clamp(0.0, size.0 as f64) as u32;
            let bottom = rect.bottom.ceil().clamp(0.0, size.1 as f64) as u32;
            if right > x && bottom > y {
                let edges = [
                    [x, y, right - x, 1],
                    [x, bottom - 1, right - x, 1],
                    [x, y, 1, bottom - y],
                    [right - 1, y, 1, bottom - y],
                ];
                let overlay = self
                    .selection_overlay
                    .get_or_insert_with(|| crate::cutscene_play::Fader::new(gpu, format));
                overlay.draw(gpu, target, [0.3, 0.8, 0.35, 0.9], &edges);
            }
        }
        if self.loading {
            self.loading_clear(gpu, target);
        }
        if let Some(cutscene) = self.cutscene.as_mut() {
            cutscene.fade(gpu, target, format);
        }
        let showing_cut = self.cutscene.as_ref().or_else(|| self.talk.as_ref()?.held_cut.as_ref());
        if let (Some(movie), Some(cutscene)) = (self.subtitles.as_mut(), showing_cut) {
            if !cutscene.movie_playing() {
                let rm = &self.rm;
                let gui = self
                    .gui
                    .get_or_insert_with(|| GuiRenderer::new(gpu, format));
                let images = self
                    .images
                    .get_or_insert_with(|| GameImages::new(rm.clone()));
                movie.draw(gui, gpu, target, size, images);
            }
        }
        if let (true, Some(hud)) = (
            hud_drawn(
                self.hud_shown,
                self.dialogue_open(),
                self.cutscene.is_some(),
                // The main menu hides the combat HUD even though the paused room stays visible.
                // The credits, gallery and loading sheet also take over the display.
                self.loading
                    || self.game_screens.as_ref().is_some_and(|game| {
                        game.has_screen("credits")
                            || game.has_screen("guiscreenshots")
                            || game.has_screen("mainmenu")
                    }),
            ),
            self.hud.as_ref(),
        ) {
            let rm = &self.rm;
            let gui = self
                .gui
                .get_or_insert_with(|| GuiRenderer::new(gpu, format));
            let images = self
                .images
                .get_or_insert_with(|| GameImages::new(rm.clone()));
            hud.draw(gui, gpu, target, size, images, None);
        }
        if self.dialogue_shown() {
            let rm = &self.rm;
            let gui = self
                .gui
                .get_or_insert_with(|| GuiRenderer::new(gpu, format));
            let images = self
                .images
                .get_or_insert_with(|| GameImages::new(rm.clone()));
            if let Some(dialogue) = self.dialogue.as_ref() {
                dialogue.screens.draw(gui, gpu, target, size, images, None);
            }
        }
        // The GUI screens (the in-game menu, the screens the scripts open) cover the HUD
        if self.game_modal()
            || self
                .game_screens
                .as_ref()
                .is_some_and(|game| game.book_leaving() || game.showing_training())
        {
            let bar = self.bar_over_book();
            let rm = &self.rm;
            let gui = self
                .gui
                .get_or_insert_with(|| GuiRenderer::new(gpu, format));
            let images = self
                .images
                .get_or_insert_with(|| GameImages::new(rm.clone()));
            if let Some(game) = self.game_screens.as_ref() {
                if let Some(map) = self
                    .world
                    .exploration_map()
                    .filter(|_| game.has_screen("map"))
                {
                    let mut masked =
                        crate::screens::map_images::MapImages::new(images, &self.hud_area, map);
                    game.draw(gui, gpu, target, size, &mut masked);
                } else {
                    game.draw(gui, gpu, target, size, images);
                }
            }
            // The navbar stays over the book screens, its button of the page on display lit
            if bar {
                if let Some(hud) = self.hud.as_ref() {
                    hud.draw_movie(navbar::NAVBAR, gui, gpu, target, size, images);
                    // The quickbar below the book: where an ability or a potion is dragged to
                    hud.draw_movie(hud::QUICKBAR, gui, gpu, target, size, images);
                }
            }
        }
    }

    fn on_event(&mut self, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_moved(position.x, position.y);
                true
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor = None;
                true
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.button(*button, *state == ElementState::Pressed);
                true
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => *y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
                };
                self.wheel(steps);
                true
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else {
                    return true;
                };
                let pressed = event.state == ElementState::Pressed;
                if pressed && code == KeyCode::Escape {
                    return self.key(code, true);
                }
                self.key(code, pressed);
                true
            }
            _ => false,
        }
    }

    fn take_scene(&mut self) -> Option<Scene> {
        self.pending_scene.take()
    }

    /// A rebuilt scene (the party's models after an equip or a weapon swap) comes with every model as it was built:
    /// the creatures in their idle, the followers at the area's first positions, the dead on their feet. The next
    /// `update` puts them right, but the frame between was drawn so (pass 696: "the party's models vanish for 1.5 s",
    /// in fact one frame, which a screenshot step caught). Set up and place the models before that frame is drawn.
    fn scene_replaced(&mut self, scene: &Scene, camera: &mut Camera, live: &Live<'_>) {
        if self.gpu_setup {
            self.setup_gpu(live);
        }
        if self.begin_prepared_cutscene() {
            self.cutscene_frame(0.0);
            self.follow(camera, 0.0);
            camera.include_scene_depth(scene.bounds);
            self.camera_eye = Some(camera.eye);
        }
        let aspect = crate::options_file::view_aspect(self.size);
        let view = View {
            frustum: Frustum::new(camera.view_proj(aspect)),
            view_proj: camera.view_proj(aspect),
            eye: camera.eye,
        };
        self.move_models(live, scene, &view, self.elapsed);
        let cut = self.cutscene.as_ref().or_else(|| self.talk.as_ref()?.held_cut.as_ref());
        let cues = cut.map_or_else(Vec::new, CutscenePlay::model_cues);
        place_cutscene_props(live, &self.cutscene_props, &cues, cut);
    }

    fn cursor_images(&self) -> Vec<Option<CursorImage>> {
        self.rm.root().map(crate::cursor::load).unwrap_or_default()
    }

    /// The pressed variant while the left button is down, if the file has one.
    fn cursor(&self) -> Option<usize> {
        if self.press.is_some() {
            let pressed = format!("{}_pressed", self.pointer);
            if crate::cursor::SHOWN.contains(&pressed.as_str()) {
                return Some(crate::cursor::index(&pressed));
            }
        }
        Some(crate::cursor::index(self.pointer))
    }
}

impl Play {
    /// Give the game its sound.
    /// The GPU memory of the play view's GUI (the HUD and the dialogue), for the memory report.
    pub fn gui_mem_rows(&self) -> Vec<viewer::mem::Row> {
        self.gui.as_ref().map(|g| g.mem_rows()).unwrap_or_default()
    }

    /// The sound of the play view, if it has one.
    pub fn audio(&self) -> Option<&AppAudio> {
        self.audio.as_ref()
    }

    pub fn set_area_audio(&mut self, mut sound: AppAudio, area: &str) {
        let saved = self.world.saved_area_audio(area);
        sound.enter_area_with_saved_audio(area, saved);
        if saved.is_some() {
            self.audio = Some(sound);
        } else {
            self.set_audio(sound);
        }
    }

    pub fn set_audio(&mut self, mut audio: AppAudio) {
        // A sound object a script switched before the save is as the save has it, not as the area file does
        for (tag, active) in self.world.saved_sound_states() {
            audio.activate_ambient_tag(&tag, active);
        }
        self.audio = Some(audio);
    }

    /// Whether a script called `SaveGamePostCampaign` since the last call (see `World::take_post_campaign`).
    pub fn take_post_campaign(&mut self) -> bool {
        self.world.take_post_campaign()
    }

    /// Whether a script called `TakeScreenshot` or `Screenshot` since the last call (see `World::take_screenshot_request`).
    pub fn take_screenshot_request(&mut self) -> bool {
        self.world.take_screenshot_request()
    }

    /// Take a script's autosave after the conversations waiting for the UI have started.
    pub fn take_autosave(&mut self) -> bool {
        self.pending_talks.is_empty() && self.world.take_autosave()
    }

    /// Take the sound back, to hand it to the next screen.
    pub fn take_audio(&mut self) -> Option<AppAudio> {
        self.audio.take()
    }

    /// Whether the automatic conversation policy is on (`play auto`).
    pub fn auto_talk(&self) -> bool {
        self.auto_talk
    }

    pub fn set_auto_talk(&mut self, on: bool) {
        self.auto_talk = on;
    }

    /// The Options screen's AutoPauseCombat: what the scripts' `GetAutoPauseCombatStatus` answers (the module script
    /// pauses the game when a fight starts, see `step_world`).
    pub fn set_auto_pause_combat(&mut self, on: bool) {
        self.world.set_auto_pause_combat(on);
    }

    pub fn set_plot_assist(&mut self, level: i32) {
        self.world.set_plot_assist(level);
    }
}

impl Drop for Play {
    fn drop(&mut self) {
        if self.updates > 0 {
            println!(
                "[play] {} frames, {:.2} ms per frame of play code",
                self.updates,
                self.update_time * 1000.0 / f64::from(self.updates)
            );
        }
    }
}

#[cfg(test)]
mod tests;
