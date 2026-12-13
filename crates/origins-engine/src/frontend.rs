//! The front end: the Dragon Age start menu, drawn from its Scaleform movie, and the 3D area it
//! starts. Also `--gui`, which renders any GFX movie headless to a PNG.
//!
//! The window runs the start menu (`startmenu2.gfx`) over a black background. The menu's Play
//! button (the `LoadModule` fscommand) loads the campaign's entry area and switches to the 3D view
//! with a fly camera. Escape returns to the menu. `QuitGame` exits.
//!
//! Controls in the 3D view: W/A/S/D move, Q/E go down and up, Shift moves faster, left-drag looks
//! around, the mouse wheel moves forward and back, Escape returns to the menu.

use dragonage::det::{HashMap, HashSet};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use aurora::filetype;
use aurora::resman::ResMan;
use dragonage::area::load_area;
use dragonage::campaign::Campaign;
use dragonage::chargen;
use dragonage::creature::Creature;
use dragonage::world::World;
use flash::avm::HostValue;
use glam::Vec3;
use nwscript::ObjectId;
use viewer::camera::{Camera, MAX_PITCH, UP};
use viewer::gpu::{self, Gpu, GpuScene, Renderer};
use viewer::gui::{self, Fit, GuiRenderer, ImageSource, Placement};
use viewer::profile;
use viewer::scene::{Scene, Texture};
use viewer::window::{FrameTime, Host, Live};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorIcon, CustomCursor, Fullscreen, Window, WindowId};

use crate::audio::AppAudio;
use crate::gui_manager::{trace_enabled, GuiManager, Requests};
use crate::newgame::{self, Finish, NewGame};
use crate::play::{self, Play};
use crate::portrait;
use crate::video::Playlist;
use crate::{area_scene, Options};

/// The movie the start menu is drawn from. Its module list and Play button load a campaign.
pub const START_MENU: &str = "startmenu2";

/// The Other Campaigns movie reads this list. Origins and Awakening have their own New Game screen.
fn publish_other_campaigns(screens: &mut GuiManager, playable: &[Campaign]) {
    let text = |value: &aurora::locstring::LocString| {
        value
            .get(0, aurora::locstring::Gender::Male)
            .or_else(|| value.strings.first().map(|(_, text)| text.as_str()))
            .unwrap_or_default()
            .to_owned()
    };
    let other = playable.iter().filter(|campaign| {
        !campaign.uid.eq_ignore_ascii_case(chargen::MODULE_ORIGINS)
            && !campaign.uid.eq_ignore_ascii_case(chargen::MODULE_AWAKENING)
    });
    for (index, campaign) in other.enumerate() {
        let member = format!("Client.ModuleInfoList.{index}");
        screens.set_value_of(START_MENU, &member, HostValue::Number(index as f64));
        for (field, value) in [
            ("Name", campaign.uid.clone()),
            ("DisplayName", text(&campaign.name)),
            ("Description", text(&campaign.description)),
        ] {
            screens.set_value_of(
                START_MENU,
                &format!("{member}.{field}"),
                HostValue::String(value.into()),
            );
        }
    }
}

/// Radians per pixel of drag, as in the window viewer.
const LOOK_SENSITIVITY: f32 = 0.005;
/// Milliseconds per frame of the GUI in headless mode: 60 frames a second.
const FRAME_MS: u32 = 17;
/// The window's size, in logical pixels.
const WINDOW_SIZE: (f64, f64) = (1024.0, 768.0);

/// The GUI's texture atlases, which Dragon Age packs its images into. Each description is an XML
/// file that names the atlas texture and the place of every image in it.
const ATLASES: [&str; 20] = [
    "atl_shared_dxt1_dat",
    "atl_shared_dxt5_dat",
    "atl_startmenu2_dxt1_dat",
    "atl_startmenu2_dxt5_dat",
    "atl_newgame_dxt5_dat",
    "atl_chargen_dxt1_dat",
    "atl_chargen_dxt5_dat",
    "atl_chanters_dxt5_dat",
    "atl_credits_dxt5_dat",
    "atl_deathscree_dxt1_dat",
    "atl_deathscree_dxt5_dat",
    "atl_debug_dxt5_dat",
    "atl_fademap_dxt1_dat",
    "atl_fademap_dxt5_dat",
    "atl_guicommuni_dxt5_dat",
    "atl_guiscreens_dxt5_dat",
    "atl_itemupgrad_dxt5_dat",
    "atl_load_town_dxt5_dat",
    "atl_prccontent_dxt5_dat",
    "atl_purchaseco_dxt5_dat",
];

/// One image of an atlas: the atlas texture (by name), and the image's place in it.
#[derive(Debug, Clone)]
struct Atlas {
    texture: String,
    place: Placement,
}

/// The images the GUI names: those in the atlases, and those that are textures of their own.
pub(crate) struct GameImages {
    rm: Arc<ResMan>,
    /// By file name, lowercase, with its extension (`startmenu2_id1.dds`).
    atlases: HashMap<String, Atlas>,
}

impl GameImages {
    pub(crate) fn new(rm: Arc<ResMan>) -> GameImages {
        let mut atlases = HashMap::default();
        let xml = filetype::from_extension("xml");
        for name in ATLASES {
            let Some(xml) = xml else { break };
            match rm.get(name, xml) {
                Ok(bytes) => parse_atlas(&String::from_utf8_lossy(&bytes), &mut atlases),
                Err(e) => eprintln!("warning: GUI atlas {name}: {e}"),
            }
        }
        // Awakening's own icons (`classico_SpiritWarrior`, `classico_Keeper`, the new abilities': `core_ep1`'s
        // guiexport.erf), mounted only with that campaign (pass 797)
        for name in ["atl_ico_ep1_dxt1_dat", "atl_ico_ep1_dxt5_dat"] {
            if let Some(xml) = xml {
                if let Ok(bytes) = rm.get(name, xml) {
                    parse_atlas(&String::from_utf8_lossy(&bytes), &mut atlases);
                }
            }
        }
        GameImages { rm, atlases }
    }
}

impl GameImages {
    /// The size in pixels of the image `name`: the one the atlas gives it, or else the texture's own.
    pub(crate) fn size(&mut self, name: &str) -> Option<(u32, u32)> {
        if name
            .trim_end_matches(".dds")
            .eq_ignore_ascii_case("mapmask")
        {
            return Some((256, 256));
        }
        if let Some(size) = portrait::image_size(name) {
            return Some(size);
        }
        // A picture on disk (the screenshots gallery's `FILE:<path>`): its own size
        if let Some(path) = name.strip_prefix(FILE_PREFIX) {
            return file_image_size(path);
        }
        if let Some(atlas) = self.atlases.get(&name.to_ascii_lowercase()) {
            return Some(atlas.place.size);
        }
        let stem = name.strip_suffix(".dds").unwrap_or(name);
        let bytes = self.rm.get(stem, filetype::from_extension("dds")?).ok()?;
        let image = render::dds::parse(&bytes).ok()?;
        Some((image.width, image.height))
    }
}

/// The prefix of a bitmap that is a DDS file on disk rather than a resource: `FILE:<path>`, as the save
/// screen gives its slot's `screen.dds`. The movie adds the prefix itself (`LoadImageFixedSize("FILE:" + path)`).
const FILE_PREFIX: &str = "FILE:";

/// The size of the picture file `path`: a PNG or JPEG by its header, a DDS by its own.
fn file_image_size(path: &str) -> Option<(u32, u32)> {
    if path.to_ascii_lowercase().ends_with(".dds") {
        let image = render::dds::parse(&std::fs::read(path).ok()?).ok()?;
        return Some((image.width, image.height));
    }
    image::image_dimensions(path).ok()
}

/// The picture file `path` as a texture named `name`: a DDS as the save screen's `screen.dds` is, any other format
/// (the port's screenshots are PNG) decoded to RGBA.
fn load_file_image(name: &str, path: &str) -> Option<Texture> {
    if path.to_ascii_lowercase().ends_with(".dds") {
        let bytes = std::fs::read(path).ok()?;
        return viewer::assets::decode_dds_bytes(name, &bytes).ok();
    }
    let rgba = image::open(path).ok()?.to_rgba8();
    Some(Texture {
        name: name.to_string(),
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
        compressed: None,
    })
}

impl ImageSource for GameImages {
    fn locate(&mut self, name: &str) -> Option<(String, Placement)> {
        if name.starts_with(FILE_PREFIX) {
            return Some((name.to_string(), Placement::whole()));
        }
        if let Some(live) = portrait::image_location(name) {
            return Some(live);
        }
        if let Some(atlas) = self.atlases.get(&name.to_ascii_lowercase()) {
            return Some((atlas.texture.clone(), atlas.place));
        }
        let stem = name.strip_suffix(".dds").unwrap_or(name);
        Some((stem.to_string(), Placement::whole()))
    }

    fn load(&mut self, texture: &str) -> Option<Texture> {
        if let Some(path) = texture.strip_prefix(FILE_PREFIX) {
            return load_file_image(texture, path);
        }
        portrait::image_texture(texture)
            .or_else(|| viewer::assets::decode_texture(&self.rm, texture).ok())
    }

    fn revision(&self, texture: &str) -> u64 {
        if let Some(path) = texture.strip_prefix(FILE_PREFIX) {
            // A file that is written again (a save over the slot) is uploaded again
            return std::fs::metadata(path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64);
        }
        portrait::image_revision(texture)
    }
}

/// The images of one atlas description, into `out`: `<AtlasTexture Name=..>` holds
/// `<SourceTexture Name=.. OffsetAndScale_V2=".." OriginalImageSize="..">` entries.
fn parse_atlas(text: &str, out: &mut HashMap<String, Atlas>) {
    use quick_xml::events::{BytesStart, Event};

    fn attribute(e: &BytesStart, key: &str) -> Option<String> {
        e.attributes()
            .flatten()
            .find(|a| a.key.as_ref() == key.as_bytes())
            .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
    }
    fn numbers<const N: usize>(text: &str) -> Option<[f32; N]> {
        let mut values = [0.0f32; N];
        let mut parts = text.split_whitespace();
        for v in &mut values {
            *v = parts.next()?.parse().ok()?;
        }
        Some(values)
    }

    let mut reader = quick_xml::Reader::from_str(text);
    let mut texture = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) if e.name().as_ref() == b"AtlasTexture" => {
                let name = attribute(&e, "Name").unwrap_or_default();
                texture = name.strip_suffix(".dds").unwrap_or(&name).to_string();
            }
            Ok(Event::Start(e) | Event::Empty(e)) if e.name().as_ref() == b"SourceTexture" => {
                let Some(name) = attribute(&e, "Name") else {
                    continue;
                };
                let scale =
                    attribute(&e, "OffsetAndScale_V2").or_else(|| attribute(&e, "OffsetAndScale"));
                let size = attribute(&e, "OriginalImageSize");
                let (Some([u0, v0, us, vs]), Some([w, h])) = (
                    scale.as_deref().and_then(numbers::<4>),
                    size.as_deref().and_then(numbers::<2>),
                ) else {
                    continue;
                };
                out.insert(
                    name.to_ascii_lowercase(),
                    Atlas {
                        texture: texture.clone(),
                        place: Placement {
                            offset: [u0, v0],
                            scale: [us, vs],
                            size: (w as u32, h as u32),
                        },
                    },
                );
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

/// The Flash key code of a key, as the GUI scripts read it (Key.getCode()).
pub(crate) fn flash_key(code: KeyCode) -> Option<u32> {
    use KeyCode::*;
    let letter = |c: KeyCode| -> Option<u32> {
        let ascii = match c {
            KeyA => 'A',
            KeyB => 'B',
            KeyC => 'C',
            KeyD => 'D',
            KeyE => 'E',
            KeyF => 'F',
            KeyG => 'G',
            KeyH => 'H',
            KeyI => 'I',
            KeyJ => 'J',
            KeyK => 'K',
            KeyL => 'L',
            KeyM => 'M',
            KeyN => 'N',
            KeyO => 'O',
            KeyP => 'P',
            KeyQ => 'Q',
            KeyR => 'R',
            KeyS => 'S',
            KeyT => 'T',
            KeyU => 'U',
            KeyV => 'V',
            KeyW => 'W',
            KeyX => 'X',
            KeyY => 'Y',
            KeyZ => 'Z',
            _ => return None,
        };
        Some(ascii as u32)
    };
    if let Some(code) = letter(code) {
        return Some(code);
    }
    Some(match code {
        Digit0 => 48,
        Digit1 => 49,
        Digit2 => 50,
        Digit3 => 51,
        Digit4 => 52,
        Digit5 => 53,
        Digit6 => 54,
        Digit7 => 55,
        Digit8 => 56,
        Digit9 => 57,
        Backspace => 8,
        Tab => 9,
        Enter => 13,
        ShiftLeft | ShiftRight => 16,
        ControlLeft | ControlRight => 17,
        Escape => 27,
        Space => 32,
        PageUp => 33,
        PageDown => 34,
        End => 35,
        Home => 36,
        ArrowLeft => 37,
        ArrowUp => 38,
        ArrowRight => 39,
        ArrowDown => 40,
        Insert => 45,
        Delete => 46,
        _ => return None,
    })
}

/// The 3D area the menu started: the playable game, its scene on the GPU, and the camera.
struct World3d {
    /// The game: the world, the hero, the HUD, the conversations and the cutscenes.
    play: Play,
    /// The CPU scene, which the game reads for its poses.
    cpu: Scene,
    gpu_scene: GpuScene,
    camera: Camera,
}

/// The hero of a new game, to be placed in the area it starts in.
struct NewHero<'a> {
    creature: &'a Creature,
    /// The waypoint tag the hero starts at.
    waypoint: &'a str,
    /// The blueprint the hero's stats come from, and its class (1 warrior, 2 mage, 3 rogue).
    blueprint: &'a str,
    class: u32,
    /// The typed name (empty keeps the blueprint's name).
    name: &'a str,
    /// The game's difficulty (`difficulty.gda` row), set before the module starts.
    difficulty: i32,
    creation_exit: i32,
    awakening_creation: Option<AwakeningCreation<'a>>,
}

struct AwakeningCreation<'a> {
    background: u32,
    imported_save: Option<&'a dragonage::save_session::Restore>,
}

/// Load `area_name` of `campaign` as the game does, and start playing it: the world with its
/// scripts, the area's scene on the GPU, and the hero at the start waypoint. The hero is the
/// player blueprint when `hero` is None. `chargen` is the creation's world and its hero, when the
/// game starts from character creation: the module is loaded in it already, and the hero keeps the
/// attributes the creation script gave it. The sound moves into the game.
#[allow(clippy::too_many_arguments)]
fn load_world(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    campaign: &Campaign,
    area_name: &str,
    gpu: &Gpu,
    renderer: &Renderer,
    hero: Option<NewHero<'_>>,
    chargen: Option<(World, ObjectId)>,
    audio: &mut Option<AppAudio>,
    size: (u32, u32),
    fly: bool,
    hud: bool,
    restore: Option<&dragonage::save_session::Restore>,
) -> Result<World3d> {
    // The hero fights through the rules scripts: stats from the blueprint, events to
    // `player_core` (as the engine's player character, unverified)
    let created_character = chargen.is_some();
    let (mut world, pc) = match chargen {
        Some(made) => made,
        None => {
            let mut world = World::new(rm.clone());
            world.set_resource_names(names);
            world.load_module(campaign)?;
            let pc = world.create_fake_pc();
            (world, pc)
        }
    };
    // The difficulty is set before the module starts, so its scripts read it
    // (`DAO_DIFFICULTY` overrides it for the harness: 0 casual, 1 normal, 2 hard, 3 nightmare)
    let difficulty = std::env::var("DAO_DIFFICULTY")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or_else(|| {
            hero.as_ref()
                .map_or(chargen::DIFFICULTY_NORMAL, |h| h.difficulty)
        });
    if let Some(show) = crate::options_file::saved()
        .iter()
        .find_map(|(name, value)| {
            (name == "GameOptions.ShowSpecialMoveFloaties")
                .then(|| value.parse::<f64>().ok())
                .flatten()
        })
    {
        world.set_special_move_floaties(show != 0.0);
    }
    world.set_graphics_detail(crate::options_file::saved_graphics_detail());
    world.set_show_gore(crate::options_file::flag("GameOptions.ShowGore", true));
    world.set_difficulty(difficulty);
    let (blueprint, class) = hero
        .as_ref()
        .map_or(("default_player", 1), |h| (h.blueprint, h.class));
    if let Some(o) = world.object_mut(pc) {
        // An Origins Warden keeps the player template after wearing the origin's starting kit.
        o.resref =
            if created_character && campaign.uid.eq_ignore_ascii_case(chargen::MODULE_ORIGINS) {
                "default_player"
            } else {
                blueprint
            }
            .to_string();
        o.script = Some("player_core".to_string());
        o.active = true;
        o.enable_events(true);
        if let Some(name) = hero.as_ref().map(|h| h.name).filter(|n| !n.is_empty()) {
            o.name = name.to_string();
        }
    }
    // Harness: `DAO_HERO_LEVEL` sets the hero's starting level (default 1)
    let hero_level = std::env::var("DAO_HERO_LEVEL")
        .ok()
        .and_then(|v| v.parse::<i32>().ok());
    let awakening_creation = hero
        .as_ref()
        .and_then(|hero| hero.awakening_creation.as_ref());
    let imported = awakening_creation.is_some_and(|creation| creation.imported_save.is_some());
    if !imported || hero_level.is_some() {
        world.set_player_class(pc, class as i32, hero_level.unwrap_or(1));
    }
    // Harness: play the blueprint as another race (`default_hm_noble` is an elf)
    if let Some(race) = std::env::var("DAO_HERO_RACE")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
    {
        world.set_creature_race(pc, race);
    }
    // A loaded save does not run the module's start (the intro cutscene is a new game's)
    if let Some(restore) = restore {
        world.enter_module_from_save(pc);
        // Before the area's Enter script, which checks them (see restore_plots_and_variables)
        world.restore_plots_and_variables(restore);
    } else {
        world.enter_module(pc);
    }
    let exit = hero.as_ref().map_or(0, |hero| hero.creation_exit);
    let origins_start =
        if created_character && campaign.uid.eq_ignore_ascii_case(chargen::MODULE_ORIGINS) {
            world.finish_origins_creation(pc, exit)
        } else {
            None
        };
    let creation_start = awakening_creation
        .map(|creation| {
            match creation.imported_save {
                Some(source) => world.finish_awakening_import(pc, source),
                None => world.finish_awakening_creation(pc, creation.background, exit == 1),
            }
            .context("Awakening's creation script did not request the opening area")
        })
        .transpose()?
        .or(origins_start);
    // Initialize complete equipment sets after Awakening has fitted either starting kit.
    if created_character && restore.is_none() {
        world.fire_starting_equipment(pc);
    }
    let waypoint = hero.as_ref().map(|h| h.waypoint).unwrap_or_default();
    let (area_name, waypoint) = creation_start
        .as_ref()
        .map_or((area_name, waypoint), |(area, waypoint)| {
            (area.as_str(), waypoint.as_str())
        });
    let node = campaign
        .area_node(area_name)
        .ok_or_else(|| anyhow!("campaign {} has no area {area_name}", campaign.uid))?;
    let area = load_area(rm, &node.area, &node.environment)
        .with_context(|| format!("loading area {area_name}"))?;
    // A save load fires the save's area load events, not the first entry's (see AREA_LOAD_SAVE_ORDER)
    if restore.is_some() {
        world.enter_area_from_save(&area)?;
    } else {
        world.enter_area(&area)?;
    }
    // A loaded save puts its stats, money, items and companions into the session before the scene
    if let Some(restore) = restore {
        for warning in world.apply_restore(pc, restore)? {
            eprintln!("warning: {warning}");
        }
        // Harness (pass 724): a save the port wrote before the writer kept the new-game hero's race holds race 0 for it (the
        // restore then sets the record's race to 0, over `DAO_HERO_RACE`): the knob plays the hero as that race again, as before
        // the restore
        if let Some(race) = std::env::var("DAO_HERO_RACE")
            .ok()
            .and_then(|v| v.parse::<i32>().ok())
        {
            world.set_creature_race(pc, race);
        }
        if std::env::var_os("ORIGINS_CAM_LOG").is_some() {
            eprintln!(
                "load: hero effects (kind, ability): {:?}",
                restore
                    .hero
                    .effects
                    .iter()
                    .map(|e| (e.kind, e.ability))
                    .collect::<Vec<_>>()
            );
            let name = |id: Option<nwscript::ObjectId>| {
                id.and_then(|id| world.object(id).map(|o| o.resref.clone()))
            };
            eprintln!(
                "load: saved leader {:?}; party_leader() {:?}; hero {:?}; members {:?}",
                restore.party_leader,
                name(world.party_leader()),
                name(Some(pc)),
                world
                    .party()
                    .into_iter()
                    .map(|id| name(Some(id)))
                    .collect::<Vec<_>>()
            );
        }
    }
    let creature = match &hero {
        Some(hero) => {
            // The save's hero is the player's picture and paper doll (its appearance is the save's)
            portrait::set_hero(hero.creature.clone());
            Some(hero.creature.clone())
        }
        None => area_scene::hero_blueprint(rm),
    };
    let scene = area_scene::build_instances_as(
        rm,
        &area,
        creature.as_ref(),
        &[],
        &area_scene::Appearances::default(),
        Some(&world),
    )?;
    let setup = play::Setup {
        rm: Arc::clone(rm),
        campaign: campaign.clone(),
        world,
        area,
        scene,
        hero: pc,
        audio: None,
        script: Vec::new(),
        names: names.to_vec(),
        waypoint: restore.is_none().then(|| waypoint.to_string()),
        hero_creature: hero.map(|h| h.creature.clone()),
        hud,
    };
    let (mut play, first) = Play::new(setup)?;
    println!(
        "game scene: {} draws, {} textures, {} palette matrices, {} posed",
        first.draws.len(),
        first.textures.len(),
        first.palette.len(),
        first.poses.len()
    );
    attach_area_audio(&mut play, audio, &node.area, creature.as_ref());
    play.free_camera = fly;
    play.set_size(size);
    let camera = Camera::frame(&first.bounds, 35.0, 20.0, 1.0);
    let gpu_scene = renderer.upload(gpu, &first);
    // The GPU holds the textures now, so the scene keeps none of their pixels
    let mut cpu = first;
    cpu.release_cpu_copies();
    Ok(World3d {
        play,
        cpu,
        gpu_scene,
        camera,
    })
}

