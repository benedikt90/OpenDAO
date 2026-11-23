//! Live character views: the creature paperdoll of the character creation screen, and the head
//! portraits of the HUD, rendered by the engine into textures the GUI shows.
//!
//! The movies do not draw these themselves. `chargen.gfx` leaves its left side to the engine (the
//! movie only has a fade there over its own grey stage colour; the controls `Paperdoll.RotatePaperdollLeft`,
//! `.RotatePaperdollRight`, `.RotatePaperdollCamera` and `.SetCameraPreset` are messages to it), and
//! its portrait pictures (`CharGenCreature.Portrait`, the HUD's `Party.Members.<i>.Portrait`) are
//! image names the engine fills. Verified in the install: `portraits.gda` has a row per creature
//! `Tag` with the portrait camera (`CameraPitch`, `CameraRotation`, `CameraDistance`,
//! `CameraZAdjust`, `CameraXAdjust`), `default` for the others.
//!
//! This module keeps all of it in one place, so the screens need few hooks:
//! - the game side asks: [`set_paperdoll`], [`request_portrait`], [`feed_party`];
//! - once a frame the front end calls [`pump`] (builds what was asked for and poses the paperdoll)
//!   and [`draw_paperdoll`] (draws it behind the character creation screen);
//! - the GUI image path asks for the pictures ([`image_size`], [`image_revision`], [`image_texture`]).
//!   The pictures are images by name (`origins_engine_portrait_<key>`); when one is re-rendered its
//!   revision changes and the GUI uploads it again.
//!
//! Guesses (the engine's side is not decoded): that the portrait camera orbits the head at
//! `CameraDistance` metres, `CameraRotation` degrees round from the front and `CameraPitch` degrees
//! above or below the head (the sign is by eye), shifted by the Z and X adjusts; the paperdoll's two
//! camera presets (0 the whole body, 1 the head and shoulders: the Appearance screen asks for 1).

use dragonage::det::HashMap;
use std::cell::RefCell;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use aurora::filetype;
use aurora::gda::Table;
use aurora::resman::ResMan;
use dragonage::creature::Creature;
use dragonage::world::World;
use flash::avm::HostValue;
use glam::{Mat4, Vec3, Vec4};
use nwscript::ObjectId;
use viewer::assets::{self, SceneBuilder};
use viewer::camera::Camera;
use viewer::gpu::{Gpu, GpuScene, Renderer};
use viewer::gui::{Fit, Placement};
use viewer::scene::{Aabb, Scene, Texture};

use crate::area_scene::{self, Sheets};
use crate::creature_model::{self, CreatureModels};
use crate::gui_manager::GuiManager;

/// The prefix of the image names of the portraits.
pub const IMAGE_PREFIX: &str = "origins_engine_portrait_";
/// The picture of the character creation's creature (`CharGenCreature.Portrait`).
pub const CHARGEN_PORTRAIT: &str = "origins_engine_portrait_chargen";
/// The size of a portrait picture, in pixels.
const PORTRAIT_SIZE: u32 = 256;
/// Portraits built per frame at most, so a party of four does not stall one frame.
const BUILDS_PER_FRAME: usize = 2;
/// The stage of `chargen.gfx`, and where its character stands on it: the middle of the left area.
const STAGE: (u32, u32) = (1024, 768);
const STAND_X: f32 = 0.24;
/// The heading of a creature's front, in the model's own frame (the direction it faces at identity
/// orientation). Seen by eye on the hero's model.
const FRONT: Vec3 = Vec3::Y;
/// Vertical field of view of the paperdoll, from the camera's own.
const VERTICAL_FOV: f32 = viewer::camera::FOV_Y;
/// The most the close view is turned from the front, in degrees.
const HEAD_TURN_MAX: f32 = 70.0;
/// The face of a humanoid is this far below the top of its bounds, in metres (a guess by eye,
/// scaled by the creature's height over 1.8 m).
const FACE_BELOW_TOP: f32 = 0.12;
/// The centre of a head is this far below its eyes, in parts of the creature's height (a guess by
/// eye: 3 cm on a 1.8 m human).
const EYES_ABOVE_FACE_CENTRE: f32 = 0.017;
/// The chin is this far below the head bone, in metres on a 1.8 m human (a guess by eye), scaled by the
/// creature's height like [`FACE_BELOW_TOP`].
const CHIN_BELOW_HEAD: f32 = 0.10;
/// The chin sits this share of the half height below the middle of a portrait. Read off the original's
/// portrait of the hero (`s2_6.png`): the face centre at the centre of the circle, the chin about 0.6 of the
/// way to its lower rim.
const CHIN_AT_RIM: f32 = 0.6;
/// The vertical field of view of a portrait lens at `distance` metres from the head bone, so that the chin
/// (`chin_below_head` metres under it) sits [`CHIN_AT_RIM`] of the half height below the middle.
fn portrait_fov(distance: f32, chin_below_head: f32) -> f32 {
    let half = chin_below_head / CHIN_AT_RIM;
    2.0 * (half / distance).atan()
}
/// The background of the paperdoll: the stage colour of `chargen.gfx` behind its fade.
const PAPERDOLL_CLEAR: wgpu::Color = wgpu::Color {
    r: 0.30,
    g: 0.30,
    b: 0.32,
    a: 1.0,
};