fn attach_area_audio(
    play: &mut Play,
    audio: &mut Option<AppAudio>,
    area: &str,
    hero: Option<&Creature>,
) {
    if let Some(mut sound) = audio.take() {
        // The original appends `_f` to a line's voice when the player is a woman (gender 2).
        sound.set_female_player(
            hero.and_then(|c| c.appearance_data.as_ref())
                .and_then(|d| d.gender)
                == Some(2),
        );
        play.set_area_audio(sound, area);
    }
}

/// Everything that exists once the window and surface do.
struct Running {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    front: Front,
    /// The video choice the window last took (see [`Running::apply_video`]); None before the first frame.
    applied_video: Option<(bool, Option<(u32, u32)>)>,
    /// The multisample count last asked of the renderer (the window took the saved choice or the port's 4x at its start).
    applied_samples: u32,
    /// The installed game cursors, with their last selected index.
    cursors: Vec<Option<CustomCursor>>,
    cursor_shown: Option<usize>,
}

impl Running {
    /// Put the window in the mode and size the Options screen chose (`VideoOptions.FullScreen`, `ScreenResIndex`),
    /// when the choice changes. Fullscreen is borderless (the monitor's own mode, so the size applies only to the
    /// window); the surface follows the window's resize event.
    fn apply_video(&mut self) {
        // The vsync choice sets the surface's present mode (off unless the options say on; the original's ini default)
        let vsync = self
            .front
            .requests
            .borrow()
            .vsync
            .or(Some(crate::options_file::saved_vsync()));
        let mode = crate::options_file::present_mode(vsync == Some(true));
        if mode != self.config.present_mode {
            self.config.present_mode = mode;
            self.surface.configure(&self.front.gpu.device, &self.config);
        }
        // The anti-aliasing choice takes effect as it is made (the Options screen sends it at OK): the main view's pipelines
        // are built again for the new sample count
        let asked = self.front.requests.borrow().antialias;
        if let Some(samples) = asked.filter(|&n| n != self.applied_samples) {
            self.applied_samples = samples;
            let used = self.front.renderer.set_samples(&self.front.gpu, samples);
            println!("renderer: {used}x multisampling (the Options screen asked for {samples}x)");
        }
        let choice = {
            let requests = self.front.requests.borrow();
            (requests.fullscreen, requests.window_size)
        };
        if self.applied_video == Some(choice) {
            return;
        }
        self.applied_video = Some(choice);
        let (fullscreen, size) = choice;
        self.window
            .set_fullscreen(fullscreen.then(|| self.fullscreen_mode()));
        if let Some((width, height)) = size {
            let _ = self
                .window
                .request_inner_size(LogicalSize::new(width, height));
        }
    }
}

impl Running {
    /// The fullscreen mode: borderless (the monitor's own mode), unless the config file asks for a `RefreshRate` and the
    /// monitor has a mode of its current size at that rate (see [`crate::options_file::pick_refresh_mode`]), which is
    /// then taken exclusively.
    fn fullscreen_mode(&self) -> Fullscreen {
        let Some(asked) = crate::options_file::value("VideoOptions.RefreshRate") else {
            return Fullscreen::Borderless(None);
        };
        let Some(monitor) = self.window.current_monitor() else {
            return Fullscreen::Borderless(None);
        };
        let size = monitor.size();
        let modes: Vec<_> = monitor.video_modes().collect();
        let listed: Vec<((u32, u32), u32)> = modes
            .iter()
            .map(|m| {
                let s = m.size();
                ((s.width, s.height), m.refresh_rate_millihertz())
            })
            .collect();
        match crate::options_file::pick_refresh_mode(&listed, (size.width, size.height), asked) {
            Some(i) => Fullscreen::Exclusive(modes[i].clone()),
            None => Fullscreen::Borderless(None),
        }
    }
}

/// What the event loop does after a frame: the GUI's `QuitGame` ends the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Control {
    Continue,
    Exit,
}

/// Retail saves identify the campaign. For older saves with no identifier use an unambiguous area;
/// for overlapping areas keep the selected campaign when it contains that area.
fn campaign_for_save<'a>(
    playable: &'a [Campaign],
    current: &'a Campaign,
    uid: &str,
    area: &str,
) -> Result<&'a Campaign> {
    if !uid.is_empty() {
        let named = playable
            .iter()
            .find(|c| {
                c.uid.eq_ignore_ascii_case(uid)
                    || (!c.addin_base.is_empty() && c.addin_base.eq_ignore_ascii_case(uid))
            })
            .with_context(|| format!("save requires unavailable campaign {uid:?}"))?;
        // Older Rust saves wrote the Origins UID for every campaign. An area unique to
        // an installed expansion identifies those saves without overriding a valid UID.
        if uid.eq_ignore_ascii_case(chargen::MODULE_ORIGINS) && named.area_node(area).is_none() {
            let mut candidates = playable.iter().filter(|c| c.area_node(area).is_some());
            if let Some(candidate) = candidates.next() {
                if candidates.next().is_none() {
                    return Ok(candidate);
                }
            }
        }
        return Ok(named);
    }
    if current.area_node(area).is_some() {
        return Ok(current);
    }
    let mut matching = playable.iter().filter(|c| c.area_node(area).is_some());
    let campaign = matching
        .next()
        .with_context(|| format!("no installed campaign contains saved area {area:?}"))?;
    anyhow::ensure!(
        matching.next().is_none(),
        "several campaigns contain saved area {area:?} and the save has no campaign"
    );
    Ok(campaign)
}

/// Prepared separately so an unreadable campaign or save leaves the current game playable.
struct CampaignAssets {
    rm: Arc<ResMan>,
    names: Vec<(String, u16)>,
    screens: GuiManager,
}

/// The front end's state, the same whether a window drives it or a script does. The window
/// turns its events into [`Front::on_key`], [`Front::on_cursor_moved`], [`Front::on_mouse_left`]
/// and [`Front::on_wheel`], runs [`Front::advance`] once a frame with the real time, and
/// [`Front::draw`]s into the surface. A scripted run does the same with its own events and clock.
struct Front {
    rm: Arc<ResMan>,
    names: Vec<(String, u16)>,
    campaign: Campaign,
    requests: Rc<RefCell<Requests>>,
    gpu: Gpu,
    renderer: Renderer,
    /// The renderer of the portraits and the paperdoll, which are never multisampled (see
    /// `Renderer::new`).
    portrait_renderer: Renderer,
    /// The fade of the blur and desaturation behind the book screens, 0 to 1 (`da_blurdesaturate`, see
    /// `viewer::panel_blur`): it rises while one is open and falls when none is, over its `TimeToFade`.
    panel_fade: f32,
    gui: GuiRenderer,
    images: GameImages,
    /// The target's size in pixels. Pointer positions are in the same pixels.
    size: (u32, u32),
    /// The window's physical pixels per logical point (one for offscreen runs).
    hud_scale: f64,
    depth: wgpu::TextureView,
    /// The GUI screens: the start menu at the bottom, and whatever the GUI opens on top.
    screens: GuiManager,
    world: Option<World3d>,
    /// The folder of the save the running game was loaded from: its hero portrait (`Hero.jpg`) goes into the saves written
    /// from it (the port has no JPEG encoder, so a new game's save has no portrait; audit-saves row 5).
    loaded_slot: Option<PathBuf>,
    /// Debug: the played game uses the free fly camera (F10 toggles it).
    fly: bool,
    /// The last pointer position, in pixels, and whether the left button is down.
    cursor: Option<(f64, f64)>,
    dragging: bool,
    keys: HashSet<KeyCode>,
    speed: f32,
    /// Seconds since the front end started, by the frames' time.
    elapsed: f32,
    /// The intro movies, which play over everything until they end. Headless runs have none.
    intro: Option<Playlist>,
    /// The surface format the movies are drawn in.
    format: wgpu::TextureFormat,
    /// Sound for the movies; passed to the world while it is shown. None when headless.
    audio: Option<AppAudio>,
    /// Every campaign the menu can start (Origins, and Awakening when it is installed).
    playable: Vec<Campaign>,
    /// The character creation in progress: its choices, and the screen that makes them.
    newgame: Option<NewGame>,
    stats_overlay: Option<crate::stats_overlay::StatsOverlay>,
    order_panel: Option<crate::stats_overlay::StatsOverlay>,
}

impl Front {
    #[allow(clippy::too_many_arguments)]
    fn new(
        rm: Arc<ResMan>,
        names: Vec<(String, u16)>,
        campaign: Campaign,
        gpu: Gpu,
        renderer: Renderer,
        portrait_renderer: Renderer,
        gui: GuiRenderer,
        size: (u32, u32),
    ) -> Result<Front> {
        let requests = Rc::new(RefCell::new(crate::options_file::startup_requests()));
        let mut screens = GuiManager::new(rm.clone(), &names, requests.clone())?;
        screens.set_base(START_MENU)?;
        let playable = vec![campaign.clone()];
        let images = GameImages::new(rm.clone());
        let depth = depth_view(&gpu, size.0, size.1);
        Ok(Front {
            rm,
            names,
            campaign,
            requests,
            gpu,
            renderer,
            portrait_renderer,
            panel_fade: 0.0,
            gui,
            images,
            size,
            hud_scale: 1.0,
            depth,
            screens,
            world: None,
            loaded_slot: None,
            fly: false,
            cursor: None,
            dragging: false,
            keys: HashSet::default(),
            speed: 10.0,
            elapsed: 0.0,
            intro: None,
            format: gpu::OFFSCREEN_FORMAT,
            audio: None,
            playable,
            newgame: None,
            stats_overlay: None,
            order_panel: None,
        })
    }

    #[cfg(test)]
    fn advance_without_draw(&mut self, dt: Duration) -> Control {
        let control = self.advance_state(dt);
        self.finish_frame(None);
        control
    }

    /// Handle the GUI's pending requests and advance the screens and world by `dt`.
    fn advance_state(&mut self, dt: Duration) -> Control {
        // Harness only: `ORIGINS_FIXED_DT_MS=17` takes every frame's step as that many milliseconds, so a
        // scripted run's particles and animations are repeatable (the wall-clock step varies run to run).
        let fixed_ms = std::env::var("ORIGINS_FIXED_DT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok());
        let dt = fixed_ms.map_or(dt, Duration::from_millis);
        let seconds = dt.as_secs_f32();
        let ms = dt.as_millis() as u32;
        self.elapsed += seconds;
        // Keep shader-driven water and foliage on the same clock as a fixed-step replay.
        // Live play retains the renderer's wall clock.
        self.renderer
            .set_animation_time(fixed_ms.map(|_| self.elapsed));
        if let Some(intro) = self.intro.as_mut() {
            intro.update(seconds);
            if let Some(audio) = self.audio.as_mut() {
                audio.set_video_mute(intro.is_active());
            }
            if intro.is_active() {
                return Control::Continue;
            }
        }
        if self.handle_requests() == Control::Exit {
            return Control::Exit;
        }
        // The token observers of the screens on display (the save list is read through one)
        profile::time("screens update", || {
            self.screens.set_viewport_scale(self.size, self.hud_scale);
            self.screens.deliver_tokens();
            self.screens.update(ms);
        });
        portrait::pump(&self.gpu, &self.portrait_renderer, &self.rm, seconds);
        self.panel_fade = panel_fade_step(self.panel_fade, self.screens.book_open(), seconds);
        self.renderer.set_panel_blur(self.panel_fade);
        if let Some(world) = self.world.as_mut() {
            world.play.set_hud_scale(self.hud_scale);
            if world.play.free_camera {
                fly(&self.keys, self.speed, &mut world.camera, seconds);
            }
            let time = FrameTime {
                dt: seconds,
                elapsed: self.elapsed,
            };
            let live = Live {
                gpu: &self.gpu,
                renderer: &self.renderer,
                scene: &world.gpu_scene,
            };
            profile::time("play update", || {
                world
                    .play
                    .update(time, &world.cpu, &mut world.camera, &live)
            });
            // A new area: its scene replaces the old one, as the window does it
            if let Some(mut scene) = world.play.take_scene() {
                world.gpu_scene =
                    profile::time("area upload", || self.renderer.upload(&self.gpu, &scene));
                let live = Live {
                    gpu: &self.gpu,
                    renderer: &self.renderer,
                    scene: &world.gpu_scene,
                };
                world.play.scene_replaced(&scene, &mut world.camera, &live);
                scene.release_cpu_copies();
                world.cpu = scene;
            }
        } else if let Some(audio) = self.audio.as_mut() {
            audio.update_frontend(self.newgame.is_some(), seconds);
        }
        Control::Continue
    }

    /// Open and close the screens the GUI asked for, then take the requests that end the frame's
    /// work: quit, a module to load, and back to the menu.
    fn handle_requests(&mut self) -> Control {
        self.screens.apply_requests();
        // The in-game menu's Exit Game (confirmed) returns to the start menu
        if self
            .world
            .as_mut()
            .is_some_and(|world| world.play.take_back_to_menu())
        {
            self.back_to_menu();
        }
        // The start menu's save screen sends its commands to the front end's requests; the in-game menu's has its
        // own (the play view's screens), and its Load Game and Save Game were never carried out (pass 203)
        let mut commands = std::mem::take(&mut self.requests.borrow_mut().save_commands);
        if let Some(world) = self.world.as_mut() {
            commands.extend(world.play.take_save_commands());
        }
        for (command, args) in commands {
            self.save_load_command(&command, &args);
        }
        // A script's DoAutoSave: taken even when the option is off, so the ask does not wait for a later frame
        let asked = self
            .world
            .as_mut()
            .is_some_and(|world| world.play.take_autosave());
        if asked && self.requests.borrow().autosave.unwrap_or(true) {
            self.autosave();
        }
        // A script's TakeScreenshot or Screenshot (pass 751): the shot Print Screen takes
        if self
            .world
            .as_mut()
            .is_some_and(|world| world.play.take_screenshot_request())
        {
            match self.take_screenshot() {
                Ok(path) => println!("screenshot: {}", path.display()),
                Err(e) => eprintln!("error: screenshot: {e:#}"),
            }
        }
        // The coronation's SaveGamePostCampaign (pass 749): the save the player can continue from after the ending
        if self
            .world
            .as_mut()
            .is_some_and(|world| world.play.take_post_campaign())
        {
            match self.save_into("PostCampaign") {
                Ok(folder) => println!("post-campaign save: {}", folder.display()),
                Err(e) => eprintln!("error: post-campaign save: {e:#}"),
            }
        }
        // The Options screen's AutoPauseCombat, which the play view reads when a fight starts
        let auto_pause = self.requests.borrow().auto_pause_combat;
        if let Some(world) = self.world.as_mut() {
            world.play.set_auto_pause_combat(auto_pause);
            world
                .play
                .set_plot_assist(self.requests.borrow().plot_assist.unwrap_or(1));
        }
        // The Options screen's gamma, which the main view's curve reads each frame (see `viewer::gamma`)
        if let Some(gamma) = self.requests.borrow().gamma {
            viewer::gamma::set_gamma(gamma);
        }
        // and its frame buffer effects switch (the exe's default is on, ForceLowSettings turns it off; the bloom, depth of
        // field and grades follow it)
        viewer::gamma::set_frame_buffer_effects(crate::options_file::frame_buffer_effects());
        // Only these fields are taken. A request that is still pending (a screen's start that
        // asks for a close, say) must stay in the Requests for the next frame, not be dropped.
        let (quit, load, new_game, back_to_menu) = {
            let mut requests = self.requests.borrow_mut();
            (
                std::mem::take(&mut requests.quit),
                requests.load.take(),
                std::mem::take(&mut requests.new_game),
                std::mem::take(&mut requests.back_to_menu),
            )
        };
        if trace_enabled() && (quit || load.is_some() || new_game || back_to_menu) {
            eprintln!("gui request: quit {quit}, load {load:?}, new game {new_game}, back to menu {back_to_menu}");
        }
        if quit {
            return Control::Exit;
        }
        // The start menu's New Game and the module list's Play send LoadModule. Verified in the
        // binary (FUN_0051b8d0, the LoadModule fscommand): from the start menu, `single player`
        // opens the `NewGame` screen when Awakening (DAO_PRC_EP_1) is installed and authorized;
        // from any other movie (the NewGame screen) the module is started.
        let module =
            load.or_else(|| new_game.then(|| dragonage::chargen::MODULE_ORIGINS.to_string()));
        if let Some(module) = module {
            let from = std::mem::take(&mut self.requests.borrow_mut().load_from);
            let awakening = self
                .playable
                .iter()
                .any(|c| c.uid == dragonage::chargen::MODULE_AWAKENING);
            if from == START_MENU && module == dragonage::chargen::MODULE_ORIGINS && awakening {
                self.open_new_game_screen();
            } else {
                self.begin_character_creation(&module);
            }
        }
        if back_to_menu {
            self.back_to_menu();
        }
        self.run_new_game();
        Control::Continue
    }

    /// The screen that asks which campaign to start (`newgame.gfx`).
    fn open_new_game_screen(&mut self) {
        let names: HashMap<usize, String> = [
            dragonage::chargen::MODULE_ORIGINS,
            dragonage::chargen::MODULE_AWAKENING,
        ]
        .iter()
        .enumerate()
        .filter_map(|(i, uid)| {
            let campaign = self
                .playable
                .iter()
                .find(|c| c.uid.eq_ignore_ascii_case(uid))?;
            // Verified (FUN_0051ef50, GetMainModuleName): argument 0 is the talk table string
            // 0x63788 ("Dragon Age: Origins"). Argument 1 is Awakening's own name (the binary
            // reads it from the campaign record: the CIF's display name here, a guess).
            let name = if i == 0 {
                self.screens.talk_text(0x63788)
            } else {
                campaign
                    .name
                    .get(0, aurora::locstring::Gender::Male)
                    .map(str::to_string)
            };
            Some((i, name.filter(|n| !n.is_empty())?))
        })
        .collect();
        newgame::set_campaign_names(&mut self.screens, &names);
        if let Err(e) = self.screens.push("NewGame") {
            eprintln!("error: {e:#}");
        }
    }

    fn prepare_campaign(&self, campaign: &Campaign) -> Result<Option<CampaignAssets>> {
        if self.campaign.uid.eq_ignore_ascii_case(&campaign.uid) {
            return Ok(None);
        }
        let game = self
            .rm
            .root()
            .context("the resource index has no game directory")?;
        let (rm, names) = dragonage::campaigns::Campaigns::discover(game).mount(game, campaign)?;
        let rm = Arc::new(rm);
        let mut screens = GuiManager::new(Arc::clone(&rm), &names, self.requests.clone())?;
        screens.set_base(START_MENU)?;
        publish_other_campaigns(&mut screens, &self.playable);
        Ok(Some(CampaignAssets { rm, names, screens }))
    }

    fn activate_campaign(&mut self, campaign: Campaign, assets: CampaignAssets) {
        self.campaign = campaign;
        self.rm = assets.rm;
        self.names = assets.names;
        self.screens = assets.screens;
        self.images = GameImages::new(self.rm.clone());
        self.gui = GuiRenderer::new(&self.gpu, self.format);
        self.intro = None;
        portrait::clear_campaign();
        if let Some(audio) = &mut self.audio {
            audio.change_resources(self.rm.clone(), &self.names);
        }
    }

    /// Open the character creation for the campaign `module` names.
    fn begin_character_creation(&mut self, module: &str) {
        let Some(campaign) = self
            .playable
            .iter()
            .find(|c| c.uid.eq_ignore_ascii_case(module))
            .cloned()
        else {
            eprintln!("error: new game: unknown campaign {module:?}");
            return;
        };
        match self.prepare_campaign(&campaign) {
            Ok(Some(assets)) => self.activate_campaign(campaign.clone(), assets),
            Ok(None) => {}
            Err(e) => {
                eprintln!("error: opening campaign {module:?}: {e:#}");
                return;
            }
        }
        self.loaded_slot = None;
        let mut game = NewGame::new(Arc::clone(&self.rm), &self.names, module, &campaign);
        game.start(&mut self.screens);
        // The Quick Play dialog overrides the difficulty the Options screen saved
        self.requests.borrow_mut().difficulty = crate::options_file::saved_difficulty();
        match self.screens.push("chargen") {
            Ok(()) => self.newgame = Some(game),
            Err(e) => eprintln!("error: {e:#}"),
        }
    }

    /// Run the character creation: the screen's token callbacks and messages, then the world once
    /// it is finished.
    fn run_new_game(&mut self) {
        let Some(game) = self.newgame.as_mut() else {
            return;
        };
        if self.screens.has_screen("chargen") {
            self.screens.deliver_tokens();
        }
        let finish = game.update(&mut self.screens);
        game.play_voice_tests(&mut self.audio);
        match finish {
            Some(finish) => {
                self.newgame = None;
                self.start_new_game(finish);
            }
            // The screen closed without ending the creation (Escape, or back to the menu)
            None if !self.screens.has_screen("chargen") => self.newgame = None,
            None => {}
        }
    }

    /// The `GameOptions.DifficultyLevel` option now: the Options screen's or the config file's choice, Normal (the
    /// option's initial value in the exe, 0x5e7dd0) when neither made one. The exe reads the option on every
    /// `GetGameDifficulty`, so a game that is loaded or started from a blueprint plays at it, as a new game does.
    fn option_difficulty(&self) -> i32 {
        self.requests
            .borrow()
            .difficulty
            .unwrap_or(chargen::DIFFICULTY_NORMAL)
    }

    /// Start the game the creation made: the origin's area with the hero standing at its start
    /// waypoint. If the area cannot be loaded, the campaign's entry area is played (and logged).
    fn start_new_game(&mut self, finish: Finish) {
        // The Quick Play dialog's choice (Normal when the player made none)
        let difficulty = self.option_difficulty();
        let campaign = self
            .playable
            .iter()
            .find(|c| c.uid.eq_ignore_ascii_case(&finish.module))
            .unwrap_or(&self.campaign)
            .clone();
        let look = finish.hero_look();
        let origin_area = finish
            .origin
            .as_ref()
            .map(|o| (o.start_area.clone(), o.start_waypoint.clone()));
        let mut tries = Vec::new();
        if let Some((area, waypoint)) = origin_area {
            tries.push((area, waypoint));
        }
        tries.push((campaign.entry_area.clone(), String::new()));
        println!(
            "new game: {:?}, gender {}, race {}, class {}, background {}, origin {:?}",
            finish.choices.name,
            finish.choices.gender,
            finish.choices.race,
            finish.choices.class,
            finish.choices.background,
            finish.origin.as_ref().map(|o| o.label.as_str()),
        );
        // The creation's world is the game's world: it is used by the first area that loads
        // The look the creation chose is the hero's look for the saves the session writes
        let mut world = finish.world;
        world.hero_look = look;
        let mut chargen_made = Some((world, finish.hero_id));
        for (area, waypoint) in tries {
            if campaign.area_node(&area).is_none() {
                eprintln!("warning: new game: the campaign {} has no area {area:?}, trying the entry area", campaign.uid);
                continue;
            }
            eprintln!("loading area {area:?}, waypoint {waypoint:?}");
            let blueprint = finish
                .origin
                .as_ref()
                .map_or("default_player", |o| o.template.as_str());
            let hero = NewHero {
                creature: &finish.hero,
                waypoint: &waypoint,
                blueprint,
                class: finish.choices.class,
                name: &finish.choices.name,
                difficulty,
                creation_exit: finish.creation_exit,
                awakening_creation: campaign
                    .uid
                    .eq_ignore_ascii_case(chargen::MODULE_AWAKENING)
                    .then_some(AwakeningCreation {
                        background: finish.choices.background,
                        imported_save: finish.imported_save.as_deref(),
                    }),
            };
            match load_world(
                &self.rm,
                &self.names,
                &campaign,
                &area,
                &self.gpu,
                &self.renderer,
                Some(hero),
                chargen_made.take(),
                &mut self.audio,
                self.size,
                self.fly,
                true,
                None,
            ) {
                Ok(world) => {
                    self.screens.clear();
                    self.world = Some(world);
                    self.note_hero();
                    return;
                }
                Err(e) => eprintln!("error: loading {area:?}: {e:#}"),
            }
        }
    }

    /// Play `area` of the campaign with the player blueprint as the hero (the script step `start`).
    /// Print the memory of the running game by category, with `ORIGINS_MEM_LOG=1` (see
    /// `viewer::mem`). Does nothing otherwise.
    fn mem_report(&self, label: &str) {
        if !viewer::mem::enabled() {
            return;
        }
        let mut rows = Vec::new();
        if let Some(world) = &self.world {
            if std::env::var("ORIGINS_MEM_LOG").is_ok_and(|v| v == "2") {
                print!("{}", viewer::mem::top_materials(&world.cpu, 12));
            }
            rows.extend(viewer::mem::scene_rows(&world.cpu));
            rows.extend_from_slice(world.gpu_scene.mem_rows());
        }
        rows.extend(self.gui.mem_rows());
        if let Some(world) = &self.world {
            rows.extend(world.play.gui_mem_rows());
        }
        let (effects, effect_bytes) = self.renderer.effect_texture_count();
        rows.push(("gpu effect textures (rgba8)", effect_bytes));
        rows.push(("# effect textures", effects as u64));
        rows.push((
            "# cpu scenes alive",
            viewer::scene::LIVE_SCENES.load(std::sync::atomic::Ordering::Relaxed) as u64,
        ));
        rows.push((
            "# gpu scenes alive",
            viewer::gpu::LIVE_GPU_SCENES.load(std::sync::atomic::Ordering::Relaxed) as u64,
        ));
        let audio = self
            .world
            .as_ref()
            .and_then(|w| w.play.audio())
            .or(self.audio.as_ref());
        if let Some(audio) = audio {
            rows.extend(audio.memory_rows());
        }
        // Dropped resources are freed once the GPU is done with them: let that happen first
        let _ = self.gpu.device.poll(wgpu::PollType::wait());
        rows.extend(viewer::mem::object_rows(&self.gpu.device));
        let gpu = viewer::mem::gpu_allocated(&self.gpu.device);
        viewer::mem::print_table(label, &rows, viewer::mem::rss_bytes(), gpu);
    }

    fn start_area(&mut self, area: &str, blueprint: &str) {
        let creature = (!blueprint.is_empty())
            .then(|| area_scene::blueprint_creature(&self.rm, blueprint))
            .flatten();
        // The origin the blueprint is (`background_defaults`): its race and class, and the hero made as the
        // new game makes it (the class's gear and abilities), in the creation's world. A blueprint with no
        // origin keeps the blueprint's own hero, as before.
        let race = std::env::var("DAO_HERO_RACE")
            .ok()
            .and_then(|v| v.parse::<u32>().ok());
        let origin = (!blueprint.is_empty())
            .then(|| newgame::origin_of_blueprint(&self.rm, &self.names, blueprint, race))
            .flatten();
        let made = origin.as_ref().and_then(|(origin, race, class)| {
            match newgame::origin_world(
                &self.rm,
                &self.names,
                &self.campaign,
                origin,
                *race,
                *class,
            ) {
                Ok(made) => Some(made),
                Err(e) => {
                    eprintln!("warning: start: the origin's hero: {e:#}");
                    None
                }
            }
        });
        // The blueprint's hero has no head morph: the save would hold none (`newgame::blueprint_look`)
        let made = made.map(|(mut world, hero)| {
            if let Some((_, race, _)) = origin.as_ref() {
                let gender = creature
                    .as_ref()
                    .and_then(|c| c.appearance_data.as_ref())
                    .and_then(|d| d.gender)
                    .unwrap_or(1)
                    .max(1);
                world.hero_look = newgame::blueprint_look(&self.rm, *race, gender);
            }
            (world, hero)
        });
        let class = origin.as_ref().map_or(1, |(_, _, class)| *class);
        let difficulty = self.option_difficulty();
        let creation_exit = if made.is_some() {
            chargen::CHARGEN_EXIT_ADVANCED
        } else {
            chargen::CHARGEN_EXIT_DEFAULT
        };
        let hero = creature.as_ref().map(|creature| NewHero {
            creature,
            waypoint: "",
            blueprint,
            class,
            name: "",
            difficulty,
            creation_exit,
            awakening_creation: None,
        });
        match load_world(
            &self.rm,
            &self.names,
            &self.campaign,
            area,
            &self.gpu,
            &self.renderer,
            hero,
            made,
            &mut self.audio,
            self.size,
            self.fly,
            true,
            None,
        ) {
            Ok(world) => {
                self.screens.clear();
                self.world = Some(world);
                self.note_hero();
            }
            Err(e) => eprintln!("error: loading {area:?}: {e:#}"),
        }
    }

    /// A command of the save screen: load the slot, or save the session into it (a new save takes the first
    /// free slot number, which the screen sends as 0 or less). The screen closes after a save.
    fn save_load_command(&mut self, command: &str, args: &[String]) {
        let slot = args
            .first()
            .and_then(|a| a.trim().parse::<f64>().ok())
            .map(|n| n.round() as i64);
        match (command, slot) {
            // Load Last Save (the death screen's first button): the slot written last
            ("SaveLoad.ResumeGame", _) => {
                let folder = dragonage::screens_backend::saveload::saves_folder();
                let slots = dragonage::screens_backend::saveload::slot_views(&folder);
                match slots
                    .iter()
                    .max_by(|a, b| a.last_played.cmp(&b.last_played))
                {
                    Some(last) => {
                        let path = folder
                            .join(dragonage::das::save_folder_name(last.kind, last.number))
                            .join("savegame.das");
                        match self.load_save(&path) {
                            Ok(()) => println!("load: {}", path.display()),
                            Err(e) => eprintln!("error: loading the last save: {e:#}"),
                        }
                    }
                    None => eprintln!("error: no save to load"),
                }
            }
            ("SaveLoad.LoadGame", Some(n)) if n >= 1 => {
                // The second argument is the save type: the kind of the listed save (a quick save is 2)
                let kind = args
                    .get(1)
                    .and_then(|a| a.trim().parse::<f64>().ok())
                    .map_or(0, |k| k.max(0.0) as u32);
                let folder = dragonage::screens_backend::saveload::saves_folder();
                let path = folder
                    .join(dragonage::das::save_folder_name(kind, n as u32))
                    .join("savegame.das");
                match self.load_save(&path) {
                    Ok(()) => println!("load: {}", path.display()),
                    Err(e) => eprintln!("error: loading slot {n}: {e:#}"),
                }
            }
            ("SaveLoad.SaveGame", Some(n)) => {
                let number = if n >= 1 {
                    u32::try_from(n)
                        .ok()
                        .filter(|n| *n <= dragonage::das::MAX_MANUAL_SLOT)
                } else {
                    self.next_slot()
                };
                let Some(number) = number else {
                    return;
                };
                match self.player_save_into(&format!("Slot_{number}")) {
                    Ok(folder) => {
                        println!("save: {}", folder.display());
                        if !self.screens.hide_top() {
                            if let Some(world) = self.world.as_mut() {
                                world.play.close_top_screen();
                            }
                        }
                    }
                    Err(e) => eprintln!("error: saving slot {number}: {e:#}"),
                }
            }
            // The save screen's animation reached its key frame for the slot (`SaveLoad.SaveKeyFrame <slot>`, the movie
            // sends it once, from frame 11). The original probably takes the slot's screenshot there; the port's
            // save writes the picture itself (GUESSED), so there is nothing to do.
            ("SaveLoad.SaveKeyFrame", _) => {}
            ("SaveLoad.DeleteSaveGame", Some(n)) if n >= 1 => match self.delete_slot(n as u32) {
                Ok(folder) => {
                    println!("delete: {}", folder.display());
                    self.screens.refresh_save_list();
                    if let Some(world) = self.world.as_mut() {
                        world.play.refresh_save_list();
                    }
                }
                Err(e) => eprintln!("error: deleting slot {n}: {e:#}"),
            },
            _ => {}
        }
    }

    /// Delete the save in slot `number` of the saves folder: the whole `Slot_<number>` folder. Only a folder
    /// that holds a `savegame.das` is removed (the sample saves in the cache are never the saves folder).
    fn delete_slot(&self, number: u32) -> anyhow::Result<PathBuf> {
        let saves = dragonage::screens_backend::saveload::saves_folder();
        dragonage::screens_backend::saveload::delete_slot(&saves, number)
            .map_err(|e| anyhow!("deleting slot {number}: {e}"))
    }

    /// The first slot number that has no save (`Slot_<n>` under the saves folder), counting from 1.
    fn next_slot(&self) -> Option<u32> {
        let saves = dragonage::screens_backend::saveload::saves_folder();
        let slots = dragonage::das::list_slots(&saves).unwrap_or_default();
        dragonage::das::next_manual_slot(slots.iter().map(|slot| slot.number))
    }

    /// Write the session as slot `number` of the saves folder, as `Slot_<number>`.
    fn save_slot(&mut self, number: u32) -> anyhow::Result<PathBuf> {
        self.save_into(&format!("Slot_{number}"))
    }

    /// The autosave a script asked for (`DoAutoSave`): the next `AutoSave_` folder (see `das::auto_save_name`). The
    /// listing reads the saves folder only.
    fn autosave(&mut self) {
        let saves = dragonage::screens_backend::saveload::saves_folder();
        let name = dragonage::das::auto_save_name(&saves);
        match self.save_into(&name) {
            Ok(folder) => println!("autosave: {}", folder.display()),
            Err(e) => eprintln!("error: autosave: {e:#}"),
        }
    }

    /// The frame as the game draws it now, at the window's size.
    fn frame_image(&mut self) -> anyhow::Result<image::RgbaImage> {
        let size = self.size;
        // The window's renderers write to its surface format (a BGRA surface), so the frame is drawn into a target of
        // that format: the default RGBA target made the draw panic (a resolve format mismatch, pass 327)
        let target = gui::offscreen_target_as(&self.gpu, size, self.format);
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        self.draw(&view);
        gui::read_back(&self.gpu, &target, size)
    }

    /// PrintScreen (ScreenShot, scan code 0xb7) or F12 (a Mac keyboard has no PrintScreen): the frame as the game draws
    /// it now, as `Screenshot_<n>.png` in the folder `DAO_SCREENSHOTS`, else the documents' `Screenshots/User` (see
    /// `screenshots::folder`).
    fn take_screenshot(&mut self) -> anyhow::Result<PathBuf> {
        let folder = dragonage::screens_backend::screenshots::folder()
            .ok_or_else(|| anyhow!("no screenshots folder: set DAO_SCREENSHOTS or HOME"))?;
        let frame = self.frame_image()?;
        std::fs::create_dir_all(&folder)
            .with_context(|| format!("creating {}", folder.display()))?;
        let number = (1..)
            .find(|n| !folder.join(screenshot_name(*n)).exists())
            .unwrap_or(1);
        let path = folder.join(screenshot_name(number));
        frame
            .save(&path)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(path)
    }

    /// Manual saves and F5 share the original save-message check. Autosaves, the post-campaign
    /// export and the development console's explicit snapshot have their own entry points.
    fn player_save_into(&mut self, name: &str) -> anyhow::Result<PathBuf> {
        if !self
            .world
            .as_ref()
            .is_some_and(|w| w.play.player_saving_enabled())
        {
            anyhow::bail!("saving is disabled in the current game mode");
        }
        self.save_into(name)
    }

    /// Write the session into the save folder `name` of the saves folder (see [`Front::save_slot`]).
    fn save_into(&mut self, name: &str) -> anyhow::Result<PathBuf> {
        self.note_hero();
        let saves = dragonage::screens_backend::saveload::saves_folder();
        // The screenshot: the frame as the game draws it now, read back and scaled to the save's
        // 512 x 256, then DXT1-encoded as the game's own screen.dds is
        let frame = self.frame_image()?;
        let small =
            image::imageops::resize(&frame, 512, 256, image::imageops::FilterType::Triangle);
        let screen = render::dds_encode::encode_dxt1(512, 256, small.as_raw());
        let world = self
            .world
            .as_mut()
            .ok_or_else(|| anyhow!("no game is running"))?;
        if world.play.cutscene_playing() {
            println!("save: warning: a cutscene plays; a save does not hold it, so its end script never runs after a load");
        }
        let (root, met) = world.play.save_tree()?;
        let folder = dragonage::save_snapshot::write_save_with_portrait(
            &saves,
            name,
            &root,
            &met,
            Some(&screen),
            self.loaded_slot.as_deref(),
            || portrait_jpeg(&frame),
        )
        .map_err(|e| anyhow!("writing {name}: {e}"))?;
        Ok(folder)
    }

    /// Make the running game's hero the one the saves folder follows (`Characters/<hero>/Saves`).
    fn note_hero(&self) {
        if let Some(world) = self.world.as_ref() {
            let name = world.play.hero_name();
            dragonage::screens_backend::saveload::set_current_hero(&name);
        }
    }

    /// Play a saved game: the `.das` at `path`, its area and party as the save has them. The
    /// module is entered as a new game would (the hero's blueprint is the save's hero template).
    fn load_save(&mut self, path: &std::path::Path) -> anyhow::Result<()> {
        let (bytes, played_seconds) = dragonage::save_snapshot::read_slot(path)
            .with_context(|| format!("reading {}", path.display()))?;
        let root = dragonage::das::parse(&bytes)?;
        let mut restore = dragonage::save_session::restore_from_tree(&root)?;
        restore.played_seconds = restore.played_seconds.or(played_seconds);
        let campaign = campaign_for_save(
            &self.playable,
            &self.campaign,
            &restore.campaign_resource,
            &restore.area,
        )?
        .clone();
        let prepared = self.prepare_campaign(&campaign)?;
        let (rm, names) = prepared
            .as_ref()
            .map_or((&self.rm, self.names.as_slice()), |a| {
                (&a.rm, a.names.as_slice())
            });
        let mut creature = area_scene::blueprint_creature(rm, &restore.hero.template)
            .ok_or_else(|| anyhow!("no hero blueprint {}", restore.hero.template))?;
        // The hero's look is the save's: gender, race (its body row) and head (chosen parts and tints),
        // as character creation sets them for a new hero. The blueprint is a human male otherwise.
        let mut races = dragonage::script::funcs_m2da::TwoDaRegistry::for_names(names);
        let race_table = races.merged(rm, "race_base");
        // The worn items are the save's, so the armour and weapons the hero is drawn with are the ones it wears
        if !restore.hero.equipped.is_empty() {
            creature.equipped = restore
                .hero
                .equipped
                .iter()
                .map(
                    |(slot, template, droppable)| dragonage::creature::EquippedItem {
                        slot: *slot,
                        template_resref: template.clone(),
                        stealable: false,
                        droppable: *droppable != 0,
                        material: None,
                        set_number: -1,
                    },
                )
                .collect();
        }
        if let Some(data) = creature.appearance_data.as_mut() {
            if let Some(gender) = restore.hero.gender {
                data.gender = Some(gender);
            }
            if let (Some(race), Some(table)) = (restore.hero.race, race_table.as_deref()) {
                if let Some(appearance) = dragonage::chargen::appearance_of_race(table, race) {
                    data.appearance_type = Some(appearance);
                }
            }
            let morph = &restore.hero.head_morph;
            if !morph.is_empty() && !dragonage::save_session::apply_head_morph(data, morph) {
                eprintln!("warning: save: the hero's head morph does not parse; the blueprint's head is kept");
            }
        }
        let blueprint = restore.hero.template.clone();
        if std::env::var_os("ORIGINS_CAM_LOG").is_some() {
            eprintln!(
                "load: hero template {} race {:?} gender {:?} appearance {:?} equipped {}",
                restore.hero.template,
                restore.hero.race,
                restore.hero.gender,
                creature
                    .appearance_data
                    .as_ref()
                    .and_then(|d| d.appearance_type),
                creature.equipped.len()
            );
        }
        let hero = NewHero {
            creature: &creature,
            waypoint: "",
            blueprint: &blueprint,
            class: 1,
            name: "",
            difficulty: self.option_difficulty(),
            creation_exit: 0,
            awakening_creation: None,
        };
        // The automatic conversation policy (`play auto`) is the script's setting for the whole run, not the world's:
        // a new world starts with it off, so the load keeps it on
        let auto_talk = self
            .world
            .as_ref()
            .is_some_and(|world| world.play.auto_talk());
        let started = Instant::now();
        let mut world = load_world(
            rm,
            names,
            &campaign,
            &restore.area,
            &self.gpu,
            &self.renderer,
            Some(hero),
            None,
            &mut None,
            self.size,
            self.fly,
            true,
            Some(&restore),
        )?;
        if viewer::profile::logging() {
            eprintln!(
                "[load] {} in {:.0} ms",
                restore.area,
                started.elapsed().as_secs_f64() * 1000.0
            );
        }
        if let Some(previous) = self.world.as_mut().and_then(|w| w.play.take_audio()) {
            self.audio = Some(previous);
        }
        if let Some(assets) = prepared {
            self.activate_campaign(campaign, assets);
            portrait::set_hero(creature.clone());
        }
        attach_area_audio(
            &mut world.play,
            &mut self.audio,
            &restore.area,
            Some(&creature),
        );
        self.loaded_slot = path.parent().map(PathBuf::from);
        self.newgame = None;
        world.play.set_auto_talk(auto_talk);
        self.screens.clear();
        self.world = Some(world);
        self.note_hero();
        Ok(())
    }

    /// Back to the start menu from the 3D view. The menu starts again from its first frame.
    fn back_to_menu(&mut self) {
        if let Some(mut world) = self.world.take() {
            self.audio = world.play.take_audio();
            if let Some(audio) = self.audio.as_mut() {
                audio.leave_world();
            }
        }
        self.newgame = None;
        if let Err(e) = self.screens.set_base(START_MENU) {
            eprintln!("error: {e:#}");
        }
        publish_other_campaigns(&mut self.screens, &self.playable);
    }

    /// Escape or a click ends the movie that plays. True when the event was used that way.
    fn intro_event(&mut self, event: &WindowEvent) -> bool {
        let Some(intro) = self.intro.as_mut().filter(|intro| intro.is_active()) else {
            return false;
        };
        if intro.handle_event(event) {
            return true;
        }
        // A movie owns input until it finishes; do not send unused keys or mouse events to
        // the menu or world underneath it. Window lifecycle and redraw events still pass.
        matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::MouseInput { .. }
            | WindowEvent::CursorMoved { .. } | WindowEvent::MouseWheel { .. })
    }