/// The portrait camera of a row of `portraits.gda`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PortraitCamera {
    pub pitch: f32,
    pub rotation: f32,
    pub distance: f32,
    pub z_adjust: f32,
    pub x_adjust: f32,
}

impl Default for PortraitCamera {
    /// The `default` row of the install's table.
    fn default() -> PortraitCamera {
        PortraitCamera {
            pitch: -7.5,
            rotation: 23.5,
            distance: 0.675,
            z_adjust: 0.038,
            x_adjust: 0.007,
        }
    }
}

impl PortraitCamera {
    /// The camera of the creature with `tag` in `portraits.gda`, or the default row's.
    pub fn of_tag(rm: &ResMan, tag: &str) -> PortraitCamera {
        let table = filetype::from_extension("gda")
            .and_then(|gda| rm.get("portraits", gda).ok())
            .and_then(|bytes| Table::from_gda(&bytes).ok());
        let Some(table) = table else {
            return PortraitCamera::default();
        };
        let Some(row) = table
            .find_row("Tag", &tag.to_ascii_lowercase())
            .or_else(|| table.find_row("Tag", "default"))
        else {
            return PortraitCamera::default();
        };
        PortraitCamera {
            pitch: row.float("CameraPitch"),
            rotation: row.float("CameraRotation"),
            distance: row.float("CameraDistance"),
            z_adjust: row.float("CameraZAdjust"),
            x_adjust: row.float("CameraXAdjust"),
        }
    }
}

/// A creature's models uploaded for drawing, with the places the cameras look at.
pub struct CreatureView {
    scene: Scene,
    gpu_scene: GpuScene,
    world_to_model: Mat4,
    /// The bounds of the creature's body (weapons left out).
    body: Aabb,
    /// The centre of the face, for a humanoid.
    face: Vec3,
    /// The head bone in world space, posed (the face for a creature without one).
    head: Vec3,
    /// How far the chin is under the head bone, in metres.
    chin: f32,
}