    /// Whether the keys and the pointer go to the played game: it is shown, and no screen is open
    /// over it.
    fn in_game(&self) -> bool {
        self.world.is_some() && !self.screens.has_open()
    }

    /// Text typed in the window: it goes to the focused text field of the top screen. True when a
    /// field took it.
    fn on_text(&mut self, text: &str) -> bool {
        if self.in_game() {
            return self
                .world
                .as_mut()
                .is_some_and(|world| world.play.type_text(text));
        }
        self.screens
            .top()
            .is_some_and(|player| player.type_text(text))
    }

    /// A key press or release. Escape closes the top screen first; then the game takes it (it skips a
    /// cutscene, ends a conversation, closes a GUI screen, or opens the in-game menu), and only when the
    /// game does not take it does it leave the 3D view. F5 and F9 quick save and quick load, F10 toggles the debug
    /// fly camera, and PrintScreen or F12 takes a screenshot (F11 opens the gallery, in `Play::key`). Other keys go to
    /// the top screen, or to the game.
    fn on_key(&mut self, code: KeyCode, pressed: bool) {
        if matches!(code, KeyCode::ControlLeft | KeyCode::ControlRight) {
            if pressed {
                self.keys.insert(code);
            } else {
                self.keys.remove(&code);
            }
        }
        let control =
            self.keys.contains(&KeyCode::ControlLeft) || self.keys.contains(&KeyCode::ControlRight);
        if code == KeyCode::F3 && (control || !self.in_game()) {
            if pressed {
                profile::toggle_shown();
                if let Some(panel) = self.stats_overlay.as_mut() {
                    panel.set_stats(&self.gpu, None, self.size);
                }
            }
            return;
        }
        // A movie covers any underlying screen. Escape must stop both its picture and audio
        // before that screen gets a chance to consume the key.
        if pressed && code == KeyCode::Escape
            && self.world.as_mut().is_some_and(|world| world.play.skip_cinematic_movie())
        {
            return;
        }
        // A key the Controls tab waits for is the new input of its row, in the game as on the start menu
        if pressed {
            let in_game = self
                .world
                .as_mut()
                .is_some_and(|world| world.play.take_remap(code));
            if in_game || self.screens.take_remap(code) {
                return;
            }
        }
        if pressed && code == KeyCode::Escape && self.screens.hide_top() {
            return;
        }
        if !self.in_game() {
            if let (Some(player), Some(key)) = (self.screens.top(), flash_key(code)) {
                if pressed {
                    player.key_down(key, 0);
                } else {
                    player.key_up(key, 0);
                }
            }
            // A release that a screen takes must still end the game's hold of the key (see `Play::key`)
            if !pressed {
                if let Some(world) = self.world.as_mut() {
                    world.play.key(code, false);
                }
            }
            return;
        }
        let Some(world) = self.world.as_mut() else {
            return;
        };
        // QuickSave (F5, scan code 0x3f) and QuickLoad (F9, 0x43), the game's default keys: the quick save's one folder
        let quick_save = crate::options_file::is_bound(code, "QuickSave", KeyCode::F5);
        if pressed && (quick_save || crate::options_file::is_bound(code, "QuickLoad", KeyCode::F9))
        {
            let name = dragonage::save_snapshot::QUICK_SAVE;
            if quick_save {
                match self.player_save_into(name) {
                    Ok(folder) => println!("quick save: {}", folder.display()),
                    Err(e) => eprintln!("error: quick save: {e:#}"),
                }
            } else {
                self.note_hero();
                let saves = dragonage::screens_backend::saveload::saves_folder();
                let path = if control {
                    let Some(path) = dragonage::save_snapshot::latest_backup(&saves) else {
                        return;
                    };
                    path
                } else {
                    saves.join(name).join("savegame.das")
                };
                match self.load_save(&path) {
                    Ok(()) => println!("quick load: {}", path.display()),
                    Err(e) => eprintln!("error: quick load: {e:#}"),
                }
            }
            self.keys.clear();
            return;
        }
        // F10 toggles the debug fly camera: a key the game's bindings leave free (F9 is QuickLoad)
        if pressed && code == KeyCode::F10 {
            world.play.free_camera = !world.play.free_camera;
            world.play.release_all();
            self.keys.clear();
            return;
        }
        // Screenshot (PrintScreen, scan code 0xb7), the game's default key
        if pressed
            && (code == KeyCode::F12
                || crate::options_file::is_bound(code, "Screenshot", KeyCode::PrintScreen))
        {
            match self.take_screenshot() {
                Ok(path) => println!("screenshot: {}", path.display()),
                Err(e) => eprintln!("error: screenshot: {e:#}"),
            }
            return;
        }
        let consumed = if world.play.free_camera && code != KeyCode::Escape {
            if pressed {
                self.keys.insert(code);
            } else {
                self.keys.remove(&code);
            }
            true
        } else {
            world.play.key(code, pressed)
        };
        if !consumed {
            self.back_to_menu();
            self.keys.clear();
        }
    }

    /// The left button pressed or released, at the last pointer position.
    fn on_mouse_left(&mut self, pressed: bool) {
        self.dragging = pressed;
        if self.in_game() {
            if let Some(world) = self.world.as_mut() {
                world.play.button(MouseButton::Left, pressed);
            }
            return;
        }
        if let (Some(cursor), Some(player)) = (self.cursor, self.screens.top()) {
            let (x, y) = Fit::for_player(player, self.size).to_stage(cursor.0, cursor.1);
            if pressed {
                player.mouse_down(x, y);
            } else {
                player.mouse_up(x, y);
            }
        }
    }

    /// The right button pressed or released: it turns the game's camera.
    fn on_mouse_right(&mut self, pressed: bool) {
        if self.in_game() {
            if let Some(world) = self.world.as_mut() {
                world.play.button(MouseButton::Right, pressed);
            }
        }
    }

    /// The pointer moved to window pixel `(x, y)`: it reaches the game (its pointer, and the fly
    /// camera's look while dragging), and the top screen, which tracks the rollover.
    fn on_cursor_moved(&mut self, x: f64, y: f64) {
        if let Some(world) = self.world.as_mut() {
            if !self.screens.has_open() {
                world.play.cursor_moved(x, y);
                if world.play.free_camera && self.dragging {
                    if let Some((last_x, last_y)) = self.cursor {
                        let dx = (x - last_x) as f32;
                        let dy = (y - last_y) as f32;
                        world.camera.yaw -= dx * LOOK_SENSITIVITY;
                        world.camera.pitch = (world.camera.pitch - dy * LOOK_SENSITIVITY)
                            .clamp(-MAX_PITCH, MAX_PITCH);
                    }
                }
            }
        }
        if let Some(player) = self.screens.top() {
            let (sx, sy) = Fit::for_player(player, self.size).to_stage(x, y);
            player.mouse_move(sx, sy);
        }
        self.cursor = Some((x, y));
    }

    /// The mouse wheel, in lines: forward for positive steps. It zooms the game's camera, or moves
    /// the fly camera.
    fn on_wheel(&mut self, steps: f32) {
        if !self.in_game() {
            // A GUI screen takes the wheel (a list scrolls with it): its movie gets the notches at the
            // pointer, as Flash's onMouseWheel (a positive delta is up, away from the user)
            let notches = steps.round() as i32;
            if notches != 0 {
                if let Some(cursor) = self.cursor {
                    self.screens.wheel(cursor, self.size, notches);
                }
            }
            return;
        }
        if let Some(world) = self.world.as_mut() {
            // A GUI screen open over the world takes the wheel (its list under the pointer scrolls, as the screens
            // above do); the camera zooms only when none is open (pass 371: the list did not scroll in the game)
            if let Some(cursor) = self.cursor {
                let notches = steps.round() as i32;
                if world.play.screen_wheel(cursor, self.size, notches) {
                    return;
                }
            }
            if world.play.free_camera {
                let forward = world.camera.forward();
                world.camera.eye += forward * steps * self.speed * 0.5;
            } else {
                world.play.wheel(steps);
            }
        }
    }

    /// The target changed size.
    fn resize(&mut self, width: u32, height: u32) {
        self.size = (width.max(1), height.max(1));
        self.depth = depth_view(&self.gpu, self.size.0, self.size.1);
        let size = self.size;
        self.screens.set_viewport_scale(size, self.hud_scale);
        if let Some(world) = self.world.as_mut() {
            world.play.set_size(size);
        }
    }

    /// Submit the writes staged by the update, using the world draw when one is available.
    fn finish_frame(&mut self, target: Option<&wgpu::TextureView>) {
        // A world draw always submits. Menus and movies can have no draws to submit, as
        // can headless frames or a window without a surface image. Flush those frames
        // explicitly so staged writes cannot accumulate.
        if target.is_none()
            || self.world.is_none()
            || self.intro.as_ref().is_some_and(Playlist::is_active)
        {
            profile::time("flush frame writes", || self.gpu.queue.submit(std::iter::empty()));
        }
        if let Some(target) = target {
            profile::time("front draw", || self.draw(target));
            if self.in_game() {
                if let Some(text) = self
                    .world
                    .as_ref()
                    .map(|w| w.play.orders())
                    .filter(|s| !s.is_empty())
                {
                    let panel = self.order_panel.get_or_insert_with(|| {
                        crate::stats_overlay::StatsOverlay::new(&self.gpu, self.format)
                    });
                    panel.set_text(&self.gpu, text);
                    panel.draw_orders(&self.gpu, target, self.size, self.hud_scale);
                }
            }
            if profile::shown() {
                let panel = self.stats_overlay.get_or_insert_with(|| {
                    let mut panel = crate::stats_overlay::StatsOverlay::new(&self.gpu, self.format);
                    panel.set_stats(&self.gpu, None, self.size);
                    panel
                });
                panel.draw(&self.gpu, target, self.size, self.hud_scale);
            }
        }
    }

    fn update_stats(&mut self, summary: &profile::Summary) {
        if let Some(panel) = self.stats_overlay.as_mut().filter(|_| profile::shown()) {
            panel.set_stats(&self.gpu, Some(summary), self.size);
        }
    }

    /// Draw the frame into `view`: the 3D view, then the HUD, then the screens over them. Without
    /// a world, the screens are over black.
    fn draw(&mut self, view: &wgpu::TextureView) {
        let size = self.size;
        if let Some(intro) = self.intro.as_mut().filter(|intro| intro.is_active()) {
            intro.draw(&self.gpu, view, self.format, size);
            return;
        }
        let clear = match self.world.as_mut() {
            Some(world) => {
                if world.play.draw_cinematic_movie(&self.gpu, view, self.format, size) {
                    return;
                }
                let aspect = crate::options_file::view_aspect(size);
                profile::time("world draw", || {
                    self.renderer.draw(
                        &self.gpu,
                        &world.gpu_scene,
                        view,
                        &self.depth,
                        world.camera.view_proj(aspect),
                        size,
                    )
                });
                // The HUD, the conversation, the cutscene's fade and the loading screen
                profile::time("play overlay", || {
                    world.play.overlay(&self.gpu, view, self.format, size)
                });
                None
            }
            // The character creation's paperdoll is the 3D view behind its screen
            None => {
                let behind = portrait::draw_paperdoll(
                    &self.gpu,
                    &self.portrait_renderer,
                    &self.depth,
                    view,
                    size,
                );
                self.screens.set_underlay(behind);
                (!behind).then_some([0.0, 0.0, 0.0, 1.0])
            }
        };
        // The one hook: the GUI screens are composited over the frame
        profile::time("screens draw", || {
            self.screens.draw(
                &mut self.gui,
                &self.gpu,
                view,
                size,
                &mut self.images,
                clear,
            )
        });
    }
}

/// The fade of the panel blur after `seconds`: up towards 1 while a book screen is open, down towards 0 when none is, at
/// 1 over `viewer::panel_blur::FADE_SECONDS`.
fn panel_fade_step(fade: f32, open: bool, seconds: f32) -> f32 {
    let step = seconds / viewer::panel_blur::FADE_SECONDS;
    if open {
        (fade + step).min(1.0)
    } else {
        (fade - step).max(0.0)
    }
}

/// The file name of screenshot `number` (the port's own name; the exe's is not traced).
fn screenshot_name(number: u32) -> String {
    format!("Screenshot_{number}.png")
}

/// Open the front end: the start menu in a window, and the 3D view once a module is chosen. `script` is run in
/// the window, one step per frame (see [`WindowScript`]); it is empty for the plain front end.
#[allow(clippy::too_many_arguments)]
pub fn run_menu(
    rm: Arc<ResMan>,
    names: Vec<(String, u16)>,
    campaign: Campaign,
    playable: Vec<Campaign>,
    audio: AppAudio,
    intro: Playlist,
    fly: bool,
    script: &str,
) -> Result<()> {
    let steps = parse_script(script)?;
    let event_loop = EventLoop::new().context("creating the event loop")?;
    let mut app = App {
        instance: wgpu::Instance::new(&wgpu::InstanceDescriptor::from_env_or_default()),
        rm,
        names,
        campaign,
        playable,
        media: Some((audio, intro)),
        fly,
        script: (!steps.is_empty()).then(|| WindowScript {
            steps: steps.into(),
            index: 0,
            frames: 0,
            until: None,
        }),
        last_frame: Instant::now(),
        running: None,
        error: None,
    };
    event_loop
        .run_app(&mut app)
        .context("running the event loop")?;
    match app.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// The most time a frame may advance by, so a stall (a dragged window, a load) does not jump the
/// movies and the world ahead.
const MAX_FRAME: Duration = Duration::from_millis(100);

struct App {
    instance: wgpu::Instance,
    rm: Arc<ResMan>,
    names: Vec<(String, u16)>,
    campaign: Campaign,
    playable: Vec<Campaign>,
    /// The sound and the intro movies, handed to the front end when the window opens.
    media: Option<(AppAudio, Playlist)>,
    fly: bool,
    /// The script the window runs (see [`WindowScript`]), if it was given one.
    script: Option<WindowScript>,
    last_frame: Instant,
    running: Option<Running>,
    error: Option<anyhow::Error>,
}

impl App {
    fn start(&mut self, event_loop: &ActiveEventLoop) -> Result<Running> {
        let attributes = Window::default_attributes()
            .with_title("OpenDAO")
            .with_inner_size(LogicalSize::new(WINDOW_SIZE.0, WINDOW_SIZE.1));
        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .context("creating the window")?,
        );
        let surface = self
            .instance
            .create_surface(window.clone())
            .context("creating a surface")?;
        let gpu = Gpu::new(&self.instance, Some(&surface))?;
        let caps = surface.get_capabilities(&gpu.adapter);
        // A non-sRGB format, so the colours match the offscreen PNGs
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .or_else(|| caps.formats.first().copied())
            .ok_or_else(|| anyhow!("the surface has no formats"))?;
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: crate::options_file::present_mode(crate::options_file::saved_vsync()),
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        surface.configure(&gpu.device, &config);
        // The saved anti-aliasing choice, else the port's 4x (`Requests::antialias`)
        let samples = crate::options_file::saved_antialias().unwrap_or(gpu::MAIN_SAMPLES);
        let renderer = Renderer::new_msaa(&gpu, format, samples);
        println!(
            "renderer: {}x multisampling (asked for {samples}x)",
            renderer.samples()
        );
        let portrait_renderer = Renderer::new(&gpu, format);
        let gui = GuiRenderer::new(&gpu, format);
        let mut front = Front::new(
            self.rm.clone(),
            self.names.clone(),
            self.campaign.clone(),
            gpu,
            renderer,
            portrait_renderer,
            gui,
            (config.width, config.height),
        )?;
        front.playable = self.playable.clone();
        publish_other_campaigns(&mut front.screens, &front.playable);
        front.fly = self.fly;
        front.format = format;
        front.hud_scale = window.scale_factor();
        if let Some((audio, intro)) = self.media.take() {
            front.audio = Some(audio);
            front.intro = Some(intro);
        }
        let cursors = self.rm.root().map(crate::cursor::load).unwrap_or_default()
            .into_iter().map(|image| {
                let image = image?;
                let (w, h) = image.size;
                let (x, y) = image.hotspot;
                CustomCursor::from_rgba(image.rgba, w, h, x, y).ok()
                    .map(|source| event_loop.create_custom_cursor(source))
            }).collect();
        Ok(Running {
            window,
            surface,
            config,
            front,
            applied_video: None,
            applied_samples: samples,
            cursors,
            cursor_shown: None,
        })
    }

    /// One window frame: advance by the real time since the last, then draw.
    fn frame(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let dt = (now - self.last_frame).min(MAX_FRAME);
        self.last_frame = now;
        let Some(running) = self.running.as_mut() else {
            return;
        };
        running.front.hud_scale = running.window.scale_factor();
        if let Some(script) = self.script.as_mut() {
            match script.tick(&mut running.front, now) {
                Ok(Control::Continue) => {}
                Ok(Control::Exit) => {
                    event_loop.exit();
                    return;
                }
                Err(e) => {
                    self.error = Some(e);
                    event_loop.exit();
                    return;
                }
            }
        }
        if profile::time("front advance", || running.front.advance_state(dt)) == Control::Exit {
            running.front.finish_frame(None);
            event_loop.exit();
            return;
        }
        running.apply_video();
        let cinematic = running
            .front
            .intro
            .as_ref()
            .is_some_and(|intro| intro.is_active())
            || (!running.front.screens.has_open()
                && running
                    .front
                    .world
                    .as_ref()
                    .is_some_and(|world| world.play.cinematic_input_blocked()));
        running.window.set_cursor_visible(!cinematic);
        let wanted = if running.front.screens.has_open() {
            running.front.screens.top_cursor().map(|name| crate::cursor::index(crate::cursor::shown(&name)))
                .or(Some(crate::cursor::index("standard")))
        } else {
            running.front.world.as_ref().and_then(|world| world.play.cursor())
                .or(Some(crate::cursor::index("standard")))
        };
        if wanted != running.cursor_shown {
            running.cursor_shown = wanted;
            match wanted.and_then(|i| running.cursors.get(i)).and_then(Option::clone) {
                Some(cursor) => running.window.set_cursor(cursor),
                None => running.window.set_cursor(CursorIcon::Default),
            }
        }

        let frame = match profile::time("acquire", || running.surface.get_current_texture()) {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                running.front.finish_frame(None);
                running
                    .surface
                    .configure(&running.front.gpu.device, &running.config);
                return;
            }
            Err(_) => {
                running.front.finish_frame(None);
                return;
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        running.front.finish_frame(Some(&view));
        profile::time("present", || frame.present());
    }

    /// The frame's stats (see `viewer::profile::frame_end`): stderr with `ORIGINS_FRAME_LOG`, and
    /// the performance panel while F3 shows it.
    fn frame_stats(&mut self, begun: Instant) {
        let Some(summary) = profile::frame_end(begun) else {
            return;
        };
        if profile::logging() {
            let phases =
                profile::take_report(summary.frames) + &dragonage::profile::take_phases(summary.frames);
            eprintln!("{}", summary.log(&phases));
        }
        if let Some(running) = self.running.as_mut() {
            running.front.update_stats(&summary);
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        let Some(running) = self.running.as_mut() else {
            return;
        };
        running.config.width = width.max(1);
        running.config.height = height.max(1);
        running
            .surface
            .configure(&running.front.gpu.device, &running.config);
        running
            .front
            .resize(running.config.width, running.config.height);
    }
}

/// Move the fly camera for the keys held.
fn fly(keys: &HashSet<KeyCode>, speed: f32, camera: &mut Camera, dt: f32) {
    let (sy, cy) = camera.yaw.sin_cos();
    let flat_forward = Vec3::new(cy, sy, 0.0);
    let right = flat_forward.cross(UP);
    let held = |code| keys.contains(&code);
    let mut direction = Vec3::ZERO;
    if held(KeyCode::KeyW) {
        direction += flat_forward;
    }
    if held(KeyCode::KeyS) {
        direction -= flat_forward;
    }
    if held(KeyCode::KeyD) {
        direction += right;
    }
    if held(KeyCode::KeyA) {
        direction -= right;
    }
    if held(KeyCode::KeyE) {
        direction += UP;
    }
    if held(KeyCode::KeyQ) {
        direction -= UP;
    }
    let boost = if held(KeyCode::ShiftLeft) || held(KeyCode::ShiftRight) {
        3.0
    } else {
        1.0
    };
    if direction != Vec3::ZERO {
        camera.eye += direction.normalize() * speed * boost * dt;
    }
}

fn depth_view(gpu: &Gpu, width: u32, height: u32) -> wgpu::TextureView {
    gpu.device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("window depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            // Sampled too: the depth of field reads the scene's depth (`viewer::dof`)
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.running.is_some() || self.error.is_some() {
            return;
        }
        match self.start(event_loop) {
            Ok(running) => self.running = Some(running),
            Err(e) => {
                self.error = Some(e);
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => self.resize(size.width, size.height),
            ref e
                if self
                    .running
                    .as_mut()
                    .is_some_and(|r| r.front.intro_event(e)) => {}
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                let pressed = event.state == ElementState::Pressed;
                if code == KeyCode::F3 && event.repeat { return; }
                if let Some(running) = self.running.as_mut() {
                    if pressed {
                        let typed = match (code, event.text.as_deref()) {
                            (KeyCode::Backspace, _) => Some("\u{8}"),
                            (_, Some(text)) => Some(text),
                            _ => None,
                        };
                        if let Some(text) = typed {
                            running.front.on_text(text);
                        }
                    }
                    running.front.on_key(code, pressed);
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                if let Some(running) = self.running.as_mut() {
                    running.front.on_mouse_left(state == ElementState::Pressed);
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Right,
                ..
            } => {
                if let Some(running) = self.running.as_mut() {
                    running.front.on_mouse_right(state == ElementState::Pressed);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(running) = self.running.as_mut() {
                    running.front.on_cursor_moved(position.x, position.y);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
                };
                if let Some(running) = self.running.as_mut() {
                    running.front.on_wheel(steps);
                }
            }
            WindowEvent::RedrawRequested => {
                let begun = profile::frame_begin();
                self.frame(event_loop);
                self.frame_stats(begun);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(running) = &self.running {
            running.window.request_redraw();
        }
    }
}

/// Render a GFX movie headless, with `--frames` GUI frames, `--click` presses, and a PNG of the
/// result at `--screenshot`. Clicks are in window pixels, and the window is `--size` (default
/// 1024x768, the stage size of the menus).
pub fn run_gui(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    opts: &Options,
    name: &str,
) -> Result<()> {
    let out = opts
        .screenshot
        .as_ref()
        .ok_or_else(|| anyhow!("--gui needs --screenshot FILE"))?;
    let size = opts.size.unwrap_or((1024, 768));
    let requests = Rc::new(RefCell::new(Requests::default()));
    let mut screens = GuiManager::new(Arc::clone(rm), names, Rc::clone(&requests))?;
    screens.set_base(name)?;
    let gpu = gpu::headless().context("rendering a GUI needs a GPU adapter")?;
    let mut gui = GuiRenderer::new(&gpu, gpu::OFFSCREEN_FORMAT);

    // Each click goes to the top screen, sized to its own stage; the screens it opens take effect
    // before the next click
    let frames = opts.frames.unwrap_or(120);
    for _ in 0..frames {
        screens.update(FRAME_MS);
    }
    for &(x, y) in &opts.hovers {
        let stage = screens.top_stage().unwrap_or((1024, 768));
        let (sx, sy) = Fit::new(stage, size).to_stage(x, y);
        if let Some(player) = screens.top() {
            player.mouse_move(sx, sy);
        }
        for _ in 0..60 {
            screens.update(FRAME_MS);
        }
    }
    for &(x, y) in &opts.clicks {
        screens.apply_requests();
        let stage = screens.top_stage().unwrap_or((1024, 768));
        let (sx, sy) = Fit::new(stage, size).to_stage(x, y);
        if let Some(player) = screens.top() {
            player.mouse_move(sx, sy);
            player.mouse_down(sx, sy);
            player.mouse_up(sx, sy);
        }
        for _ in 0..120 {
            screens.update(FRAME_MS);
        }
    }
    screens.apply_requests();
    for _ in 0..120 {
        screens.update(FRAME_MS);
    }

    let target = gui::offscreen_target(&gpu, size);
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut images = GameImages::new(Arc::clone(rm));
    screens.draw(
        &mut gui,
        &gpu,
        &view,
        size,
        &mut images,
        Some([0.0, 0.0, 0.0, 1.0]),
    );
    let image = gui::read_back(&gpu, &target, size)?;
    image
        .save(out)
        .with_context(|| format!("writing {}", out.display()))?;

    let stage = screens.top_stage().unwrap_or((0, 0));
    let errors = screens.errors();
    println!(
        "{name}: top screen stage {}x{}, {} open, {frames} frames, {} clicks, {} script errors",
        stage.0,
        stage.1,
        screens.depth(),
        opts.clicks.len(),
        errors.len()
    );
    for error in errors.iter().take(5) {
        println!("  script error: {error}");
    }
    for message in screens.messages().iter().take(20) {
        println!("  message: {} {:?}", message.name, message.args);
    }
    println!("wrote {}", out.display());
    Ok(())
}

/// One step of a scripted run (`--menu-script` or `--window-script`), driven through the same
/// front end and events as the window.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptStep {
    /// Run this many frames.
    Frames(u32),
    /// Run frames for this many seconds.
    Wait(f32),
    /// HARNESS ONLY (headless): run frames while the played game is busy (scripted input queued, or a `travel-resolve`
    /// waiting for an encounter to end, see `Play::is_busy`), at most this many. The windowed run takes it as `frames`.
    Idle(u32),
    /// The pointer moves to this window pixel.
    Move(f64, f64),
    /// The left button is pressed, at the pointer.
    Press,
    /// The left button is released, at the pointer.
    Release,
    /// A move, a press and a release, with no frame between them.
    Click(f64, f64),
    /// A right click through the same input path as the window.
    RightClick(f64, f64),
    /// Escape pressed, then released, as the window delivers them.
    Escape,
    /// HARNESS ONLY (headless): queue the start's intro movies (`video::INTRO`) as the window's start does; the frames
    /// that follow play them, and each movie's open is logged (`video playing: NAME`). Silent: no audio device.
    Intro,
    /// Write the screens to this PNG.
    Screenshot(PathBuf),
    /// Print each screen on display with its draw item count.
    Report,
    /// Start playing this area of the campaign with the player blueprint as the hero, as a new
    /// game does after the character creation.
    Start(String),
    /// Load a saved game: a slot folder name (`Slot_17`) under `DAO_SAVES` (the `Saves` folder), or
    /// a `.das` path. Plays its area with its party, as the Load Game entry of the menu does.
    Load(String),
    /// Write the session as slot N under `DAO_SAVES` (the `Saves` folder, which must be set).
    Save(u32),
    /// Open a GUI screen by name, as a menu's push does (for the checks of a screen's data).
    Screen(String),
    /// Type text into the focused text field of the top screen (`\u{8}` is a backspace).
    Type(String),
    /// Set the save screen's mode before it opens (`SaveLoad.SetSaveLoadMode`: 1 saves, 2 loads).
    SaveMode(f64),
    /// Queue one scripted input of the played game (the `--script-input` ops of `--play`:
    /// `walk x,y`, `place x,y`, `talk RESREF`, `attack TAG`, `key K:N`).
    Play(String),
    /// Print the played game's state: the hero, its area, the conversation, the creatures that move.
    Status(String),
    /// Scroll the mouse wheel by this many lines (positive zooms in).
    Wheel(f32),
    /// Press and release one of the window's keys (`F5` quick save, `F9` quick load, or a key a rebinding waits for), as
    /// the window does. The key is named as its `KeyCode` (`KeyJ`, `F7`).
    KeyPress(KeyCode),
    /// Close the window (or end the run), as the GUI's quit does: a script's last step, so its window does not stay open.
    Quit,
}

/// The `.das` of a save slot: a `.das` path as it is, or `Slot_<n>` in the saves folder (`DAO_SAVES`, else the
/// port's own `Characters/<hero>/Saves`).
fn save_path(slot: &str) -> PathBuf {
    if slot.ends_with(".das") {
        return PathBuf::from(slot);
    }
    dragonage::screens_backend::saveload::saves_folder()
        .join(slot)
        .join("savegame.das")
}

/// Parse a script: steps separated by `;`, for example
/// `move 957,571; wait 0.5; press; wait 0.05; release; wait 2; report; screenshot a.png`.
/// `hover` is `move`, and `frames N` runs N frames.
pub fn parse_script(text: &str) -> Result<Vec<ScriptStep>> {
    let point = |args: &str| -> Result<(f64, f64)> {
        let (x, y) = args
            .split_once(',')
            .ok_or_else(|| anyhow!("expected x,y, got {args:?}"))?;
        Ok((x.trim().parse()?, y.trim().parse()?))
    };
    let mut steps = Vec::new();
    for step in text.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let (verb, args) = step.split_once(' ').unwrap_or((step, ""));
        let args = args.trim();
        steps.push(match verb {
            "frames" => ScriptStep::Frames(
                args.parse()
                    .with_context(|| format!("frames wants a count in {step:?}"))?,
            ),
            "idle" => ScriptStep::Idle(
                args.parse()
                    .with_context(|| format!("idle wants a count in {step:?}"))?,
            ),
            "wait" => {
                let seconds: f32 = args
                    .parse()
                    .with_context(|| format!("wait wants seconds in {step:?}"))?;
                if seconds.is_nan() || seconds < 0.0 {
                    bail!("wait wants a time of zero or more in {step:?}");
                }
                ScriptStep::Wait(seconds)
            }
            "move" | "hover" => {
                let (x, y) = point(args).with_context(|| format!("in {step:?}"))?;
                ScriptStep::Move(x, y)
            }
            "press" => ScriptStep::Press,
            "release" => ScriptStep::Release,
            "click" => {
                let (x, y) = point(args).with_context(|| format!("in {step:?}"))?;
                ScriptStep::Click(x, y)
            }
            "rightclick" => {
                let (x, y) = point(args).with_context(|| format!("in {step:?}"))?;
                ScriptStep::RightClick(x, y)
            }
            "escape" => ScriptStep::Escape,
            "intro" => ScriptStep::Intro,
            "quit" => ScriptStep::Quit,
            "screenshot" if !args.is_empty() => ScriptStep::Screenshot(PathBuf::from(args)),
            "report" => ScriptStep::Report,
            "start" if !args.is_empty() => ScriptStep::Start(args.to_string()),
            "load" if !args.is_empty() => ScriptStep::Load(args.to_string()),
            "screen" if !args.is_empty() => ScriptStep::Screen(args.to_string()),
            "type" if !args.is_empty() => ScriptStep::Type(args.to_string()),
            "savemode" => ScriptStep::SaveMode(
                args.parse()
                    .with_context(|| format!("savemode wants 1 or 2 in {step:?}"))?,
            ),
            "save" => ScriptStep::Save(
                args.parse()
                    .with_context(|| format!("save wants a slot number in {step:?}"))?,
            ),
            "play" if !args.is_empty() => {
                play::parse_script(args).with_context(|| format!("in {step:?}"))?;
                ScriptStep::Play(args.to_string())
            }
            "status" => ScriptStep::Status(args.to_string()),
            "wheel" => ScriptStep::Wheel(
                args.parse()
                    .with_context(|| format!("wheel wants lines in {step:?}"))?,
            ),
            "keypress" => {
                ScriptStep::KeyPress(crate::keymap::from_name(args).ok_or_else(|| {
                    anyhow!("keypress wants a key name (F5, KeyJ, ...) in {step:?}")
                })?)
            }
            _ => bail!("unknown script step {step:?}"),
        });
    }
    Ok(steps)
}

/// How a scripted run passes time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clock {
    /// Each frame is [`FRAME_MS`] long, and the script runs as fast as it can: the headless preview.
    Simulated,
    /// Frames come at the wall clock, as in the window: a frame sleeps about [`FRAME_MS`], then
    /// advances by the time since the last frame.
    Real,
}

/// The frames of a scripted run, on its clock.
struct Timer {
    clock: Clock,
    last: Instant,
    /// With `ORIGINS_DRAW_FRAMES=1`, each frame is drawn into this target as the window draws it,
    /// so the rendering path (GUI meshes, particle buffers, the frame's writes) runs headless.
    target: Option<wgpu::TextureView>,
}

impl Timer {
    /// One frame.
    fn frame(&mut self, front: &mut Front) -> Control {
        let frame = Duration::from_millis(u64::from(FRAME_MS));
        let dt = match self.clock {
            Clock::Simulated => frame,
            Clock::Real => {
                thread::sleep(frame);
                let now = Instant::now();
                let dt = (now - self.last).min(MAX_FRAME);
                self.last = now;
                dt
            }
        };
        let begun = profile::frame_begin();
        let control = profile::time("front advance", || front.advance_state(dt));
        let draw = control == Control::Continue && std::env::var_os("ORIGINS_DRAW_FRAMES").is_some();
        let target = if draw {
            let target = self.target.get_or_insert_with(|| {
                let texture = gui::offscreen_target(&front.gpu, front.size);
                texture.create_view(&wgpu::TextureViewDescriptor::default())
            });
            Some(&*target)
        } else {
            None
        };
        front.finish_frame(target);
        if let Some(summary) = profile::frame_end(begun) {
            if profile::logging() {
                let phases = profile::take_report(summary.frames)
                    + &dragonage::profile::take_phases(summary.frames);
                eprintln!("{}", summary.log(&phases));
            }
            front.update_stats(&summary);
        }
        control
    }

    fn frames(&mut self, front: &mut Front, count: u32) -> Control {
        for _ in 0..count {
            if self.frame(front) == Control::Exit {
                return Control::Exit;
            }
        }
        Control::Continue
    }

    /// HARNESS ONLY (`idle N`): run frames while the played game is busy, at most `count` (see `ScriptStep::Idle`).
    fn idle(&mut self, front: &mut Front, count: u32) -> Control {
        for _ in 0..count {
            if !front.world.as_ref().is_some_and(|w| w.play.is_busy()) {
                break;
            }
            if self.frame(front) == Control::Exit {
                return Control::Exit;
            }
        }
        Control::Continue
    }

    fn wait(&mut self, front: &mut Front, seconds: f32) -> Control {
        match self.clock {
            Clock::Simulated => {
                let count = (seconds * 1000.0 / FRAME_MS as f32).round() as u32;
                self.frames(front, count)
            }
            Clock::Real => {
                let end = Instant::now() + Duration::from_secs_f32(seconds);
                while Instant::now() < end {
                    if self.frame(front) == Control::Exit {
                        return Control::Exit;
                    }
                }
                Control::Continue
            }
        }
    }
}

/// What a [`ScriptStep::Report`] found: the step's index, and each screen on display (bottom first)
/// with its draw item count.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawReport {
    pub step: usize,
    pub screens: Vec<(String, usize)>,
}

/// Run `steps` through `front`, with the events and frames the window would have. `shot` writes
/// the screens to a PNG. Returns one [`DrawReport`] per [`ScriptStep::Report`].
fn drive(
    front: &mut Front,
    steps: &[ScriptStep],
    clock: Clock,
    mut shot: impl FnMut(&mut Front, &Path) -> Result<()>,
) -> Result<Vec<DrawReport>> {
    let mut timer = Timer {
        clock,
        last: Instant::now(),
        target: None,
    };
    let mut reports = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let control = match step {
            ScriptStep::Frames(n) => timer.frames(front, *n),
            ScriptStep::Idle(n) => timer.idle(front, *n),
            ScriptStep::Wait(seconds) => timer.wait(front, *seconds),
            other => apply(front, other, index, &mut reports, &mut shot)?,
        };
        if control == Control::Exit {
            println!("step {index}: the GUI quit");
            break;
        }
    }
    Ok(reports)
}

/// One step that does not pass time (`frames` and `wait` are the driver's): the events, the screens,
/// the game's ops and the reports. Returns Exit when the step quits the GUI.
fn apply(
    front: &mut Front,
    step: &ScriptStep,
    index: usize,
    reports: &mut Vec<DrawReport>,
    shot: &mut impl FnMut(&mut Front, &Path) -> Result<()>,
) -> Result<Control> {
    let control = match step {
        ScriptStep::Move(x, y) => {
            front.on_cursor_moved(*x, *y);
            Control::Continue
        }
        ScriptStep::Press => {
            front.on_mouse_left(true);
            Control::Continue
        }
        ScriptStep::Release => {
            front.on_mouse_left(false);
            Control::Continue
        }
        ScriptStep::Click(x, y) => {
            front.on_cursor_moved(*x, *y);
            front.on_mouse_left(true);
            front.on_mouse_left(false);
            Control::Continue
        }
        ScriptStep::RightClick(x, y) => {
            front.on_cursor_moved(*x, *y);
            front.on_mouse_right(true);
            front.on_mouse_right(false);
            Control::Continue
        }
        ScriptStep::Escape => {
            front.on_key(KeyCode::Escape, true);
            front.on_key(KeyCode::Escape, false);
            Control::Continue
        }
        ScriptStep::Intro => {
            front.intro = Some(Playlist::new(front.rm.clone(), &crate::video::INTRO, None));
            Control::Continue
        }
        ScriptStep::Screenshot(path) => {
            shot(front, path)?;
            Control::Continue
        }
        ScriptStep::KeyPress(code) => {
            front.on_key(*code, true);
            front.on_key(*code, false);
            Control::Continue
        }
        ScriptStep::Quit => Control::Exit,
        ScriptStep::Start(spec) => {
            // `AREA` or `AREA HERO_BLUEPRINT` (the hero's models and stats come from it)
            let (area, hero) = spec.split_once(' ').unwrap_or((spec, ""));
            front.start_area(area, hero.trim());
            front.mem_report(&format!("after start {area}"));
            Control::Continue
        }
        ScriptStep::Screen(name) => {
            if let Err(e) = front.screens.push(name) {
                println!("screen: {name} failed: {e:#}");
            }
            Control::Continue
        }
        ScriptStep::Type(text) => {
            if !front.on_text(text) {
                println!("type: no text field has the focus");
            }
            Control::Continue
        }
        ScriptStep::SaveMode(mode) => {
            front.screens.set_save_mode(*mode);
            Control::Continue
        }
        ScriptStep::Save(number) => {
            match front.save_slot(*number) {
                Ok(folder) => println!("save: {}", folder.display()),
                Err(e) => println!("save: failed: {e:#}"),
            }
            Control::Continue
        }
        ScriptStep::Load(slot) => {
            let path = save_path(slot);
            match front.load_save(&path) {
                Ok(()) => println!("load: {}", path.display()),
                Err(e) => println!("load: {} failed: {e:#}", path.display()),
            }
            front.mem_report(&format!("after load {slot}"));
            Control::Continue
        }
        ScriptStep::Play(ops) => {
            match (front.world.as_mut(), play::parse_script(ops)) {
                (Some(world), Ok(ops)) => world.play.push_script(ops),
                (None, _) => println!("play: no game is running"),
                (_, Err(e)) => println!("play: {e:#}"),
            }
            Control::Continue
        }
        ScriptStep::Wheel(steps) => {
            front.on_wheel(*steps);
            Control::Continue
        }
        ScriptStep::Status(tag) => {
            match front.world.as_mut() {
                Some(world) => println!("status: {}", world.play.status(tag)),
                None => println!("status: no game is running"),
            }
            front.mem_report("status");
            Control::Continue
        }
        ScriptStep::Report => {
            if trace_enabled() {
                eprintln!("report: texts {:?}", front.screens.top_texts());
                // ORIGINS_GUI_EVAL="a.b,c.d": the values of these variables of the top screen
                if let Some(paths) = std::env::var_os("ORIGINS_GUI_EVAL") {
                    for path in paths.to_string_lossy().split(',') {
                        eprintln!("report: {path} = {}", front.screens.eval_top(path));
                    }
                }
                if let Some(under) = std::env::var_os("ORIGINS_GUI_DUMP") {
                    for line in front.screens.dump_top(&under.to_string_lossy()) {
                        eprintln!("report: clip {line}");
                    }
                }
            }
            reports.push(DrawReport {
                step: index,
                screens: front.screens.draw_items(),
            });
            Control::Continue
        }
        ScriptStep::Frames(_) | ScriptStep::Wait(_) | ScriptStep::Idle(_) => Control::Continue,
    };
    Ok(control)
}

/// Write the screens as the front end draws them now to the PNG at `path`.
fn save_screen(front: &mut Front, path: &Path) -> Result<()> {
    let size = front.size;
    // The window's renderers write to its surface format, so the picture is drawn in that format.
    let target = gui::offscreen_target_as(&front.gpu, size, front.format);
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    front.finish_frame(Some(&view));
    gui::read_back(&front.gpu, &target, size)?
        .save(path)
        .with_context(|| format!("writing {}", path.display()))?;
    println!("wrote {}", path.display());
    Ok(())
}

/// The steps a window runs (`--load`, see `run_menu`): one at a time on the window's frames. A `wait` or
/// `frames` holds the script until its time or frame count has passed, so the window draws the frames the
/// script waits for.
struct WindowScript {
    steps: VecDeque<ScriptStep>,
    index: usize,
    /// The frames the script still holds for (`frames N`), and the instant it holds until (`wait SECS`).
    frames: u32,
    until: Option<Instant>,
}

impl WindowScript {
    /// Run the steps that are due at `now`, on this window frame. Exit when a step quits the GUI.
    fn tick(&mut self, front: &mut Front, now: Instant) -> Result<Control> {
        if let Some(until) = self.until {
            if now < until {
                return Ok(Control::Continue);
            }
            self.until = None;
        }
        if self.frames > 0 {
            self.frames -= 1;
            return Ok(Control::Continue);
        }
        let mut reports = Vec::new();
        while let Some(step) = self.steps.pop_front() {
            let index = self.index;
            self.index += 1;
            match step {
                ScriptStep::Frames(n) | ScriptStep::Idle(n) => {
                    self.frames = n;
                    break;
                }
                ScriptStep::Wait(seconds) => {
                    // From when the step is reached, not from `now`: a `load` earlier in this tick blocks
                    // for seconds, and a wait counted from before it ends before the window is on screen.
                    self.until = Some(Instant::now() + Duration::from_secs_f32(seconds));
                    break;
                }
                other => {
                    if apply(front, &other, index, &mut reports, &mut save_screen)? == Control::Exit
                    {
                        return Ok(Control::Exit);
                    }
                }
            }
        }
        Ok(Control::Continue)
    }
}

/// Run the front end through `script` (see [`parse_script`]), with the screenshots and reports the
/// script asks for. `clock` says how time passes.
pub fn run_script(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    campaign: &Campaign,
    playable: &[Campaign],
    opts: &Options,
    script: &str,
    clock: Clock,
) -> Result<()> {
    let steps = parse_script(script)?;
    let size = opts.size.unwrap_or((1024, 768));
    let gpu = gpu::headless().context("running the menu needs a GPU adapter")?;
    let requested = crate::options_file::saved_antialias().unwrap_or(gpu::MAIN_SAMPLES);
    let renderer = Renderer::new_msaa(&gpu, gpu::OFFSCREEN_FORMAT, requested);
    println!(
        "capture AA {}x (requested {requested}x)",
        renderer.samples()
    );
    let portrait_renderer = Renderer::new(&gpu, gpu::OFFSCREEN_FORMAT);
    let gui = GuiRenderer::new(&gpu, gpu::OFFSCREEN_FORMAT);
    let mut front = Front::new(
        Arc::clone(rm),
        names.to_vec(),
        campaign.clone(),
        gpu,
        renderer,
        portrait_renderer,
        gui,
        size,
    )?;
    front.playable = playable.to_vec();
    publish_other_campaigns(&mut front.screens, &front.playable);
    // Silent playback using the normal audio mixer, or request logging only.
    if let Some(path) = std::env::var_os("ORIGINS_AUDIO_CAPTURE") {
        let names = Arc::new(names.to_vec());
        let path = PathBuf::from(path);
        let audio = AppAudio::capture(Arc::clone(rm), names, Default::default(), &path)
            .with_context(|| format!("opening gameplay audio capture {}", path.display()))?;
        front.audio = Some(audio);
    } else if std::env::var_os("ORIGINS_AUDIO_LOG").is_some() {
        let names = Arc::new(names.to_vec());
        let (audio, _rx) = AppAudio::offline(Arc::clone(rm), names, Default::default());
        front.audio = Some(audio);
    }
    let reports = drive(&mut front, &steps, clock, save_screen)?;
    for report in &reports {
        let items: Vec<String> = report
            .screens
            .iter()
            .map(|(name, count)| format!("{name} {count}"))
            .collect();
        println!(
            "step {}: {} on display: {}",
            report.step,
            items.len(),
            items.join(", ")
        );
    }
    for error in front.screens.errors().iter().take(5) {
        println!("  script error: {error}");
    }
    Ok(())
}

/// The hero portrait (`Hero.jpg`, 256 x 512) of a game that has none: the middle of the frame, a column as tall as the
/// frame at 1:2, where the third-person camera keeps the hero. GUESSED: the original renders the character itself
/// (`FUN_00646280`, unread). None when the frame is too small or the encode fails.
fn portrait_jpeg(frame: &image::RgbaImage) -> Option<Vec<u8>> {
    let (width, height) = frame.dimensions();
    let column = (height / 2).min(width);
    if column < 16 {
        return None;
    }
    let crop =
        image::imageops::crop_imm(frame, (width - column) / 2, 0, column, column * 2).to_image();
    let rgb = image::DynamicImage::ImageRgba8(image::imageops::resize(
        &crop,
        256,
        512,
        image::imageops::FilterType::Triangle,
    ))
    .to_rgb8();
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85)
        .encode_image(&rgb)
        .ok()?;
    Some(bytes)
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn a_portrait_is_a_256_by_512_jpeg_of_the_frames_middle() {
        let frame = image::RgbaImage::from_pixel(400, 200, image::Rgba([200, 50, 50, 255]));
        let jpg = portrait_jpeg(&frame).expect("a portrait");
        assert_eq!(&jpg[..2], &[0xff, 0xd8], "a JPEG");
        let back = image::load_from_memory_with_format(&jpg, image::ImageFormat::Jpeg).unwrap();
        assert_eq!((back.width(), back.height()), (256, 512));
        assert!(portrait_jpeg(&image::RgbaImage::new(8, 8)).is_none());
    }

    use super::*;
    use dragonage::campaigns::Campaigns;

    #[test]
    fn parses_scripts() {
        let steps = parse_script(
            "frames 300; intro; wait 0.5; move 957,571; press; release; click 1,2; rightclick 3,4; hover 1,2; escape; report; screenshot a.png; quit",
        )
        .unwrap();
        assert_eq!(
            steps,
            vec![
                ScriptStep::Frames(300),
                ScriptStep::Intro,
                ScriptStep::Wait(0.5),
                ScriptStep::Move(957.0, 571.0),
                ScriptStep::Press,
                ScriptStep::Release,
                ScriptStep::Click(1.0, 2.0),
                ScriptStep::RightClick(3.0, 4.0),
                ScriptStep::Move(1.0, 2.0),
                ScriptStep::Escape,
                ScriptStep::Report,
                ScriptStep::Screenshot(PathBuf::from("a.png")),
                ScriptStep::Quit,
            ]
        );
        for bad in [
            "jump 3",
            "click 3",
            "frames",
            "move 1",
            "wait",
            "wait -1",
            "keypress Nope",
        ] {
            assert!(parse_script(bad).is_err(), "{bad:?} should not parse");
        }
        assert_eq!(
            parse_script("keypress F5; keypress F9").unwrap(),
            vec![
                ScriptStep::KeyPress(KeyCode::F5),
                ScriptStep::KeyPress(KeyCode::F9),
            ]
        );
    }

    /// The front end over the install in `DAO_PATH`, or None when that is not set.
    fn test_front() -> Option<Front> {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set; skipping");
            return None;
        };
        let dir = PathBuf::from(dir);
        // These fixtures exercise the interactive cutscene and its handoff to the HUD.
        // Use the same movie setting as the scripted player, so Escape reaches the
        // cutscene even when game_intro_head.bik is installed.
        crate::video::skip_by_default(true);
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
        let campaigns = Campaigns::discover(&dir);
        let campaign = campaigns
            .campaign("Single Player")
            .expect("the Single Player campaign")
            .clone();
        let gpu = gpu::headless().expect("a GPU adapter");
        let renderer = Renderer::new(&gpu, gpu::OFFSCREEN_FORMAT);
        let portrait_renderer = Renderer::new(&gpu, gpu::OFFSCREEN_FORMAT);
        let gui = GuiRenderer::new(&gpu, gpu::OFFSCREEN_FORMAT);
        Some(
            Front::new(
                Arc::new(rm),
                names,
                campaign,
                gpu,
                renderer,
                portrait_renderer,
                gui,
                (1024, 768),
            )
            .unwrap(),
        )
    }

    /// Open a real area through the normal front end for tests that inspect the resulting scene.
    pub(crate) fn area_for_test(name: &str) -> (Play, Scene) {
        let mut front = test_front().expect("DAO_PATH");
        front.start_area(name, "");
        let world = front.world.take().expect("the area starts");
        (world.play, world.cpu)
    }

    #[test]
    #[ignore = "needs DAO_PATH and a graphics adapter"]
    fn skipping_the_dalish_opening_reaches_the_hunters_without_a_click() {
        let mut front = test_front().expect("DAO_PATH");
        crate::video::skip_by_default(false);
        front.begin_character_creation(chargen::MODULE_ORIGINS);
        for (message, choice) in [
            ("GUICharGen.CharGenSelectGender", chargen::GENDER_MALE),
            ("GUICharGen.CharGenSelectRace", chargen::RACE_ELF),
            ("GUICharGen.CharGenSelectClass", chargen::CLASS_WARRIOR),
            ("GUICharGen.CharGenSelectBackground", 1),
            ("GUICharGen.CharGenEnd", chargen::CHARGEN_EXIT_ADVANCED as u32),
        ] {
            front.screens.send_to(Some("chargen"), message,
                &["0".into(), "0".into(), choice.to_string()]).unwrap();
        }
        front.run_new_game();
        for (frames, expected) in [(120, "game_intro"), (80, "bed100cs_intro")] {
            for _ in 0..frames {
                front.advance_without_draw(Duration::from_millis(u64::from(FRAME_MS)));
            }
            let world = front.world.as_mut().expect("new game");
            let status = world.play.status("");
            assert!(status.contains("area bed100ar_forest_clearing "), "{status}");
            let cut = world.play.current_cutscene().unwrap();
            assert_eq!(cut.name, expected);
            assert!(world.play.cinematic_movie_playing());
            let previous = (expected == "game_intro").then(|| front.frame_image().unwrap());
            front.on_key(KeyCode::Escape, true);
            front.on_key(KeyCode::Escape, false);
            if let Some(previous) = previous {
                let mut next_movie = false;
                for frame in 0..8 {
                    let play = &front.world.as_ref().unwrap().play;
                    if play.cinematic_movie_playing()
                        && play.current_cutscene().is_some_and(|cut| cut.name == "bed100cs_intro")
                    {
                        next_movie = true;
                        break;
                    }
                    assert!(
                        front.frame_image().unwrap().as_raw() == previous.as_raw(),
                        "the 3D world flashed during movie handoff on frame {frame}",
                    );
                    front.advance_without_draw(Duration::from_millis(u64::from(FRAME_MS)));
                }
                assert!(next_movie, "the next movie took over the held image");
            }
        }
        // Wine skips the whole introduction and opens Tamlen’s next dialogue shot.
        for _ in 0..120 {
            front.advance_without_draw(Duration::from_millis(u64::from(FRAME_MS)));
        }
        let world = front.world.as_ref().unwrap();
        let playback = world.play.current_cutscene().expect("Tamlen speaking to the Warden");
        assert_eq!(playback.name, "51666_intro_1");
        assert!((1.5..2.5).contains(&playback.time), "live shot at {} s", playback.time);
        let expected_replies = [51794, 51829, 51827, 51825];
        for _ in 0..3000 {
            front.advance_without_draw(Duration::from_millis(u64::from(FRAME_MS)));
            if front.world.as_ref().unwrap().play.visible_reply_strrefs() == expected_replies {
                return;
            }
        }
        panic!("the hunters' four dialogue choices never became available after the second Escape");
    }

    #[test]
    #[ignore = "needs DAO_PATH and a graphics adapter"]
    fn skipping_a_dalish_statement_reaches_the_next_real_choices_without_replaying_the_cut() {
        let mut front = test_front().expect("DAO_PATH");
        crate::video::skip_by_default(false);
        let (audio, _commands) = AppAudio::offline(
            front.rm.clone(), Arc::new(front.names.clone()), Default::default(),
        );
        front.audio = Some(audio);
        let steps = parse_script(
            "start bed100ar_forest_clearing default_elf_dal_w; frames 120; escape; frames 80; \
             escape; frames 3150; keypress Digit4; frames 1500; keypress Digit1; frames 1650; keypress Digit3"
        ).unwrap();
        drive(&mut front, &steps, Clock::Simulated, |_, _| unreachable!()).unwrap();
        let dt = Duration::from_millis(u64::from(FRAME_MS));
        for _ in 0..48 {
            front.advance_without_draw(dt);
        }
        assert_eq!(
            front.world.as_ref().unwrap().play.current_cutscene().map(|cut| cut.name.as_str()),
            Some("51680_intro_7_2"),
            "the human is answering the accusation",
        );
        front.on_key(KeyCode::Escape, true);
        front.on_key(KeyCode::Escape, false);

        let mut saw_trust_cut = false;
        for _ in 0..1900 {
            front.advance_without_draw(dt);
            let play = &front.world.as_ref().unwrap().play;
            if let Some(cut) = play.current_cutscene() {
                saw_trust_cut |= cut.name == "51684_intro_9";
            } else if saw_trust_cut {
                // There is a short dispatch interval as the graph passes through its silent
                // continuation replies. Playing the four recorded statements again takes seconds.
                for _ in 0..16 {
                    front.advance_without_draw(dt);
                }
                let play = &front.world.as_ref().unwrap().play;
                let mut replies = play.visible_reply_strrefs();
                replies.sort_unstable();
                assert_eq!(replies, [51812, 51815, 51818]);
                assert!(play.holds_dialogue_shot());
                return;
            }
        }
        panic!("Escape stranded the dialogue on a line with only an empty continuation");
    }

    #[test]
    #[ignore = "needs DAO_PATH with Awakening and a graphics adapter"]
    fn a_save_selects_awakening_again_after_switching_back_to_origins() {
        use dragonage::rules::tables::{EXPERIENCE, LEVEL};

        let mut front = test_front().expect("DAO_PATH");
        let installed = Campaigns::discover(front.rm.root().unwrap());
        let expansion = installed
            .campaign(dragonage::chargen::MODULE_AWAKENING)
            .unwrap()
            .clone();
        front.playable = installed.playable;
        assert_eq!(
            campaign_for_save(
                &front.playable,
                &front.campaign,
                "single player",
                &expansion.entry_area,
            )
            .unwrap()
            .uid,
            expansion.uid
        );
        let script = filetype::from_extension("ncs").unwrap();
        assert!(!front.rm.has("gxa_module", script));
        front.begin_character_creation(&expansion.uid);
        assert!(front.newgame.is_some());
        assert!(front.rm.has("gxa_module", script));
        // Deliver the actual character-creation movie messages so its world and new hero
        // reach the same campaign entry path used after accepting Quick Play.
        for (message, choice) in [
            ("GUICharGen.CharGenSelectGender", chargen::GENDER_MALE),
            ("GUICharGen.CharGenSelectRace", chargen::RACE_HUMAN),
            ("GUICharGen.CharGenSelectClass", chargen::CLASS_WARRIOR),
            ("GUICharGen.CharGenSelectBackground", 5), // Human Noble
        ] {
            front
                .screens
                .send_to(
                    Some("chargen"),
                    message,
                    &["0".into(), "0".into(), choice.to_string()],
                )
                .unwrap();
        }
        front
            .screens
            .send_to(
                Some("chargen"),
                "GUICharGen.CharGenEnd",
                &["0".into(), "0".into(), "1".into()],
            )
            .unwrap();
        front.run_new_game();
        assert!(front.newgame.is_none());
        let (root, _) = front
            .world
            .as_mut()
            .expect("the expansion entry area")
            .play
            .save_tree()
            .unwrap();
        let restore = dragonage::save_session::restore_from_tree(&root).unwrap();
        assert_eq!(restore.area, "int100ar_exterior");
        assert!(restore
            .campaign_resource
            .eq_ignore_ascii_case(&expansion.uid));
        assert!(restore.hero.stats.contains(&(LEVEL, 18.0)));
        assert!(restore.hero.stats.contains(&(EXPERIENCE, 102_001.0)));
        let path =
            std::env::temp_dir().join(format!("origins_engine-awakening-{}.das", std::process::id()));
        std::fs::write(&path, dragonage::das::write(&root).unwrap()).unwrap();
        front.back_to_menu();
        front.begin_character_creation(dragonage::chargen::MODULE_ORIGINS);
        assert!(!front.rm.has("gxa_module", script));
        front
            .load_save(&path)
            .expect("open the expansion save from Origins");
        std::fs::remove_file(path).unwrap();
        assert!(front.rm.has("gxa_module", script));
        assert_eq!(front.campaign.uid, expansion.uid);
        let status = front.world.as_mut().unwrap().play.status("");
        assert!(status.contains("area int100ar_exterior "), "{status}");
        assert!(status.contains("level 18 xp 102001"), "{status}");
    }

    /// A press and release at window pixel `(x, y)` as the window gets them: the pointer moves, a
    /// frame later the button goes down, and the release comes a frame after that.
    fn tap(x: u32, y: u32) -> String {
        format!("move {x},{y}; wait 0.5; press; wait 0.05; release; wait 2")
    }

    /// Opening a screen from the start menu and closing it must leave the menu drawn as it was:
    /// the same draw items on the same single screen. Options (closed with Cancel, and with
    /// Escape), Credits and Player Profile (closed with Escape) are opened in turn, the pointer is
    /// moved off the buttons before each count so a rollover highlight does not count, and the
    /// Options screen is opened and closed twice. Needs the install in `DAO_PATH`, and is skipped
    /// without one.
    #[test]
    fn start_menu_comes_back_after_each_screen() {
        let Some(mut front) = test_front() else {
            return;
        };
        let away = "move 100,100; wait 1; report";
        let script = [
            "frames 300; report".to_string(),
            // Options, closed with Cancel
            tap(957, 571),
            tap(772, 729),
            away.to_string(),
            // Options, closed with Cancel, again
            tap(957, 571),
            tap(772, 729),
            away.to_string(),
            // Options, closed with Escape
            tap(957, 571),
            "escape; wait 2".to_string(),
            away.to_string(),
            // Credits, closed with Escape
            tap(945, 604),
            "escape; wait 2".to_string(),
            away.to_string(),
            // Player Profile, closed with Escape
            tap(934, 537),
            "escape; wait 2".to_string(),
            away.to_string(),
        ]
        .join("; ");
        let steps = parse_script(&script).unwrap();
        let reports = drive(&mut front, &steps, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();

        assert_eq!(reports.len(), 6);
        let before = &reports[0];
        assert_eq!(
            before.screens.len(),
            1,
            "the start menu alone before any screen"
        );
        assert_eq!(before.screens[0].0, START_MENU);
        for (i, after) in reports.iter().enumerate().skip(1) {
            assert_eq!(
                after.screens, before.screens,
                "report {i} (step {}): the start menu after the screen",
                after.step
            );
        }
    }

    /// The window plays the game: an area started from the script has the hero, the HUD and the
    /// conversation flow, and a click-to-talk reaches the merchant. Skipped without `DAO_PATH`.
    #[test]
    fn the_window_plays_the_game() {
        let Some(mut front) = test_front() else {
            return;
        };
        // Redcliffe's area script enables team 52 (including the merchant) only
        // in the abandoned village after the hall fight. Set both plot flags
        // before entry so the script, rather than a forced talk, supplies the NPC.
        let script =
            "start den220ar_noble_tavern; frames 10; escape; frames 10; \
             play plot arl100pt_siege_prep 12; play plot arl100pt_enter_castle 22; frames 5; \
             play area arl100ar_redcliffe_village; frames 100; play place 274,291; \
             play use arl100cr_despmerch; frames 150";
        let steps = parse_script(script).unwrap();
        drive(&mut front, &steps, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let play = &mut front.world.as_mut().expect("a game is running").play;
        let status = play.status("arl100cr_guard");
        assert!(status.contains("hud true"), "{status}");
        assert!(
            status.contains("arl100cr_guard"),
            "the guard walks: {status}"
        );
        assert!(status.contains("talk true"), "the merchant talks: {status}");
        // An unrelated ambient or story scene must not satisfy this test.
        assert_eq!(play.visible_reply_strrefs(), [163008, 163010, 163012, 163015]);
    }

    /// The quickbar's slots are enabled when the HUD starts (pass 224). A slot's icon is a push button that is disabled
    /// while its member is not in the party (`MemberInActiveParty`, which counts `Party.Members`), and it decides that
    /// when it is created: the HUD's values were set on no screen at all (`set_value` reaches the screens on display),
    /// so the party was empty then and every slot stayed disabled, and a click used no ability. Skipped without
    /// `DAO_PATH`.
    #[test]
    fn the_quickbar_slots_are_enabled_when_the_hud_starts() {
        let Some(mut front) = test_front() else {
            return;
        };
        let steps =
            parse_script("start arl100ar_redcliffe_village; frames 10; escape; frames 30").unwrap();
        drive(&mut front, &steps, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let play = &mut front.world.as_mut().expect("a game is running").play;
        let icon = "QuickbarAndEffectBar_mc.Quickbar_mc.QuickbarSlots_mc.Slot1_mc.m_CurrentAbility";
        let set = play.hud_value("quickbar", &format!("{icon}.m_bErrorWarningSet"));
        assert!(set.contains("false"), "the slot is held disabled: {set}");
        let enabled = play.hud_value("quickbar", &format!("{icon}.m_bPushButtonEnabled"));
        assert!(enabled.contains("true"), "the slot is disabled: {enabled}");
    }

    /// A press on a portrait selects the member it is on (pass 229). The portraits movie's rollover sets
    /// `GameModeExplore.GUITargetedPlayer` to the member's object id (0 off the portrait), and its press has no action
    /// of its own, so the release selects the member the value names. Before this, a portrait click did nothing.
    /// Skipped without `DAO_PATH`.
    #[test]
    fn a_portrait_press_selects_the_member_it_is_on() {
        let Some(mut front) = test_front() else {
            return;
        };
        let steps = parse_script(
            "start arl100ar_redcliffe_village; frames 10; escape; frames 30; play party gen00fl_alistair; frames 30",
        )
        .unwrap();
        drive(&mut front, &steps, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let play = &mut front.world.as_mut().expect("a game is running").play;
        let (party, _) = play.party_and_selection();
        assert!(party.len() > 1, "a companion joins the party: {party:?}");
        let member = party[1];
        // Off the portrait (0): the release selects nothing
        play.set_hud_value(
            "portraits",
            "GameModeExplore.GUITargetedPlayer",
            flash::avm::HostValue::Number(0.0),
        );
        play.select_hovered_member();
        assert_ne!(play.party_and_selection().1, vec![member]);
        // On the companion's portrait: it is selected
        play.set_hud_value(
            "portraits",
            "GameModeExplore.GUITargetedPlayer",
            flash::avm::HostValue::Number(f64::from(member.0)),
        );
        play.select_hovered_member();
        assert_eq!(play.party_and_selection().1, vec![member]);
    }

    /// The portraits' hold button and the H key keep one hold: the button's `Party.HoldPositions` holds the party when true
    /// and lets it follow when false, and the key writes its state back to the button. Skipped without `DAO_PATH`.
    #[test]
    fn the_hold_button_and_the_key_share_one_hold() {
        let Some(mut front) = test_front() else {
            return;
        };
        let steps = parse_script(
            "start arl100ar_redcliffe_village; frames 10; escape; frames 30; play party gen00fl_alistair; frames 30",
        )
        .unwrap();
        drive(&mut front, &steps, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let play = &mut front.world.as_mut().expect("a game is running").play;
        play.set_hud_value(
            "portraits",
            "Party.HoldPositions",
            flash::avm::HostValue::Boolean(true),
        );
        play.hold_button();
        assert!(play.is_held(), "the button holds the party");
        play.set_hud_value(
            "portraits",
            "Party.HoldPositions",
            flash::avm::HostValue::Boolean(false),
        );
        play.hold_button();
        assert!(!play.is_held(), "the button lets the party follow");
        play.toggle_hold();
        assert_eq!(
            play.hud_host_value("portraits", "Party.HoldPositions"),
            flash::avm::HostValue::Boolean(true),
            "the key shows its hold on the button"
        );
        assert!(play.is_held());
    }

    /// A pointer resting on a portrait's picture makes the portraits movie write the member's id to
    /// `GameModeExplore.GUITargetedPlayer` (pass 230: it never did, because the movie's hit area asks the clip's
    /// `enabled` before it calls the rollover and a movie clip's `enabled` read as undefined, so the press had no member
    /// to select). Skipped without `DAO_PATH`.
    #[test]
    fn hovering_a_portrait_targets_its_member() {
        let Some(mut front) = test_front() else {
            return;
        };
        let steps = parse_script(
            "start arl100ar_redcliffe_village; frames 10; escape; frames 30; play party gen00fl_alistair; frames 30; hover 57,107; frames 5",
        )
        .unwrap();
        drive(&mut front, &steps, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let play = &mut front.world.as_mut().expect("a game is running").play;
        let (party, _) = play.party_and_selection();
        let hovered = play.hud_host_value("portraits", "GameModeExplore.GUITargetedPlayer");
        assert_eq!(
            hovered,
            flash::avm::HostValue::Number(f64::from(party[1].0)),
            "the pointer is on the second portrait"
        );
    }

    /// Space pauses the game and Space again resumes it (pass 224: the key was bound in the options list, as
    /// `TogglePause`, and nothing handled it): while paused the world's clock stands still. Skipped without
    /// `DAO_PATH`.
    #[test]
    fn space_pauses_the_game() {
        let Some(mut front) = test_front() else {
            return;
        };
        let run = |front: &mut Front, script: &str| {
            let steps = parse_script(script).unwrap();
            drive(front, &steps, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
        };
        let press_space = |front: &mut Front| {
            let play = &mut front.world.as_mut().expect("a game is running").play;
            play.key(KeyCode::Space, true);
            play.key(KeyCode::Space, false);
        };
        let now = |front: &mut Front| {
            front
                .world
                .as_mut()
                .expect("a game is running")
                .play
                .world_time()
        };
        run(
            &mut front,
            "start arl100ar_redcliffe_village; frames 10; escape; frames 30",
        );
        let running = now(&mut front);
        run(&mut front, "frames 30");
        assert!(now(&mut front) > running, "the clock runs");

        press_space(&mut front);
        assert!(front.world.as_ref().unwrap().play.user_paused());
        let paused = now(&mut front);
        run(&mut front, "frames 60");
        assert_eq!(now(&mut front), paused, "the clock stands still");

        press_space(&mut front);
        assert!(!front.world.as_ref().unwrap().play.user_paused());
        run(&mut front, "frames 30");
        assert!(now(&mut front) > paused, "the clock runs again");
    }

    /// The world map's trail freezes the old area: while it plays the world's clock stands still (no tick, so no AI,
    /// combat, movement, script timers or heartbeats), and it runs again when the trail is gone. Skipped without
    /// `DAO_PATH`.
    #[test]
    fn the_travel_trail_freezes_the_old_area() {
        let Some(mut front) = test_front() else {
            return;
        };
        let run = |front: &mut Front, script: &str| {
            let steps = parse_script(script).unwrap();
            drive(front, &steps, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
        };
        let now = |front: &mut Front| {
            front
                .world
                .as_mut()
                .expect("a game is running")
                .play
                .world_time()
        };
        let trail = |front: &mut Front, on: bool| {
            front
                .world
                .as_mut()
                .expect("a game is running")
                .play
                .test_trail(on)
        };
        run(
            &mut front,
            "start arl100ar_redcliffe_village; frames 10; escape; frames 30",
        );
        let running = now(&mut front);
        run(&mut front, "frames 30");
        assert!(now(&mut front) > running, "the clock runs before the trail");

        assert!(trail(&mut front, true), "the trail started on the open map");
        let frozen = now(&mut front);
        run(&mut front, "frames 60");
        assert_eq!(now(&mut front), frozen, "the clock stands still");

        assert!(trail(&mut front, false), "the trail was still there");
        run(&mut front, "frames 30");
        assert!(now(&mut front) > frozen, "the clock runs again");
    }

    #[test]
    #[ignore = "needs DAO_PATH, DAO_SAVES with Slot_16, and a graphics adapter"]
    fn loading_a_selected_companion_preserves_her_saved_position() {
        let path = std::path::PathBuf::from(std::env::var_os("DAO_SAVES").unwrap())
            .join("Slot_16/savegame.das");
        let original = dragonage::save_session::restore_from_tree(
            &dragonage::das::parse(&std::fs::read(&path).unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(original.selected_character, Some(7166));
        let mut front = test_front().unwrap();
        front.load_save(&path).unwrap();
        for frames in [0, 5] {
            if frames > 0 {
                let steps = parse_script(&format!("frames {frames}")).unwrap();
                drive(&mut front, &steps, Clock::Simulated, |_, _| unreachable!()).unwrap();
            }
            let (tree, _) = front.world.as_mut().unwrap().play.save_tree().unwrap();
            let bytes = dragonage::das::write(&tree).unwrap();
            let now =
                dragonage::save_session::restore_from_tree(&dragonage::das::parse(&bytes).unwrap())
                    .unwrap();
            assert_eq!(now.hero.position, original.hero.position);
            let selected = |save: &dragonage::save_session::Restore| {
                save.companions
                    .iter()
                    .find(|m| Some(m.id) == save.selected_character)
                    .map(|member| (member.template.clone(), member.position))
            };
            assert!(selected(&original).is_some());
            assert_eq!(selected(&now), selected(&original));
        }
    }

    /// The HUD's movies know the stage's design size, and so their safe zone is a number (pass 224): the tooltips
    /// clamp themselves to the zone, and its x and y were NaN, so a tooltip at the window's edge was never pulled in.
    /// Skipped without `DAO_PATH`.
    #[test]
    fn the_hud_movies_have_a_safe_zone() {
        let Some(mut front) = test_front() else {
            return;
        };
        let steps =
            parse_script("start arl100ar_redcliffe_village; frames 10; escape; frames 30").unwrap();
        drive(&mut front, &steps, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let play = &mut front.world.as_mut().expect("a game is running").play;
        for movie in ["tooltips", "quickbar", "portraits", "minimap"] {
            for edge in ["x", "y"] {
                let value = play.hud_value(movie, &format!("SceneManager.sm_rSafeZone.{edge}"));
                assert!(
                    !value.contains("NaN") && value.contains("Number"),
                    "{movie} safe zone {edge}: {value}"
                );
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH and a graphics adapter"]
    fn buying_back_a_poultice_through_the_denerim_proprietors_dialogue() {
        let mut front = test_front().unwrap();
        let run = |front: &mut Front, script| {
            drive(
                front,
                &parse_script(script).unwrap(),
                Clock::Simulated,
                |_, _| unreachable!(),
            )
            .unwrap();
        };
        run(
            &mut front,
            "start den230ar_wonders_of_thedas default_hm_noble; frames 60",
        );
        for _ in 0..12 {
            if !front.world.as_ref().unwrap().play.cutscene_playing() {
                break;
            }
            run(&mut front, "escape; frames 2");
        }
        run(
            &mut front,
            "play talk den230cr_proprietor; play reply 299578; frames 900",
        );
        let money = |front: &mut Front| {
            let play = &mut front.world.as_mut().unwrap().play;
            assert!(
                play.has_screen("store"),
                "Browse his wares must open the merchant"
            );
            let (root, _) = play.save_tree().unwrap();
            dragonage::save_session::restore_from_tree(&root)
                .unwrap()
                .money
        };
        let gold = money(&mut front);
        // The shipped movie's right-hand list opens with the three single lesser health poultices.
        run(&mut front, "click 660,195; click 660,195; frames 20");
        assert_eq!(money(&mut front), gold + 25);
        // The last category tab on the merchant's pane is Buy Back; the poultice is its first row.
        run(
            &mut front,
            "click 416,146; frames 10; click 205,195; click 205,195; frames 20",
        );
        assert_eq!(money(&mut front), gold);
    }

    #[test]
    #[ignore = "needs DAO_PATH and a graphics adapter"]
    fn manual_and_quick_saves_preserve_the_slot_during_the_intro() {
        let mut front = test_front().unwrap();
        let dir = std::env::temp_dir().join(format!("intro-save-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let previous = std::env::var_os("DAO_SAVES");
        std::env::set_var("DAO_SAVES", &dir);
        let run = |front: &mut Front, text| {
            drive(
                front,
                &parse_script(text).unwrap(),
                Clock::Simulated,
                |_, _| unreachable!(),
            )
            .unwrap();
        };
        run(&mut front, "start arl100ar_redcliffe_village; frames 10");
        assert!(front.world.as_ref().unwrap().play.cutscene_playing());
        let quick = dir.join(dragonage::save_snapshot::QUICK_SAVE);
        std::fs::create_dir(&quick).unwrap();
        let old = quick.join("savegame.das");
        std::fs::write(&old, b"previous quicksave").unwrap();
        run(&mut front, "keypress F5");
        front.save_load_command("SaveLoad.SaveGame", &["1".into()]);
        assert_eq!(std::fs::read(&old).unwrap(), b"previous quicksave");
        assert!(!dir.join("Slot_1").exists());
        // Escape first closes the intro's Bink movie, then skips cutscene markers and any
        // queued conversation. The player can save once exploration actually resumes.
        for _ in 0..12 {
            if front.world.as_ref().unwrap().play.player_saving_enabled() {
                break;
            }
            run(&mut front, "escape; frames 2");
        }
        assert!(front.world.as_ref().unwrap().play.player_saving_enabled());
        run(&mut front, "keypress F5");
        assert!(dragonage::das::parse(&std::fs::read(&old).unwrap()).is_ok());
        front.save_load_command("SaveLoad.SaveGame", &["1".into()]);
        assert!(dir.join("Slot_1/savegame.das").is_file());
        if let Some(previous) = previous {
            std::env::set_var("DAO_SAVES", previous);
        } else {
            std::env::remove_var("DAO_SAVES");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The in-game menu's Load Game loads the save (pass 203: its commands went to a request list nobody read), and the
    /// save list shows one row selected, not every row (the rows' `stop()` ran after the frame had moved them on).
    /// A save of the Redcliffe village is made, the game moves to the Wonders of Thedas, and Escape > Load Game > the row > Load
    /// Game brings the village back. Skipped without `DAO_PATH`.
    #[test]
    fn the_in_game_menu_loads_a_save() {
        let Some(mut front) = test_front() else {
            return;
        };
        let saves = std::env::temp_dir().join(format!("origins_engine-load-test-{}", std::process::id()));
        std::fs::create_dir_all(&saves).unwrap();
        std::env::set_var("DAO_SAVES", &saves);
        let run = |front: &mut Front, script: &str| {
            let steps = parse_script(script).unwrap();
            drive(front, &steps, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
        };
        run(
            &mut front,
            "start arl100ar_redcliffe_village; frames 10; escape; frames 10; save 1; frames 5",
        );
        front
            .world
            .as_mut()
            .expect("a game is running")
            .play
            .transition_to("den230ar_wonders_of_thedas", "");
        run(&mut front, "frames 30");
        let area = |front: &mut Front| {
            front
                .world
                .as_mut()
                .expect("a game is running")
                .play
                .status("")
        };
        assert!(area(&mut front).contains("area den230ar_wonders_of_thedas "));
        let open = |front: &Front, movie: &str| {
            front
                .world
                .as_ref()
                .expect("a game is running")
                .play
                .has_screen(movie)
        };
        // Escape opens the menu (the first Escape may end the area's entry cutscene instead), its Load Game opens
        // the save screen
        for _ in 0..3 {
            if !open(&front, "mainmenu") {
                run(&mut front, "escape; frames 30");
            }
        }
        assert!(open(&front, "mainmenu"), "the in-game menu is open");
        run(&mut front, &format!("{}; wait 2", tap(513, 344)));
        assert!(open(&front, "saveload"), "the save screen is open");
        run(
            &mut front,
            &format!("{}; {}; wait 5", tap(435, 102), tap(733, 646)),
        );
        let status = area(&mut front);
        let _ = std::fs::remove_dir_all(&saves);
        assert!(
            status.contains("area arl100ar_redcliffe_village "),
            "the save is loaded: {status}"
        );
    }

    /// The offscreen picture of the front end as the window draws it now.
    fn render(front: &mut Front) -> image::RgbaImage {
        let size = front.size;
        let target = gui::offscreen_target(&front.gpu, size);
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        front.draw(&view);
        gui::read_back(&front.gpu, &target, size).expect("reading the picture back")
    }

    /// The share of the book's interior whose colors follow the camera. The
    /// viewport margins show the live world around the parchment.
    fn changed(a: &image::RgbaImage, b: &image::RgbaImage) -> f64 {
        let (width, height) = a.dimensions();
        let interior = (width / 8, height / 8, 3 * width / 4, 3 * height / 4);
        let (x, y, w, h) = interior;
        let a = image::imageops::crop_imm(a, x, y, w, h).to_image();
        let b = image::imageops::crop_imm(b, x, y, w, h).to_image();
        let differing = a
            .pixels()
            .zip(b.pixels())
            .filter(|(p, q)| p.0.iter().zip(q.0.iter()).any(|(x, y)| x.abs_diff(*y) > 8))
            .count();
        differing as f64 / (a.width() * a.height()) as f64
    }

    #[test]
    fn the_panel_fade_runs_over_a_quarter_second() {
        let up = panel_fade_step(0.0, true, 0.1);
        assert!((up - 0.4).abs() < 1e-6);
        assert_eq!(panel_fade_step(up, true, 1.0), 1.0);
        assert_eq!(panel_fade_step(0.2, false, 0.1), 0.0);
        assert_eq!(panel_fade_step(1.0, false, 0.125), 0.5);
    }

    /// The full-screen screens of the game (the inventory, the character record, the journal, the area map) are pages
    /// of a book: their art is multiplied over the parchment of `bookback.gfx`, and without it (pass 215) the art showed
    /// as a faint shade over the 3D world, which shone through the lists and panels. With the book under them the
    /// picture no longer depends on the world: it is the same whichever way the camera looks. The book goes with its
    /// last page. Since pass 770 the world shows, blurred and desaturated (`da_blurdesaturate`), round the book's rim
    /// so the comparison samples the interior of the open book.
    /// Skipped without `DAO_PATH`.
    #[test]
    fn the_game_screens_are_drawn_over_the_book_not_the_world() {
        let Some(mut front) = test_front() else {
            return;
        };
        let start =
            parse_script("start arl100ar_redcliffe_village; frames 10; escape; frames 10").unwrap();
        drive(&mut front, &start, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let open = |front: &Front, movie: &str| {
            front
                .world
                .as_ref()
                .expect("a game is running")
                .play
                .has_screen(movie)
        };
        for (key, movie) in [
            ("I", "inventory"),
            ("C", "characterrecord"),
            ("J", "journal"),
            ("M", "map"),
        ] {
            let script = parse_script(&format!("play key {key}:2; frames 90")).unwrap();
            drive(&mut front, &script, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
            assert!(open(&front, movie), "{movie} is open");
            let before = render(&mut front);
            // The camera looks the other way: only a screen that lets the world show changes
            front.world.as_mut().expect("a game is running").camera.yaw += 2.5;
            let after = render(&mut front);
            let share = changed(&before, &after);
            assert!(
                share < 0.10,
                "{movie}: {:.1}% of the picture follows the world",
                share * 100.0
            );
            assert!(open(&front, "bookback"), "the book is under {movie}");
            let close = parse_script("escape; frames 30").unwrap();
            drive(&mut front, &close, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
            assert!(!open(&front, movie), "{movie} is closed");
            assert!(!open(&front, "bookback"), "the book goes with {movie}");
        }
    }

    /// K opens the Skills page and P the Spells and Talents page of the abilities book (pass 230: the keys were bound in
    /// the options and nothing handled them): the screen is open over the book, shows a list of abilities (the
    /// class's talents or spells, the skills), and Escape closes it. Skipped without `DAO_PATH`.
    #[test]
    fn k_and_p_open_the_abilities_book() {
        let Some(mut front) = test_front() else {
            return;
        };
        let start =
            parse_script("start arl100ar_redcliffe_village; frames 10; escape; frames 10").unwrap();
        drive(&mut front, &start, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        for key in ["K", "P"] {
            let script = parse_script(&format!("play key {key}:2; frames 90")).unwrap();
            drive(&mut front, &script, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
            let play = &front.world.as_ref().expect("a game is running").play;
            assert!(play.has_screen("abilities"), "{key} opens the abilities");
            assert!(play.has_screen("bookback"), "{key}: the book is under it");
            let texts = play.screen_texts();
            eprintln!("{key}: {texts:?}");
            // The header ("Skills" or "Talents"/"Spells") and at least one ability's name are drawn
            assert!(
                texts.len() >= 3,
                "{key}: the book shows its lists: {texts:?}"
            );
            let close = parse_script("escape; frames 30").unwrap();
            drive(&mut front, &close, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
            let play = &front.world.as_ref().expect("a game is running").play;
            assert!(!play.has_screen("abilities"), "{key}: Escape closes it");
        }
    }

    /// A click on a button of the navbar (the row across the top, `navbar.gfx`) opens the screen it names (pass 368:
    /// the bar showed, its press reached the button, and `GUI.ToggleFullScreenGUI` was only logged: the HUD's own
    /// screen stack was never read, so nothing opened). The points are the buttons' centres in the 1024x768 window:
    /// character record, spells and talents, skills, inventory, journal, area map, tactics and the in-game menu.
    /// Escape closes each. Skipped without `DAO_PATH`.
    #[test]
    fn a_click_on_a_navbar_button_opens_its_screen() {
        let Some(mut front) = test_front() else {
            return;
        };
        let start =
            parse_script("start arl100ar_redcliffe_village; frames 10; escape; frames 30").unwrap();
        drive(&mut front, &start, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        for (x, movie) in [
            (349, "characterrecord"),
            (385, "abilities"),
            (430, "abilities"),
            (467, "inventory"),
            (505, "journal"),
            (541, "map"),
            (580, "tactics"),
            (660, "mainmenu"),
        ] {
            let click = parse_script(&format!("click {x},16; frames 90")).unwrap();
            drive(&mut front, &click, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
            let play = &front.world.as_ref().expect("a game is running").play;
            assert!(play.has_screen(movie), "a click at x {x} opens {movie}");
            let close = parse_script("escape; frames 30").unwrap();
            drive(&mut front, &close, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
            let play = &front.world.as_ref().expect("a game is running").play;
            assert!(!play.has_screen(movie), "Escape closes {movie}");
        }
    }

    /// The bar stays over a book screen, and its button toggles (`ToggleFullScreenGUIMessage`): a second click on the
    /// button of the screen on display closes it, a click on the button of the other page of the abilities screen shows
    /// that page and keeps the screen, and a click on another screen's button swaps the screens. Skipped without
    /// `DAO_PATH`.
    #[test]
    fn the_navbar_toggles_the_screen_on_display() {
        let Some(mut front) = test_front() else {
            return;
        };
        let start =
            parse_script("start arl100ar_redcliffe_village; frames 10; escape; frames 30").unwrap();
        drive(&mut front, &start, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let run = |front: &mut Front, script: &str| {
            let steps = parse_script(script).unwrap();
            drive(front, &steps, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
        };
        let shows = |front: &Front, movie: &str| {
            front
                .world
                .as_ref()
                .expect("a game is running")
                .play
                .has_screen(movie)
        };
        for (x, movie) in [
            (349, "characterrecord"),
            (467, "inventory"),
            (505, "journal"),
            (541, "map"),
            (580, "tactics"),
        ] {
            run(&mut front, &format!("click {x},16; frames 90"));
            assert!(shows(&front, movie), "{movie} opens");
            run(&mut front, &format!("click {x},16; frames 60"));
            assert!(!shows(&front, movie), "a second click closes {movie}");
        }
        // Spells and talents, then skills (the other page, the screen stays), then skills again (closes)
        run(&mut front, "click 385,16; frames 90");
        assert!(shows(&front, "abilities"));
        run(&mut front, "click 430,16; frames 60");
        assert!(
            shows(&front, "abilities"),
            "the other page keeps the screen"
        );
        run(&mut front, "click 430,16; frames 60");
        assert!(!shows(&front, "abilities"), "the page's own button closes");
        // The inventory, then the journal: the screens swap
        run(
            &mut front,
            "click 467,16; frames 90; click 505,16; frames 90",
        );
        assert!(shows(&front, "journal") && !shows(&front, "inventory"));
        run(&mut front, "click 505,16; frames 60");
        assert!(!shows(&front, "journal"));
    }

    /// The book keys act as the bar's buttons while a book is on display (pass 371; they used to pass to the book, so
    /// I, J, K, P, C and M neither closed nor switched it): the key of the screen on display closes it, another book's
    /// key switches to it, and K and P switch the abilities page of the other key. Skipped without `DAO_PATH`.
    #[test]
    fn the_book_keys_toggle_the_book_on_display_as_the_bar_does() {
        let Some(mut front) = test_front() else {
            return;
        };
        let start =
            parse_script("start arl100ar_redcliffe_village; frames 10; escape; frames 30").unwrap();
        drive(&mut front, &start, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let run = |front: &mut Front, script: &str| {
            let steps = parse_script(script).unwrap();
            drive(front, &steps, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
        };
        let shows = |front: &Front, movie: &str| {
            front
                .world
                .as_ref()
                .expect("a game is running")
                .play
                .has_screen(movie)
        };
        // I opens the inventory, and I again closes it
        run(&mut front, "play key I:2; frames 90");
        assert!(shows(&front, "inventory"), "I opens the inventory");
        run(&mut front, "play key I:2; frames 60");
        assert!(!shows(&front, "inventory"), "I closes the inventory");
        // J opens the journal; I then switches to the inventory
        run(&mut front, "play key J:2; frames 90");
        assert!(shows(&front, "journal"), "J opens the journal");
        run(&mut front, "play key I:2; frames 90");
        assert!(
            shows(&front, "inventory") && !shows(&front, "journal"),
            "I switches from the journal"
        );
        // K switches the inventory to the skills page; K again closes it
        run(&mut front, "play key K:2; frames 90");
        assert!(
            shows(&front, "abilities") && !shows(&front, "inventory"),
            "K switches to the skills"
        );
        run(&mut front, "play key K:2; frames 60");
        assert!(!shows(&front, "abilities"), "K closes the skills");
        // P opens the talents; K then shows the other page and keeps the screen
        run(&mut front, "play key P:2; frames 90");
        assert!(shows(&front, "abilities"), "P opens the talents");
        run(&mut front, "play key K:2; frames 60");
        assert!(
            shows(&front, "abilities"),
            "K switches the page and keeps the screen"
        );
        // C switches to the character record, M to the map, and M again closes the map
        run(&mut front, "play key C:2; frames 90");
        assert!(
            shows(&front, "characterrecord") && !shows(&front, "abilities"),
            "C switches to the character record"
        );
        run(&mut front, "play key M:2; frames 90");
        assert!(
            shows(&front, "map") && !shows(&front, "characterrecord"),
            "M switches to the map"
        );
        run(&mut front, "play key M:2; frames 60");
        assert!(!shows(&front, "map"), "M closes the map");
    }

    /// The navbar's party button (pass 371): greyed while the picker status is 0 (no use; a click does nothing), and
    /// once a script sets the status to use (2) a click opens the party picker. Skipped without `DAO_PATH`.
    #[test]
    fn the_party_button_opens_the_picker_when_the_status_allows_it() {
        let Some(mut front) = test_front() else {
            return;
        };
        let start =
            parse_script("start arl100ar_redcliffe_village; frames 10; escape; frames 30").unwrap();
        drive(&mut front, &start, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let run = |front: &mut Front, script: &str| {
            let steps = parse_script(script).unwrap();
            drive(front, &steps, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
        };
        let shows = |front: &Front, movie: &str| {
            front
                .world
                .as_ref()
                .expect("a game is running")
                .play
                .has_screen(movie)
        };
        // The start's scripts leave the status at 2, so the test sets 0 (no use) before the first click
        run(
            &mut front,
            "play pickerstatus 0; frames 60; click 620,16; frames 90",
        );
        assert!(!shows(&front, "partypicker"), "greyed at status 0");
        run(&mut front, "play pickerstatus 2; frames 60");
        run(&mut front, "click 620,16; frames 90");
        assert!(shows(&front, "partypicker"), "status 2 opens the picker");
        run(&mut front, "escape; frames 30");
        assert!(!shows(&front, "partypicker"), "Escape closes the picker");
    }

    /// The mouse wheel goes to the GUI screen open over the world, not to the camera (pass 371: the wheel zoomed the
    /// camera with the inventory open, so its list did not scroll). The camera keeps its distance while the inventory is
    /// on display, and zooms once it is closed. Skipped without `DAO_PATH`.
    #[test]
    fn the_wheel_scrolls_the_screen_on_display_not_the_camera() {
        let Some(mut front) = test_front() else {
            return;
        };
        let start =
            parse_script("start arl100ar_redcliffe_village; frames 10; escape; frames 30").unwrap();
        drive(&mut front, &start, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let run = |front: &mut Front, script: &str| {
            let steps = parse_script(script).unwrap();
            drive(front, &steps, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
        };
        let distance = |front: &Front| {
            front
                .world
                .as_ref()
                .expect("a game is running")
                .play
                .camera_distance()
        };
        let before = distance(&front);
        run(
            &mut front,
            "play key I:2; frames 90; move 700,400; frames 5; wheel -4; frames 30",
        );
        assert!(
            front
                .world
                .as_ref()
                .expect("a game is running")
                .play
                .has_screen("inventory"),
            "the inventory is open"
        );
        assert_eq!(
            distance(&front),
            before,
            "the wheel scrolls the list, not the camera"
        );
        run(&mut front, "play key I:2; frames 60; wheel -4; frames 30");
        assert_ne!(
            distance(&front),
            before,
            "with no screen open the wheel zooms"
        );
        run(&mut front, "wheel -200; frames 1");
        assert_eq!(
            distance(&front),
            20.0,
            "the exploration orbit's far endpoint"
        );
        run(&mut front, "wheel 200; frames 1");
        assert_eq!(
            distance(&front),
            3.0,
            "the exploration orbit's close endpoint"
        );
    }

    /// The window changes area in session: the hero and the scene move to the new area, the old
    /// area's exit and the new area's enter run, and no script errors. Skipped without `DAO_PATH`.
    #[test]
    fn the_window_changes_area_in_session() {
        let Some(mut front) = test_front() else {
            return;
        };
        // Escape ends the start's intro cutscene, so the transitions run with the hero in control.
        let start =
            parse_script("start arl100ar_redcliffe_village; frames 10; escape; frames 10").unwrap();
        drive(&mut front, &start, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        for target in ["lot100ar_lothering", "arl100ar_redcliffe_village"] {
            let play = &mut front.world.as_mut().expect("a game is running").play;
            play.transition_to(target, "");
            let frames = parse_script("frames 30").unwrap();
            drive(&mut front, &frames, Clock::Simulated, |_, _| {
                panic!("the test takes no screenshots")
            })
            .unwrap();
            let status = front
                .world
                .as_mut()
                .expect("a game is running")
                .play
                .status("");
            eprintln!("{status}");
            assert!(status.contains(&format!("area {target} ")), "{status}");
            assert!(
                status.contains("hud true"),
                "the HUD follows the area: {status}"
            );
            assert!(status.contains("errors 0"), "no script errors: {status}");
        }
    }

    /// A new game's module start plays the intro cutscene (`game_intro.cut`, loaded by
    /// `sp_module_start`'s LoadCutscene), the hero keeps its waypoint during it, and Escape hands
    /// control to the hero and runs the cutscene's end script. The default difficulty is Normal.
    /// Skipped without `DAO_PATH`.
    #[test]
    fn the_intro_cutscene_plays_and_hands_over() {
        let Some(mut front) = test_front() else {
            return;
        };
        let steps = parse_script(
            "start bhn100ar_castle_cousland default_hm_noble; frames 60; escape; frames 60",
        )
        .unwrap();
        drive(&mut front, &steps, Clock::Simulated, |_, _| {
            panic!("the test takes no screenshots")
        })
        .unwrap();
        let play = &mut front.world.as_mut().expect("a game is running").play;
        let status = play.status("bhn100cr_father");
        // The global intro hands off to the Human Noble opening conversation,
        // which starts its own authored cutscene after the end script.
        assert_eq!(play.current_cutscene().map(|cut| cut.name.as_str()), Some("bhn100cs_intro"));
        assert!(status.contains("dialogue true"), "{status}");
        assert!(status.contains("hero -39.9,-3.6"), "{status}");
        assert!(status.contains("difficulty 1"), "{status}");
        assert!(
            status.contains("gen00pt_generic_actions"),
            "the end script set its plot flag: {status}"
        );
    }
}