impl CreatureView {
    /// Build the models of `creature`: body, equipment, head parts with their tints, and weapons,
    /// posed by the idle animation.
    fn new(
        rm: &ResMan,
        gpu: &Gpu,
        renderer: &Renderer,
        creature: &Creature,
        stage: Option<&CreatorStage>,
    ) -> Result<CreatureView> {
        let mut sheets = Sheets::new(rm);
        let CreatureModels {
            names,
            scale,
            idle,
            tints,
            armour,
            shape,
            height: _,
            trees: _,
            weapons: mut held,
        } = creature_model::creature_models(rm, &mut sheets, creature, false)
            .ok_or_else(|| anyhow!("creature {}: no appearance", creature.tag))?;
        let placement = Mat4::IDENTITY;
        let clip = idle.and_then(|name| assets::load_anim(rm, &name).ok().map(Arc::new));
        let mut builder = SceneBuilder::new(rm);
        let models: Vec<usize> = names
            .iter()
            .map(|name| {
                builder.model_with_animation_scale(name, placement, clip.clone(), scale.to_array())
            })
            .collect();
        let mut warnings = Vec::new();
        // A character standing for the creator or a portrait has its weapons put away.
        // A live area builds both positions so it can switch them as combat starts.
        for weapon in &mut held {
            if let Some(node) = weapon.wear_node.take() {
                weapon.node = node;
            }
        }
        let weapons = creature_model::place_weapons(
            rm,
            &mut builder,
            &names,
            &models,
            placement,
            &held,
            &mut warnings,
        );
        let mut built = builder.build()?;
        if !tints.is_empty() || shape.is_some() {
            for &handle in &models {
                let draws = built.placed[handle].draws.clone();
                creature_model::apply_head_tints(&mut built.scene, draws, &tints, rm);
                if let Some(shape) = &shape {
                    creature_model::apply_head_shape(
                        &mut built.scene,
                        &built.placed[handle],
                        shape,
                    );
                }
            }
        }
        let mut cache = creature_model::ArmourCache::default();
        for (index, tint) in &armour {
            let draws = built.placed[models[*index]].draws.clone();
            creature_model::apply_armour_tint(&mut built.scene, draws, tint, &mut cache, rm);
        }
        creature_model::tint_weapons(&mut built.scene, &built.placed, &weapons, &mut cache, rm);
        creature_model::pin_weapons(&mut built.scene, &built.placed, &weapons);

        // The places the cameras look at, from the vertices in the idle pose
        let palette = built.scene.pose_palette(0.0);
        let points: Vec<Vec3> = models
            .iter()
            .flat_map(|&h| built.placed[h].draws.clone())
            .flat_map(|i| posed_points(&built.scene.draws[i], &palette))
            .collect();
        let mut body = Aabb::EMPTY;
        for &p in &points {
            body.include(p);
        }
        let humanoid = !tints.is_empty() || names.len() > 1;
        // A node of the skeleton in world space, posed as the idle animation has it
        let skeleton = names
            .first()
            .and_then(|name| assets::load_skeleton(rm, name).ok().flatten());
        let pose = models
            .first()
            .and_then(|&h| built.placed[h].pose)
            .and_then(|p| built.scene.poses.get(p));
        let at = |node: &str| {
            let point = creature_model::attach_point(skeleton.as_ref()?, node)?;
            let bind = placement * point.bind;
            let skin = point.bone.and_then(|b| palette.get(pose?.base + b));
            let posed = skin.map_or(bind, |m| *m * bind);
            Some(posed.transform_point3(Vec3::ZERO))
        };
        let eyes = at("eye_Left")
            .zip(at("eye_Right"))
            .map(|(left, right)| (left + right) * 0.5);
        let face = match eyes {
            Some(eyes) => {
                eyes - Vec3::Z * EYES_ABOVE_FACE_CENTRE * (body.max.z - body.min.z).max(0.5)
            }
            None => face_of(&points, &body, humanoid),
        };
        let head = at("head").unwrap_or(face);
        let scale = ((body.max.z - body.min.z) / 1.8).clamp(0.5, 1.5);
        let world_to_model = stage.map_or(Mat4::IDENTITY, |stage| {
            let placement = stage.world_to_model.inverse();
            for draw in &mut built.scene.draws {
                draw.transform = placement * draw.transform;
            }
            built.scene.bounds = viewer::scene::bounds_of(built.scene.draws.iter());
            built.scene.lighting = stage.lighting;
            built.scene.points = stage.lights.clone();
            built.scene.probes = stage.probes.clone();
            stage.world_to_model
        });
        let gpu_scene = renderer.upload(gpu, &built.scene);
        let view = CreatureView {
            scene: built.scene,
            gpu_scene,
            world_to_model,
            body,
            face,
            head,
            chin: CHIN_BELOW_HEAD * scale,
        };
        view.pose(gpu, renderer, 0.0);
        Ok(view)
    }

    /// Pose the idle animation at time `t`.
    pub fn pose(&self, gpu: &Gpu, renderer: &Renderer, t: f32) {
        if self.scene.poses.is_empty() {
            return;
        }
        if let Err(e) = renderer.set_palette(gpu, &self.gpu_scene, &self.scene.pose_palette(t)) {
            eprintln!("portrait: {e:#}");
        }
    }

    /// The whole body in view, seen from `turn` degrees round from the front.
    pub fn body_camera(&self, turn: f32) -> Camera {
        let centre = self.body.center();
        let height = (self.body.max.z - self.body.min.z).max(0.3);
        let dist = height * 0.5 / (VERTICAL_FOV * 0.5).tan() * 1.25;
        orbit(centre, turn, 4.0, dist, height)
    }

    /// The head and shoulders, seen from `turn` degrees round from the front: the paperdoll's
    /// second preset.
    pub fn head_camera(&self, turn: f32) -> Camera {
        let scale = ((self.body.max.z - self.body.min.z) / 1.8).clamp(0.5, 1.5);
        orbit(self.face, turn, 3.0, 1.0 * scale, 0.5)
    }

    /// The camera of a portrait row, aimed at the head bone. The row's distance is kept, and the lens is
    /// narrowed so the chin sits where the original's portrait has it (see [`portrait_fov`]).
    pub fn portrait_camera(&self, row: &PortraitCamera) -> Camera {
        let mut target = self.head + Vec3::Z * row.z_adjust;
        let camera = orbit(target, row.rotation, row.pitch, row.distance, 0.5);
        // The X adjust moves the view sideways in the camera's frame
        let right = camera.forward().cross(Vec3::Z).normalize_or_zero();
        target += right * row.x_adjust;
        let mut camera = orbit(target, row.rotation, row.pitch, row.distance, 0.5);
        camera.fov_y = portrait_fov(row.distance, self.chin);
        camera
    }

    /// Draw into `target` (with `depth`, the same size) from `camera`, on `clear`. `shift` moves
    /// the picture sideways by that part of the width (in clip units, 2 is the whole width).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        gpu: &Gpu,
        renderer: &Renderer,
        camera: &Camera,
        target: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        size: (u32, u32),
        shift: f32,
        clear: wgpu::Color,
    ) {
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        renderer.draw_cleared(
            gpu,
            &self.gpu_scene,
            target,
            depth,
            clip_shift(shift) * camera.view_proj(aspect) * self.world_to_model,
            clear,
            size,
        );
    }

    /// Render from `camera` into an image of `size` pixels with a transparent background.
    pub fn render_image(
        &self,
        gpu: &Gpu,
        renderer: &Renderer,
        camera: &Camera,
        size: (u32, u32),
    ) -> Result<image::RgbaImage> {
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        renderer.render_offscreen_cleared(
            gpu,
            &self.gpu_scene,
            camera.view_proj(aspect) * self.world_to_model,
            size.0,
            size.1,
            wgpu::Color::TRANSPARENT,
            &mut |_| {},
        )
    }
}

/// The matrix that moves clip space `by` sideways: `x' = x + by * w`.
fn clip_shift(by: f32) -> Mat4 {
    Mat4::from_cols(Vec4::X, Vec4::Y, Vec4::Z, Vec4::new(by, 0.0, 0.0, 1.0))
}

/// A camera looking at `target` from `dist`, `turn` degrees round from the creature's front and
/// `pitch` degrees above its horizon.
fn orbit(target: Vec3, turn: f32, pitch: f32, dist: f32, radius: f32) -> Camera {
    // The camera looks along the creature's back, turned
    let back = -FRONT;
    let look = back.y.atan2(back.x).to_degrees() + turn;
    Camera::orbit(target, look, pitch, dist, radius)
}

/// The vertices of `draw` in world space, in the pose of `palette`.
fn posed_points(draw: &viewer::scene::Draw, palette: &[Mat4]) -> Vec<Vec3> {
    draw.vertices
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let local = Vec3::from(v.position);
            match draw.influences.as_ref().and_then(|inf| inf.get(i)) {
                Some(inf) => {
                    let mut sum = Vec3::ZERO;
                    for (&joint, &weight) in inf.joints.iter().zip(&inf.weights) {
                        if weight > 0.0 {
                            if let Some(m) = palette.get(joint as usize) {
                                sum += m.transform_point3(local) * weight;
                            }
                        }
                    }
                    draw.transform.transform_point3(sum)
                }
                None => draw.transform.transform_point3(local),
            }
        })
        .collect()
}

/// The centre of a humanoid's face: the middle of the vertices in a slab of the top of its
/// bounds, at the height of the eyes (a guess by eye).
fn face_of(points: &[Vec3], body: &Aabb, humanoid: bool) -> Vec3 {
    let centre = body.center();
    let height = body.max.z - body.min.z;
    if !humanoid {
        return Vec3::new(centre.x, centre.y, body.min.z + height * 0.75);
    }
    let z = body.max.z - FACE_BELOW_TOP * (height / 1.8).clamp(0.5, 1.5);
    let slab: Vec<Vec3> = points
        .iter()
        .copied()
        .filter(|p| (p.z - z).abs() < 0.1)
        .collect();
    if slab.is_empty() {
        return Vec3::new(centre.x, centre.y, z);
    }
    let mean = slab.iter().sum::<Vec3>() / slab.len() as f32;
    Vec3::new(mean.x, mean.y, z)
}

/// A picture the GUI shows by name.
struct Picture {
    revision: u64,
    width: u32,
    height: u32,
    rgba: Arc<Vec<u8>>,
}

/// The original places the character at the char_chargen waypoint (DAOrigins.exe 0x7bb930).
/// The model and the room share the stage camera. Standalone portrait cameras use model coordinates.
struct CreatorStage {
    scene: GpuScene,
    origin: Vec3,
    lighting: viewer::scene::Lighting,
    lights: Vec<viewer::scene::PointLightSource>,
    probes: Vec<viewer::scene::LightProbeSource>,
    world_to_model: Mat4,
}

impl CreatorStage {
    /// Mode 11 in the executable's SetCameraPreset handler (0x7b38a0).
    /// Both presets use a fixed world heading. The waypoint orients the model.
    fn camera(&self, view: &CreatureView, close: bool) -> Camera {
        let (height, distance, side) = if close {
            (view.head.z - 0.05, 0.65, 0.19)
        } else {
            let half_height = 1.9 * 0.5;
            (
                half_height,
                half_height / (VERTICAL_FOV * 0.5).tan() * 1.1,
                0.7,
            )
        };
        let target = self.origin + Vec3::new(-side, 0.0, height);
        let mut camera = Camera::orbit(target, -90.0, 10.0, distance, height);
        camera.near = 0.1;
        camera.far = 200.0;
        camera
    }

    fn load(rm: &ResMan, gpu: &Gpu, renderer: &Renderer) -> Result<Self> {
        let area = dragonage::area::load_area(rm, "char_stage", "oth999d")?;
        let anchor = area
            .waypoints
            .iter()
            .find(|w| w.tag.eq_ignore_ascii_case("char_chargen"))
            .ok_or_else(|| anyhow!("char_stage has no char_chargen waypoint"))?;
        let world_to_model =
            viewer::scene::node_local(anchor.position, anchor.orientation).inverse();
        let built = area_scene::build_area(rm, &area)?;
        let scene = renderer.upload(gpu, &built.scene);
        for marker in built.markers {
            renderer.set_hidden(&scene, marker, true);
        }
        Ok(Self {
            scene,
            origin: Vec3::from(anchor.position),
            world_to_model,
            lighting: built.scene.lighting,
            lights: built.scene.points.clone(),
            probes: built.scene.probes.clone(),
        })
    }
}

/// The paperdoll: the creature the screen wants, the one built, and how it is turned.
#[derive(Default)]
struct Paperdoll {
    wanted: Option<Creature>,
    stage: std::cell::OnceCell<Option<CreatorStage>>,
    built: Option<(Creature, CreatureView)>,
    /// 0 the whole body, 1 the head and shoulders.
    preset: u8,
    /// Degrees from the front, turned by the player.
    turn: f32,
    drawn_turn: f32,
    /// Seconds, for the idle animation.
    time: f32,
}

/// A portrait to render.
struct Request {
    name: String,
    tag: String,
    /// The creature, or the blueprint to read it from.
    creature: Option<Creature>,
    resref: String,
    /// A whole-body picture (the paper doll of a screen), with the gear the creature wears: None for a head portrait.
    body: Option<Body>,
}

/// What a whole-body picture is drawn with.
#[derive(Clone, Debug, PartialEq)]
struct Body {
    size: (u32, u32),
    equipped: Vec<dragonage::creature::EquippedItem>,
}

#[derive(Default)]
struct State {
    pictures: HashMap<String, Picture>,
    paperdoll: Paperdoll,
    pending: Vec<Request>,
    /// The portraits asked for and what they were asked for, so a repeat is not rendered twice.
    asked: HashMap<String, Option<Creature>>,
    /// The whole-body pictures asked for: what they show, and whether they are of the hero's creature.
    asked_body: HashMap<String, (Body, bool)>,
    /// The hero a new game made (its portrait and its models are the player's).
    hero: Option<Creature>,
    revisions: u64,
    /// The `portraits.gda` `Override` of each appearance row asked for (see [`prebuilt_picture`]).
    prebuilt: HashMap<i32, Option<String>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|state| f(&mut state.borrow_mut()))
}

pub(crate) fn clear_campaign() {
    with(|state| *state = State::default());
}

fn key_of(name: &str) -> String {
    name.strip_suffix(".dds")
        .unwrap_or(name)
        .to_ascii_lowercase()
}

/// The creature the character creation screen shows, or none to remove it. The same creature
/// again changes nothing.
pub fn set_paperdoll(creature: Option<Creature>) {
    with(|s| s.paperdoll.wanted = creature);
}

/// The paperdoll's camera preset (`Paperdoll.SetCameraPreset`).
pub fn set_camera_preset(preset: u8) {
    with(|s| s.paperdoll.preset = preset);
}

/// Turn the paperdoll by `degrees` (`Paperdoll.RotatePaperdollLeft` and `Right`).
pub fn rotate_paperdoll(degrees: f32) {
    with(|s| s.paperdoll.turn += degrees);
}

/// The hero the new game made: the player's portrait and models come from it.
pub fn set_hero(creature: Creature) {
    with(|s| {
        s.hero = Some(creature);
        s.asked.retain(|name, _| !name.contains("_hero"));
        s.pictures.retain(|name, _| !name.contains("_hero"));
    });
}

/// Ask for the portrait `name` of `creature`, seen by the camera of the row for `tag`. Asking for
/// the same picture again does nothing. A `creature` of None is read from the blueprint `resref`.
pub fn request_portrait(name: &str, tag: &str, creature: Option<Creature>, resref: &str) {
    let key = key_of(name);
    with(|s| {
        if s.asked.get(&key).is_some_and(|c| *c == creature) {
            return;
        }
        s.asked.insert(key.clone(), creature.clone());
        s.pending.retain(|r| key_of(&r.name) != key);
        s.pending.push(Request {
            name: key,
            tag: tag.to_string(),
            creature,
            resref: resref.to_string(),
            body: None,
        });
    });
}

/// Ask for the whole-body picture `name` of a creature (`creature`, or the blueprint `resref`), `size` pixels, wearing
/// `equipped`. Asking again with the same gear and size does nothing; a change of either renders it again.
pub fn request_body(
    name: &str,
    creature: Option<Creature>,
    resref: &str,
    equipped: Vec<dragonage::creature::EquippedItem>,
    size: (u32, u32),
) {
    let key = key_of(name);
    let body = Body { size, equipped };
    with(|s| {
        if s.asked_body
            .get(&key)
            .is_some_and(|(b, c)| *b == body && *c == creature.is_some())
        {
            return;
        }
        s.asked_body
            .insert(key.clone(), (body.clone(), creature.is_some()));
        s.pending.retain(|r| key_of(&r.name) != key);
        s.pending.push(Request {
            name: key,
            tag: String::new(),
            creature,
            resref: resref.to_string(),
            body: Some(body),
        });
    });
}

/// The hero a new game made, or a loaded save's hero: the creature the paper doll shows for the player.
pub fn hero_creature() -> Option<Creature> {
    with(|s| s.hero.clone())
}

/// Whether the picture `name` has been rendered.
pub fn has_picture(name: &str) -> bool {
    with(|s| s.pictures.contains_key(&key_of(name)))
}

/// The picture of party member `id`: asks for it (the hero's from the paperdoll's creature, the others' from
/// their blueprint) and returns its image name once it has been rendered. None while it is not rendered.
pub fn member_picture(world: &World, id: ObjectId) -> Option<String> {
    let object = world.object(id)?;
    if let Some(picture) = prebuilt_picture(world.resources(), world.appearance_type(id)) {
        return Some(picture);
    }
    let is_hero = Some(id) == world.hero();
    let name = if is_hero {
        format!("{IMAGE_PREFIX}hero")
    } else {
        format!("{IMAGE_PREFIX}{}", object.tag.to_ascii_lowercase())
    };
    let (creature, resref) = if is_hero {
        (with(|s| s.hero.clone()), "default_player".to_string())
    } else {
        (None, object.resref.clone())
    };
    request_portrait(&name, &object.tag, creature, &resref);
    has_picture(&name).then_some(name)
}

/// The picture `portraits.gda` gives a creature of appearance row `appearance` instead of a head render (its
/// `Override`, a texture such as the wolf's `portrait_49`): the row of that appearance with no tag.
fn prebuilt_picture(rm: &ResMan, appearance: i32) -> Option<String> {
    if let Some(known) = with(|s| s.prebuilt.get(&appearance).cloned()) {
        return known;
    }
    let picture = read_prebuilt(rm, appearance);
    with(|s| s.prebuilt.insert(appearance, picture.clone()));
    picture
}

fn read_prebuilt(rm: &ResMan, appearance: i32) -> Option<String> {
    let table =
        Table::from_gda(&rm.get("portraits", filetype::from_extension("gda")?).ok()?).ok()?;
    (0..table.row_count())
        .filter_map(|i| table.row(i))
        .find(|row| {
            row.is_empty("Tag") && !row.is_empty("Override") && row.int("Appearance") == appearance
        })
        .map(|row| row.string("Override").to_string())
}

/// The portraits of the party on the HUD: asks for each member's picture, and its summon's, and points the
/// `Party.Members.<i>.Portrait` (`Party.Summons.<i>.Portrait`) at it once it exists. Call before the tokens are
/// delivered.
pub fn feed_party(hud: &mut GuiManager, world: &World) {
    let summons: Vec<ObjectId> = world
        .party()
        .into_iter()
        .filter(|&id| world.is_summon(id))
        .collect();
    for (slot, id) in dragonage::hud_backend::party_slots(world)
        .into_iter()
        .enumerate()
    {
        let summon = summons
            .iter()
            .copied()
            .find(|&s| world.summoner_of(s) == Some(id));
        for (token, id) in [("Members", Some(id)), ("Summons", summon)] {
            if let Some(name) = id.and_then(|id| member_picture(world, id)) {
                hud.set_value(
                    &format!("Party.{token}.{slot}.Portrait"),
                    HostValue::String(name.as_str().into()),
                );
            }
        }
    }
}

/// The picture's size, for the GUI's image sizes.
pub fn image_size(name: &str) -> Option<(u32, u32)> {
    with(|s| s.pictures.get(&key_of(name)).map(|p| (p.width, p.height)))
}

/// Where the GUI finds the picture `name`: its own texture, whole.
pub fn image_location(name: &str) -> Option<(String, Placement)> {
    let key = key_of(name);
    with(|s| s.pictures.contains_key(&key)).then(|| (key, Placement::whole()))
}

/// The revision of the texture `texture` (0 if it is not a picture): it changes whenever the
/// picture is rendered again.
pub fn image_revision(texture: &str) -> u64 {
    with(|s| s.pictures.get(texture).map_or(0, |p| p.revision))
}

/// The pixels of the picture, for the GUI to upload.
pub fn image_texture(texture: &str) -> Option<Texture> {
    with(|s| {
        s.pictures.get(texture).map(|p| Texture {
            name: texture.to_string(),
            width: p.width,
            height: p.height,
            rgba: p.rgba.as_ref().clone(),
            compressed: None,
        })
    })
}

/// Build what was asked for, and step the paperdoll by `seconds`. Call once a frame.
pub fn pump(gpu: &Gpu, renderer: &Renderer, rm: &ResMan, seconds: f32) {
    // ORIGINS_PORTRAITS=<resref>,<resref>: portraits of these blueprints (a creature's blueprint
    // and tag are the same for the companions), for ORIGINS_PORTRAIT_DUMP to save
    if let Some(list) = std::env::var_os("ORIGINS_PORTRAITS") {
        for resref in list.to_string_lossy().split(',').filter(|r| !r.is_empty()) {
            request_portrait(&format!("{IMAGE_PREFIX}{resref}"), resref, None, resref);
        }
    }
    // The paperdoll: rebuilt when the creature changed
    let wanted = with(|s| {
        let p = &mut s.paperdoll;
        match (&p.wanted, &p.built) {
            (Some(w), Some((b, _))) if w == b => None,
            (Some(w), _) => Some(w.clone()),
            (None, Some(_)) => {
                p.built = None;
                p.stage.take();
                None
            }
            (None, None) => None,
        }
    });
    if let Some(creature) = wanted {
        with(|s| {
            s.paperdoll
                .stage
                .get_or_init(|| match CreatorStage::load(rm, gpu, renderer) {
                    Ok(stage) => Some(stage),
                    Err(error) => {
                        eprintln!("portrait: creator stage: {error:#}");
                        None
                    }
                });
        });
        match with(|s| {
            CreatureView::new(
                rm,
                gpu,
                renderer,
                &creature,
                s.paperdoll.stage.get().and_then(Option::as_ref),
            )
        }) {
            Ok(view) => {
                // The creation screen's own portrait comes from the same models
                let camera = view.portrait_camera(&PortraitCamera::default());
                match view.render_image(gpu, renderer, &camera, (PORTRAIT_SIZE, PORTRAIT_SIZE)) {
                    Ok(image) => store_picture(CHARGEN_PORTRAIT, image),
                    Err(e) => eprintln!("portrait: {e:#}"),
                }
                with(|s| {
                    s.paperdoll.built = Some((creature, view));
                    s.paperdoll.drawn_turn = 0.0;
                });
            }
            Err(e) => {
                eprintln!("portrait: paperdoll: {e:#}");
                // Do not try again until the creature changes
                with(|s| s.paperdoll.built = None);
            }
        }
    }
    with(|s| {
        let p = &mut s.paperdoll;
        if let Some((_, view)) = &p.built {
            p.time += seconds;
            view.pose(gpu, renderer, p.time);
        }
    });

    for _ in 0..BUILDS_PER_FRAME {
        let Some(request) = with(|s| (!s.pending.is_empty()).then(|| s.pending.remove(0))) else {
            break;
        };
        if let Err(e) = render_portrait(gpu, renderer, rm, &request) {
            eprintln!("portrait: {}: {e:#}", request.name);
        }
    }
}

/// Render one portrait picture.
fn render_portrait(gpu: &Gpu, renderer: &Renderer, rm: &ResMan, request: &Request) -> Result<()> {
    let mut creature = request
        .creature
        .clone()
        .or_else(|| area_scene::blueprint_creature(rm, &request.resref))
        .ok_or_else(|| anyhow!("no creature for blueprint {:?}", request.resref))?;
    let view_of = |creature: &Creature| CreatureView::new(rm, gpu, renderer, creature, None);
    if let Some(body) = &request.body {
        // The whole body, worn as the world has it: the gear replaces the blueprint's
        creature.equipped = body.equipped.clone();
        let view = view_of(&creature)?;
        let camera = view.body_camera(BODY_TURN);
        let image = view.render_image(gpu, renderer, &camera, body.size)?;
        store_picture(&request.name, image);
        return Ok(());
    }
    let view = view_of(&creature)?;
    let camera = view.portrait_camera(&PortraitCamera::of_tag(rm, &request.tag));
    let size = (PORTRAIT_SIZE, PORTRAIT_SIZE);
    let image = view.render_image(gpu, renderer, &camera, size)?;
    store_picture(&request.name, image);
    Ok(())
}

/// The turn of a whole-body picture from the front, in degrees: a three-quarter view of the body.
const BODY_TURN: f32 = 20.0;

/// Keep `image` as the picture `name`, as a new revision.
fn store_picture(name: &str, image: image::RgbaImage) {
    // ORIGINS_PORTRAIT_DUMP=<directory> saves each picture as a PNG, for looking at them
    if let Some(dir) = std::env::var_os("ORIGINS_PORTRAIT_DUMP") {
        let path = std::path::Path::new(&dir).join(format!("{}.png", key_of(name)));
        if let Err(e) = image.save(&path) {
            eprintln!("portrait: {}: {e}", path.display());
        }
    }
    with(|s| {
        s.revisions += 1;
        let revision = s.revisions;
        s.pictures.insert(
            key_of(name),
            Picture {
                revision,
                width: image.width(),
                height: image.height(),
                rgba: Arc::new(image.into_raw()),
            },
        );
    });
}

/// Draw the paperdoll into `target` (with `depth`), if there is one. True when it was drawn: the
/// target is then painted, and the screen over it must not clear it.
pub fn draw_paperdoll(
    gpu: &Gpu,
    renderer: &Renderer,
    depth: &wgpu::TextureView,
    target: &wgpu::TextureView,
    size: (u32, u32),
) -> bool {
    with(|s| {
        let p = &mut s.paperdoll;
        let (Some(_), Some((_, view))) = (&p.wanted, &p.built) else {
            return false;
        };
        if let Some(stage) = p.stage.get().and_then(Option::as_ref) {
            if p.drawn_turn != p.turn {
                let turn = Mat4::from_translation(stage.origin)
                    * Mat4::from_rotation_z(-p.turn.to_radians())
                    * Mat4::from_translation(-stage.origin);
                for (index, draw) in view.scene.draws.iter().enumerate() {
                    renderer.set_transform(gpu, &view.gpu_scene, index, turn * draw.transform);
                }
                p.drawn_turn = p.turn;
            }
            let camera = stage.camera(view, p.preset == 1);
            let projection = camera.view_proj(size.0 as f32 / size.1.max(1) as f32);
            renderer.draw_cleared(
                gpu,
                &stage.scene,
                target,
                depth,
                projection,
                PAPERDOLL_CLEAR,
                size,
            );
            renderer.draw_over(gpu, &view.gpu_scene, target, depth, projection);
        } else {
            let camera = if p.preset == 1 {
                view.head_camera(p.turn.clamp(-HEAD_TURN_MAX, HEAD_TURN_MAX))
            } else {
                view.body_camera(p.turn)
            };
            let fit = Fit::new(STAGE, size);
            let stand = fit.offset.0 + STAND_X * STAGE.0 as f32 * fit.scale;
            let shift = 2.0 * stand / size.0.max(1) as f32 - 1.0;
            view.draw(
                gpu,
                renderer,
                &camera,
                target,
                depth,
                size,
                shift,
                PAPERDOLL_CLEAR,
            );
        }
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clip_shift_moves_a_point_sideways_by_its_w() {
        let p = clip_shift(0.5) * Vec4::new(0.25, 0.1, 0.3, 2.0);
        assert_eq!(p, Vec4::new(1.25, 0.1, 0.3, 2.0));
    }

    #[test]
    fn picture_names_ignore_case_and_the_extension() {
        assert_eq!(key_of("ORIGINS_ENGINE_Portrait_Hero.dds"), "origins_engine_portrait_hero");
    }

    #[test]
    fn the_default_portrait_camera_is_the_tables_default_row() {
        let row = PortraitCamera::default();
        assert_eq!((row.pitch, row.rotation, row.distance), (-7.5, 23.5, 0.675));
    }

    #[test]
    fn the_portrait_lens_puts_the_chin_at_the_rim_fraction() {
        // The default row's distance, and a chin 10 cm under the head bone
        let fov = portrait_fov(0.675, CHIN_BELOW_HEAD);
        let half = 0.675 * (fov / 2.0).tan();
        assert!(
            (CHIN_BELOW_HEAD / half - CHIN_AT_RIM).abs() < 1e-4,
            "chin at {} of the half height, want {CHIN_AT_RIM}",
            CHIN_BELOW_HEAD / half
        );
    }
}
