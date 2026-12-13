//! Runs a Dragon Age: Origins area: the campaign's module and area scripts run in a world, and
//! the area is rendered, either in a window with a fly camera or offscreen to a PNG.
//!
//! `origins-engine <game dir | DAO_PATH> [--campaign N] [--area resref] [--screenshot out.png] [--frames N]`
//!
//! `origins-engine --game da2 <dir | DA2_PATH>` indexes a Dragon Age II install and prints its summary
//! (see `dragonage::da2::install`). The area and window modes are Dragon Age: Origins only.

mod ambient_play;
mod anim_events;
mod area_scene;
mod audio;
mod bowstring;
mod combat_anim;
mod conversation_camera;
mod creature_model;
mod cursor;
mod cutscene_play;
mod face;
mod frontend;
mod ground;
mod gui_manager;
mod hud;
mod keymap;
mod minimap_feed;
mod music;
mod newgame;
mod options_file;
mod play;
mod portrait;
mod rig_audit;
mod screen_shake;
mod screens;
mod stats_overlay;
mod sweep;
#[cfg(test)]
mod talk_sweep;
mod vfx_play;
mod video;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use audio::{AppAudio, BusGains};
use aurora::dao::index_dao_with_names;
use dragonage::area::{load_area, load_environment, Area};
use dragonage::campaign::Campaign;
use dragonage::campaigns::Campaigns;
use dragonage::da2::GameVariant;
use dragonage::world::World;
use glam::{Mat4, Vec3};
use play::Play;
use video::Playlist;
use viewer::camera::Camera;
use viewer::gpu::{self, Renderer};
use viewer::scene::{bounds_of, Aabb, Scene};
use viewer::window::{self, FrameTime, Host, Live};
use winit::event::WindowEvent;

const USAGE: &str = "OpenDAO
usage: origins-engine <game dir | DAO_PATH> [options]
  --game dao|da2      the game (default dao). da2: summarise a Dragon Age II install (DA2_PATH)
  --campaign N       campaign to play: its index in the playable list, or its UID (default: Single Player)
  --area resref       area to show (default: the campaign's entry area; an ARL with no ARE shows its rooms)
  --video NAME        play the Bink movie NAME in a window (offscreen with --screenshot, PNG of --frames N)
  --skip-videos       log the movies (intro, --video) instead of playing them
  --config FILE       key = value file for the volume_* gains (default: 1 for all)
  --play              play the hero of the area: click to walk or use, W/A/S/D steer, right drag
                      turns the camera, the wheel zooms (offscreen with --screenshot)
  --script-input S    with --play: scripted input, e.g. \"wait 30;click 512,380;key W:30\"; talk RESREF
                      starts a conversation, then click or key 1-9 answers it; continue presses
                      Select on a line with no replies
  --fly               the window's game uses a free fly camera (WASD/QE, drag) instead of the hero (F10 toggles)
  --no-hud            no HUD over the played game (H toggles it in the game)
  --play-cutscene RES with --play: start the cutscene RES (a .cut) when the area is entered
  --screenshot FILE   render offscreen to a PNG instead of opening a window
  --frames N          offscreen: frames to run before the PNG is written (default 1)
  --profile           offscreen: print the wall-clock time of each phase of the frames
  --size WxH          offscreen image size (default 1024x768)
  --yaw DEG           offscreen camera heading (default: 35)
  --pitch DEG         offscreen camera elevation (default: 20)
  --dist MULT         offscreen camera distance multiplier on the framing (default: 1)
  --focus x,y,z       offscreen: look at this point (metres), instead of the area's instances
  --focus-tag TAG     offscreen: look at the creature, placeable or waypoint with this tag (--near)
  --face-set N=V,...  offscreen: add node values to the face (jawOpen=1,smileLeft=0.5), to see one pose
  --face STRREF       offscreen: the creature of --focus-tag speaks the voice line STRREF (its FaceFX
                      animation, `<STRREF>_m.fxe`); --face-at SECONDS freezes the line at that time
  --focus-start       offscreen: look at the waypoint named by the area's start point
  --extent METERS     offscreen: size of the view. Perspective: the sphere of this diameter fits the
                      view around the focus (default 40 m at a point). Top-down: the visible
                      height (default: fits the instances of the area, see --focus)
  --topdown           offscreen: orthographic view looking straight down (X right, Y up)
  --gui NAME          render the GFX movie NAME headless (with --screenshot, --frames, --click x,y)
  --menu-script S     headless: drive the start menu through S, the window's input, e.g.
                      'frames 300; click 957,571; frames 60; report; screenshot a.png'
                      (steps: frames N, click x,y, move x,y, press, release, wait SECS,
                      escape, report, screenshot FILE, quit). Frames are fixed at 17 ms.
  --window-script S   headless: the same steps as --menu-script, with the window's events
                      (press and release on separate frames) and frames on the wall clock, e.g.
                      'move 957,571; wait 0.5; press; wait 0.05; release; wait 2; report'
                      (with --load, the steps run in the window instead). x,y are device
                      pixels of the window's content (Retina: twice the screen points)
  --load SLOT         the window opens into this save (Slot_5 or Slot5, under DAO_SAVES) and runs
                      --window-script in it, with the window's events and frames, e.g.
                      --load Slot_5 --skip-videos --window-script @walk.txt
  --click x,y         --gui: a mouse press at this window pixel, after the frames (repeatable)
  --hover x,y         --gui: a mouse move to this window pixel, before the clicks (repeatable)
  --sweep             render every area of the campaign headlessly and write a report
  --out DIR           sweep: report directory (default: sweep-out)
  --jobs N            sweep: areas loaded at once (default: 4)
  --only resref,...   sweep: only these areas
  --timeout SECS      sweep: time allowed per area (default: 120)
  (sweep: --size is the image size, default 320x240; --frames is always 2)";

/// Frame rate of the offscreen run, which sets the time each frame advances the world by.
const OFFSCREEN_FPS: f32 = 30.0;

#[derive(Debug, Default)]
struct Options {
    game: Option<PathBuf>,
    variant: GameVariant,
    campaign: Option<String>,
    area: Option<String>,
    screenshot: Option<PathBuf>,
    frames: Option<u32>,
    size: Option<(u32, u32)>,
    yaw: Option<f32>,
    pitch: Option<f32>,
    dist: Option<f32>,
    /// Offscreen: look at this point, instead of the default region of the area.
    focus: Option<Vec3>,
    /// Offscreen: look at the creature, placeable or waypoint with this tag.
    focus_tag: Option<String>,
    /// Offscreen: the `--focus-tag` creature speaks this voice line (its FaceFX animation).
    face: Option<u32>,
    /// Offscreen: the second of the line to show; the line plays from the first frame if not given.
    face_at: Option<f32>,
    /// Offscreen: node values added to the line's curves, `name=value`, for checking one pose.
    face_set: Vec<(String, f32)>,
    /// Offscreen: look at the waypoint named by the area's start point.
    focus_start: bool,
    /// Offscreen: the size of the view, in metres (see the usage text).
    extent: Option<f32>,
    /// Offscreen: look straight down, orthographically.
    topdown: bool,
    /// A GFX movie to render headless (see `frontend::run_gui`).
    gui: Option<String>,
    /// A scripted run of the front end, headless, on a simulated clock (see `frontend::run_script`).
    menu_script: Option<String>,
    /// A scripted run of the front end, headless, with the window's events on the real clock.
    window_script: Option<String>,
    /// The window opens into this save (`Slot_N`, see [`slot_name`]), and runs `window_script` in it.
    load: Option<String>,
    clicks: Vec<(f64, f64)>,
    hovers: Vec<(f64, f64)>,
    sweep: bool,
    out: Option<PathBuf>,
    jobs: Option<usize>,
    only: Vec<String>,
    timeout: Option<u64>,
    video: Option<String>,
    skip_videos: bool,
    config: Option<PathBuf>,
    play: bool,
    /// Debug: the window's game has a free fly camera instead of the follow camera.
    fly: bool,
    /// No HUD in the played game (it is on by default).
    no_hud: bool,
    script_input: Option<String>,
    play_cutscene: Option<String>,
    profile: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn parse_args() -> Result<Options> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    parse_args_from(&args)
}

fn parse_args_from(args: &[String]) -> Result<Options> {
    let mut opts = Options::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = || {
            iter.next()
                .cloned()
                .ok_or_else(|| anyhow!("{arg} needs a value\n{USAGE}"))
        };
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "--game" => {
                opts.variant = match value()?.as_str() {
                    "dao" => GameVariant::Origins,
                    "da2" => GameVariant::Dragon2,
                    other => bail!("--game wants dao or da2, got {other:?}\n{USAGE}"),
                }
            }
            "--campaign" => opts.campaign = Some(value()?),
            "--area" => opts.area = Some(value()?),
            "--screenshot" => opts.screenshot = Some(PathBuf::from(value()?)),
            "--frames" => {
                let n: u32 = value()?.parse().context("--frames wants a count")?;
                if n == 0 {
                    bail!("--frames must be at least 1");
                }
                opts.frames = Some(n);
            }
            "--size" => opts.size = Some(parse_size(&value()?)?),
            "--yaw" => opts.yaw = Some(value()?.parse().context("--yaw wants degrees")?),
            "--pitch" => opts.pitch = Some(value()?.parse().context("--pitch wants degrees")?),
            "--dist" => opts.dist = Some(value()?.parse().context("--dist wants a number")?),
            "--focus" => opts.focus = Some(parse_point(&value()?)?),
            "--focus-tag" | "--near" => opts.focus_tag = Some(value()?),
            "--face" => {
                opts.face = Some(
                    value()?
                        .parse()
                        .context("--face wants a talk string reference")?,
                )
            }
            "--face-set" => {
                for pair in value()?.split(',') {
                    let (name, v) = pair
                        .split_once('=')
                        .with_context(|| format!("--face-set wants name=value, got {pair:?}"))?;
                    opts.face_set.push((
                        name.to_string(),
                        v.parse().context("--face-set wants a number")?,
                    ));
                }
            }
            "--face-at" => {
                opts.face_at = Some(value()?.parse().context("--face-at wants seconds")?)
            }
            "--focus-start" => opts.focus_start = true,
            "--extent" => {
                let metres: f32 = value()?.parse().context("--extent wants metres")?;
                if metres <= 0.0 {
                    bail!("--extent must be positive");
                }
                opts.extent = Some(metres);
            }
            "--topdown" => opts.topdown = true,
            "--gui" => opts.gui = Some(value()?),
            "--menu-script" => opts.menu_script = Some(script_text(&value()?)?),
            "--window-script" => opts.window_script = Some(script_text(&value()?)?),
            "--load" => opts.load = Some(slot_name(&value()?)),
            "--click" => opts.clicks.push(parse_click(&value()?)?),
            "--hover" => opts.hovers.push(parse_click(&value()?)?),
            "--sweep" => opts.sweep = true,
            "--out" => opts.out = Some(PathBuf::from(value()?)),
            "--jobs" => {
                let n: usize = value()?.parse().context("--jobs wants a count")?;
                if n == 0 {
                    bail!("--jobs must be at least 1");
                }
                opts.jobs = Some(n);
            }
            "--only" => opts.only = value()?.split(',').map(str::to_owned).collect(),
            "--timeout" => {
                opts.timeout = Some(value()?.parse().context("--timeout wants seconds")?)
            }
            "--video" => opts.video = Some(value()?),
            "--skip-videos" => opts.skip_videos = true,
            "--config" => opts.config = Some(PathBuf::from(value()?)),
            "--play" => opts.play = true,
            "--fly" => opts.fly = true,
            "--no-hud" => opts.no_hud = true,
            "--profile" => opts.profile = true,
            "--script-input" => opts.script_input = Some(value()?),
            "--play-cutscene" => opts.play_cutscene = Some(value()?),
            flag if flag.starts_with("--") => bail!("unknown option {flag}\n{USAGE}"),
            game => {
                if opts.game.replace(PathBuf::from(game)).is_some() {
                    bail!("give one game directory\n{USAGE}");
                }
            }
        }
    }
    if opts.load.is_some() && opts.screenshot.is_some() {
        bail!("--load opens the window, so it does not take --screenshot\n{USAGE}");
    }
    Ok(opts)
}

/// The save a `--load` names, as its folder under `DAO_SAVES`: `SlotN` and `Slot_N` are `Slot_N`, and a `.das`
/// path is as it is.
fn slot_name(text: &str) -> String {
    match text.strip_prefix("Slot").map(|n| n.trim_start_matches('_')) {
        Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => format!("Slot_{n}"),
        _ => text.to_string(),
    }
}

/// The script the window runs: `load SLOT` for `--load`, then the `--window-script` steps.
fn window_script(opts: &Options) -> String {
    let load = opts.load.as_ref().map(|slot| format!("load {slot}"));
    [load, opts.window_script.clone()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; ")
}

/// A script argument: its text, or with `@PATH` the file's text, where each line is a step (the lines are joined
/// with `;`, so a long script can live in a file). Other text is returned as it is.
fn script_text(arg: &str) -> Result<String> {
    match arg.strip_prefix('@') {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading the script file {path}"))?;
            Ok(text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .collect::<Vec<_>>()
                .join("; "))
        }
        None => Ok(arg.to_string()),
    }
}

fn parse_point(text: &str) -> Result<Vec3> {
    let parts: Vec<f32> = text
        .split(',')
        .map(|part| part.trim().parse::<f32>())
        .collect::<std::result::Result<_, _>>()
        .with_context(|| format!("--focus wants x,y,z, got {text:?}"))?;
    match parts.as_slice() {
        [x, y, z] => Ok(Vec3::new(*x, *y, *z)),
        _ => bail!("--focus wants x,y,z, got {text:?}"),
    }
}

/// A `--click` position: `x,y` window pixels.
fn parse_click(text: &str) -> Result<(f64, f64)> {
    let (x, y) = text
        .split_once(',')
        .ok_or_else(|| anyhow!("--click wants x,y, got {text:?}"))?;
    let x: f64 = x
        .trim()
        .parse()
        .with_context(|| format!("bad x in {text:?}"))?;
    let y: f64 = y
        .trim()
        .parse()
        .with_context(|| format!("bad y in {text:?}"))?;
    Ok((x, y))
}

fn parse_size(text: &str) -> Result<(u32, u32)> {
    let (w, h) = text
        .split_once('x')
        .ok_or_else(|| anyhow!("--size wants WxH, got {text:?}"))?;
    let w: u32 = w
        .parse()
        .with_context(|| format!("bad width in {text:?}"))?;
    let h: u32 = h
        .parse()
        .with_context(|| format!("bad height in {text:?}"))?;
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        bail!("--size {text:?} is out of range");
    }
    Ok((w, h))
}

fn run() -> Result<()> {
    let opts = parse_args()?;
    if opts.sweep && (opts.screenshot.is_some() || opts.focus_tag.is_some() || opts.area.is_some())
    {
        bail!("--sweep cannot be combined with --screenshot, --focus-tag or --area");
    }
    let focus_options = [
        opts.focus.is_some(),
        opts.focus_tag.is_some(),
        opts.focus_start,
    ];
    if focus_options.iter().filter(|&&given| given).count() > 1 {
        bail!("give at most one of --focus, --focus-tag and --focus-start\n{USAGE}");
    }
    let game = match &opts.game {
        Some(dir) => dir.clone(),
        None => {
            let name = match opts.variant {
                GameVariant::Origins => "DAO_PATH",
                GameVariant::Dragon2 => "DA2_PATH",
            };
            std::env::var_os(name)
                .map(PathBuf::from)
                .ok_or_else(|| anyhow!("no game directory given and {name} is not set\n{USAGE}"))?
        }
    };

    if opts.variant == GameVariant::Dragon2 {
        let window_or_area =
            opts.area.is_some() || opts.screenshot.is_some() || opts.video.is_some();
        if opts.sweep || opts.gui.is_some() || opts.play || window_or_area {
            bail!("--game da2 only summarises the install for now; drop the area, sweep, video, screenshot and GUI options");
        }
        let summary = dragonage::da2::install::summary(&game)
            .with_context(|| format!("reading {}", game.display()))?;
        print!("{summary}");
        return Ok(());
    }

    let campaigns = Campaigns::discover(&game);
    let resource_only = opts.campaign.is_none() && (opts.video.is_some() || opts.gui.is_some());
    let (rm, names) = if resource_only {
        index_dao_with_names(&game)
    } else {
        campaigns.mount(&game, pick_campaign(&campaigns, opts.campaign.as_deref())?)
    }
    .with_context(|| format!("indexing {}", game.display()))?;
    let rm = Arc::new(rm);
    // The Options screen's settings go to the config file in use (see `options_file`)
    options_file::set_file(opts.config.as_deref());
    options_file::apply_render_options();
    let gains = match &opts.config {
        Some(path) => BusGains::from_file(path)?,
        None => BusGains::default(),
    };
    let sound_names = Arc::new(names.clone());
    video::skip_by_default(opts.skip_videos);
    if let Some(name) = &opts.video {
        if opts.skip_videos {
            println!("video skipped: {name}");
            return Ok(());
        }
        return match &opts.screenshot {
            Some(out) => video::capture(&rm, name, opts.frames.unwrap_or(1), out),
            None => video::play_window(rm.clone(), sound_names, gains, name),
        };
    }
    if let Some(movie) = &opts.gui {
        return frontend::run_gui(&rm, &names, &opts, movie);
    }
    if !campaigns.failures.is_empty() {
        // Add-ins that need authorization or a manifest are not supported; they are not needed here.
        println!(
            "{} campaign files skipped (add-ins that cannot be read)",
            campaigns.failures.len()
        );
    }
    // The frame log (ORIGINS_FRAME_LOG) prints the world's phases with the viewer's, so they are timed then too
    if opts.profile || viewer::profile::logging() {
        viewer::profile::enable();
        dragonage::profile::enable();
    }
    let campaign = pick_campaign(&campaigns, opts.campaign.as_deref())?;
    if let Some(script) = &opts.menu_script {
        return frontend::run_script(
            &rm,
            &names,
            campaign,
            &campaigns.playable,
            &opts,
            script,
            frontend::Clock::Simulated,
        );
    }
    if let (Some(script), None) = (&opts.window_script, &opts.load) {
        return frontend::run_script(
            &rm,
            &names,
            campaign,
            &campaigns.playable,
            &opts,
            script,
            frontend::Clock::Real,
        );
    }
    // No area and no picture: the front end, with the start menu
    if opts.load.is_some()
        || (opts.area.is_none()
            && opts.focus_tag.is_none()
            && opts.screenshot.is_none()
            && !opts.sweep
            && !opts.play)
    {
        let audio = AppAudio::open(rm.clone(), sound_names, gains);
        let intro = Playlist::new(rm.clone(), &video::INTRO, audio.output_commands())
            .skipping(opts.skip_videos || options_file::intro_movies_disabled());
        return frontend::run_menu(
            rm,
            names,
            campaign.clone(),
            campaigns.playable.clone(),
            audio,
            intro,
            opts.fly,
            &window_script(&opts),
        );
    }
    if opts.sweep {
        let options = sweep::Options {
            out: opts
                .out
                .clone()
                .unwrap_or_else(|| PathBuf::from("sweep-out")),
            jobs: opts.jobs.unwrap_or(4),
            size: opts.size.unwrap_or((320, 240)),
            timeout: Duration::from_secs(opts.timeout.unwrap_or(120)),
            only: opts.only.clone(),
        };
        return sweep::run(rm, names, campaign.clone(), options);
    }
    let area_name = opts
        .area
        .clone()
        .unwrap_or_else(|| campaign.entry_area.clone());
    println!("campaign \"{}\", area \"{area_name}\"", campaign.uid);

    // Sound plays only in a window. Offscreen runs stay silent.
    let windowed = opts.screenshot.is_none();
    let mut audio = if windowed {
        AppAudio::open(rm.clone(), sound_names, gains)
    } else {
        AppAudio::offline(rm.clone(), sound_names, gains).0
    };
    let intro_names: &[&str] = if windowed { &video::INTRO } else { &[] };
    let intro = Playlist::new(rm.clone(), intro_names, audio.output_commands())
        .skipping(opts.skip_videos || options_file::intro_movies_disabled());

    let mut world = World::new(rm.clone());
    world.set_resource_names(&names);
    world.load_module(campaign)?;
    let pc = world.create_fake_pc();
    if opts.play {
        // A playable hero fights through the rules scripts: stats from the default player
        // blueprint, events to `player_core` (as the engine's player character, unverified).
        if let Some(o) = world.object_mut(pc) {
            o.resref = "default_player".to_string();
            o.script = Some("player_core".to_string());
            o.active = true;
            o.enable_events(true);
        }
        world.set_player_class(pc, 1, 1);
    }
    world.enter_module(pc);
    if let Some(name) = &opts.play_cutscene {
        if !opts.play {
            bail!("--play-cutscene needs --play");
        }
        let ty = aurora::filetype::from_extension("cut").context("the cutscene file type")?;
        let cut = dragonage::cutscene::Cutscene::parse(
            &rm.get(name, ty)
                .with_context(|| format!("reading {name}.cut"))?,
        )
        .with_context(|| format!("parsing {name}.cut"))?;
        world.start_cutscene(name, pc, cut);
    }

    // The area's scene. An environment with no ARE (the debug arena) has rooms, but no instances.
    let hero_blueprint = if opts.play {
        area_scene::hero_blueprint(&rm)
    } else {
        None
    };
    let (built, instances, area_entered, room_draws) = match campaign.area_node(&area_name) {
        Some(node) => {
            println!("environment {}", node.environment);
            let area = load_area(&rm, &node.area, &node.environment)
                .with_context(|| format!("loading area {area_name}"))?;
            world.enter_area(&area)?;
            audio.enter_area(&node.area);
            let area_scene::AreaScene {
                built,
                instances,
                room_draws,
                ..
            } = area_scene::build_instances_as(
                &rm,
                &area,
                hero_blueprint.as_ref(),
                &[],
                &area_scene::Appearances::default(),
                Some(&world),
            )?;
            (built, instances, Some(area), room_draws)
        }
        None => {
            let rooms = rooms_only(&rm, &area_name)?;
            (rooms, Vec::new(), None, Vec::new())
        }
    };
    for warning in &built.warnings {
        eprintln!("warning: {warning}");
    }
    let stats = world.stats();
    for error in stats.errors.iter().take(5) {
        eprintln!("script: {error}");
    }
    println!(
        "{} scripts ran, {} errors, {} pending events, {} draws, {} textures, {} palette matrices, {} posed",
        stats.scripts.len(),
        stats.errors.len(),
        world.pending_events(),
        built.scene.draws.len(),
        built.scene.textures.len(),
        built.scene.palette.len(),
        built.scene.poses.len(),
    );
    if area_entered.is_none() {
        println!("no area file for {area_name}: rooms only, no instances");
    }

    if std::env::var("ORIGINS_RIG_AUDIT").as_deref() == Ok("1") {
        rig_audit::audit(&built.scene);
        return Ok(());
    }
    let camera = framing(&opts, area_entered.as_ref(), &built.scene)?;
    let mut face = None;
    if let Some(str_ref) = opts.face {
        face = face_demo(
            &mut world,
            area_entered.as_ref(),
            &instances,
            &opts,
            str_ref,
        )?;
    }
    // The skydome is centred on the camera, inside its far plane and outside everything the
    // camera can see, so it is drawn behind the area. A top-down view has no sky.
    let (mut host, scene): (Box<dyn Host>, Scene) = match (opts.play, area_entered) {
        (true, Some(area)) => {
            let script = match &opts.script_input {
                Some(text) => play::parse_script(text)?,
                None => Vec::new(),
            };
            let setup = play::Setup {
                rm: rm.clone(),
                campaign: campaign.clone(),
                world,
                area,
                scene: area_scene::AreaScene {
                    built,
                    instances,
                    room_draws,
                    cutscene_props: Vec::new(),
                },
                hero: pc,
                audio: Some(audio),
                script,
                names: names.clone(),
                waypoint: Some(String::new()),
                hero_creature: None,
                hud: !opts.no_hud,
            };
            let (play, scene) = Play::new(setup)?;
            (Box::new(play), scene)
        }
        (true, None) => bail!("--play needs an area with an ARE file, not only rooms"),
        (false, _) => {
            // The skydome is centred on the camera, inside its far plane and outside everything
            // the camera can see, so it is drawn behind the area. A top-down view has no sky.
            let sky_radius = camera.far * 0.8;
            let sky = if opts.topdown {
                Vec::new()
            } else {
                Sky::all(&built.scene, &built.backgrounds, sky_radius)
            };
            let mut vfx = vfx_play::VfxPlay::default();
            vfx.enter_area(&built.scene);
            let host = Game {
                world,
                sky,
                audio: Some(audio),
                intro: Some(intro),
                face,
                vfx: Some(vfx),
            };
            (Box::new(host), built.scene)
        }
    };

    match opts.screenshot {
        Some(out) => {
            let (width, height) = opts.size.unwrap_or((1024, 768));
            let frames = opts.frames.unwrap_or(1);
            render_offscreen(host.as_mut(), scene, camera, width, height, frames, &out)
        }
        None => {
            let title = format!("OpenDAO: {} {area_name}", campaign.uid);
            window::run_host(scene, camera, title, host)
        }
    }
}

/// The size of the view around a point of interest, in metres, when no `--extent` is given.
const POINT_EXTENT: f32 = 40.0;

/// The camera for the options. The view is centred on the point the focus options name, or on
/// the default region of the area (see [`default_region`]). Perspective views use the yaw and
/// pitch options, and top-down views have no pitch.
fn framing(opts: &Options, area: Option<&Area>, scene: &Scene) -> Result<Camera> {
    let yaw = opts.yaw.unwrap_or(if opts.topdown { 0.0 } else { 35.0 });
    let pitch = opts.pitch.unwrap_or(20.0);
    let mult = opts.dist.unwrap_or(1.0);
    let aspect = opts
        .size
        .map_or(1024.0 / 768.0, |(w, h)| w as f32 / h as f32);

    let camera = match focus_point(opts, area)? {
        Some(at) => {
            let extent = opts.extent.unwrap_or(POINT_EXTENT);
            if opts.topdown {
                Camera::top_down(at, yaw, extent, extent * 0.5)
            } else {
                Camera::frame_sphere(at, extent * 0.5, yaw, pitch, mult)
            }
        }
        None => {
            let region = default_region(area, scene);
            match (opts.topdown, opts.extent) {
                (true, extent) => {
                    // Fit the region's footprint, unless the view size is given.
                    let size = (region.max - region.min).max(Vec3::ONE);
                    let fit = size.y.max(size.x / aspect) * 1.05;
                    Camera::top_down(region.center(), yaw, extent.unwrap_or(fit), region.radius())
                }
                (false, Some(extent)) => {
                    Camera::frame_sphere(region.center(), extent * 0.5, yaw, pitch, mult)
                }
                (false, None) => Camera::frame(&region, yaw, pitch, mult),
            }
        }
    };
    Ok(camera)
}

/// The creature of `--focus-tag` speaking voice line `str_ref`: its poses and the line's animation.
fn face_demo(
    world: &mut World,
    area: Option<&Area>,
    instances: &[area_scene::Instance],
    opts: &Options,
    str_ref: u32,
) -> Result<Option<FaceDemo>> {
    let tag = opts
        .focus_tag
        .as_deref()
        .context("--face needs --focus-tag with the speaker's tag")?;
    let area = area.context("--face needs an area with creatures")?;
    let index = area
        .creatures
        .iter()
        .position(|c| c.tag == tag)
        .with_context(|| format!("no creature tagged {tag:?}"))?;
    let poses: Vec<usize> = instances
        .iter()
        .filter(|i| i.kind == area_scene::InstanceKind::Creature(index))
        .flat_map(|i| i.poses.iter().copied())
        .collect();
    let speaker = nwscript::ObjectId::INVALID;
    if !world.start_face(speaker, str_ref) {
        bail!(
            "no FaceFX animation for voice line {str_ref} (looked for {:?})",
            dragonage::facefx::line_resrefs(str_ref)
        );
    }
    let anims = world
        .speaking_line(speaker)
        .map(|l| l.anims.clone())
        .context("the line finished at once")?;
    let mut driver = face::FaceDriver::default();
    let actor = driver
        .actor_for(world, &anims.group)
        .with_context(|| format!("no actor {:?} (.fxa)", anims.group))?;
    println!(
        "face: line {str_ref} for actor {} lasts {:.2} s, {} curves, {} poses of {tag}",
        anims.group,
        anims.anims.first().map_or(0.0, |a| a.duration()),
        anims.anims.first().map_or(0, |a| a.curves.len()),
        poses.len()
    );
    let mut extra = Vec::new();
    for (name, value) in &opts.face_set {
        let node = actor
            .node_index(name)
            .with_context(|| format!("the actor has no node {name:?}"))?;
        extra.push((node, *value));
    }
    Ok(Some(FaceDemo {
        poses,
        actor,
        anims,
        at: opts.face_at,
        extra,
        driver,
        scratch: Vec::new(),
    }))
}

/// The point the focus options name (`--focus`, `--focus-tag` or `--focus-start`), if one is
/// given. Only one of them can be.
fn focus_point(opts: &Options, area: Option<&Area>) -> Result<Option<Vec3>> {
    if let Some(at) = opts.focus {
        return Ok(Some(at));
    }
    if let Some(tag) = &opts.focus_tag {
        let at = instance_position(area, tag)
            .with_context(|| format!("no creature, placeable or waypoint tagged {tag:?}"))?;
        // A speaking creature is framed at the head: about 1.65 m above its feet.
        let up = if opts.face.is_some() {
            Vec3::new(0.0, 0.0, 1.65)
        } else {
            Vec3::ZERO
        };
        return Ok(Some(at + up));
    }
    if opts.focus_start {
        let area = area.context("--focus-start needs an area (an ARE), not only rooms")?;
        if area.start_point.is_empty() {
            bail!(
                "area {} has no start point (EnvAreaStartPointName is empty); use --focus-tag",
                area.resref
            );
        }
        let at = area
            .waypoints
            .iter()
            .find(|w| w.tag == area.start_point)
            .map(|w| Vec3::from(w.position))
            .with_context(|| {
                format!(
                    "no waypoint tagged {:?} for the start point",
                    area.start_point
                )
            })?;
        return Ok(Some(at));
    }
    Ok(None)
}

/// Metres of margin around the instances of the default region.
const REGION_MARGIN: f32 = 10.0;

/// The region the default framing covers: the box around the area's instances (creatures,
/// placeables and waypoints), with a margin. It leaves out far environment geometry, such as the
/// castle and the mountains. The rooms are too coarse for this: a cave can be one room a few
/// hundred metres across. An area without instances is framed by its rooms, and without rooms
/// by the whole scene.
fn default_region(area: Option<&Area>, scene: &Scene) -> Aabb {
    let Some(area) = area else {
        return scene.bounds;
    };
    let mut region = Aabb::EMPTY;
    let points = area
        .creatures
        .iter()
        .map(|c| Vec3::from(c.position))
        .chain(area.placeables.iter().map(|p| Vec3::from(p.position)))
        .chain(area.waypoints.iter().map(|w| Vec3::from(w.position)));
    for point in points {
        region.include(point);
    }
    if region.min.x <= region.max.x {
        region.min -= Vec3::splat(REGION_MARGIN);
        region.max += Vec3::splat(REGION_MARGIN);
        return region;
    }
    for room in &area.rooms {
        if let (Some(lower), Some(upper)) = (room.lower_left, room.upper_right) {
            region.include(Vec3::from(lower));
            region.include(Vec3::from(upper));
        }
    }
    if region.min.x <= region.max.x {
        region
    } else {
        scene.bounds
    }
}

/// The position of the creature, placeable or waypoint of `area` with tag `tag`.
fn instance_position(area: Option<&Area>, tag: &str) -> Option<Vec3> {
    let area = area?;
    let found = area
        .creatures
        .iter()
        .find(|c| c.tag == tag)
        .map(|c| c.position)
        .or_else(|| {
            area.placeables
                .iter()
                .find(|p| p.tag == tag)
                .map(|p| p.position)
        })
        .or_else(|| {
            area.waypoints
                .iter()
                .find(|w| w.tag == tag)
                .map(|w| w.position)
        })?;
    Some(Vec3::from(found))
}

/// The playable campaign for `--campaign`: an index into the playable list, or a UID. The
/// default is the Single Player campaign.
fn pick_campaign<'a>(campaigns: &'a Campaigns, choice: Option<&str>) -> Result<&'a Campaign> {
    let list = || {
        campaigns
            .playable
            .iter()
            .enumerate()
            .map(|(i, c)| format!("  {i}: {}", c.uid))
            .collect::<Vec<_>>()
            .join("\n")
    };
    match choice {
        None => campaigns
            .campaign("Single Player")
            .or_else(|| campaigns.playable.first())
            .ok_or_else(|| anyhow!("no playable campaign found")),
        Some(text) => {
            if let Ok(index) = text.parse::<usize>() {
                return campaigns.playable.get(index).ok_or_else(|| {
                    anyhow!("no campaign {index}; playable campaigns:\n{}", list())
                });
            }
            campaigns
                .campaign(text)
                .ok_or_else(|| anyhow!("no campaign {text:?}; playable campaigns:\n{}", list()))
        }
    }
}

/// The scene of an environment with no area file: its rooms, and no instances.
fn rooms_only(
    rm: &aurora::resman::ResMan,
    environment: &str,
) -> Result<viewer::assets::BuiltScene> {
    let env: Area = load_environment(rm, environment)
        .with_context(|| format!("{environment} is neither an area nor an environment"))?;
    let mut builder = viewer::assets::SceneBuilder::new(rm);
    builder.environment(environment);
    for room in &env.rooms {
        builder.room(&room.file)?;
    }
    area_scene::build_environment(builder, rm, &env, None)
}

/// The game state and what it draws. Each frame ticks the world, so delayed events fire, and
/// poses the creatures and moves the skydome with the camera.
struct Game {
    world: World,
    sky: Vec<Sky>,
    /// Sound for the windowed and offscreen game. None for the sweep, which renders silently.
    audio: Option<AppAudio>,
    /// The intro movies, while they play. None when there is no intro.
    intro: Option<Playlist>,
    /// A creature speaking a line, for the offscreen view of the facial animation.
    face: Option<FaceDemo>,
    /// Persistent placed particles and refraction geometry in a scene preview.
    vfx: Option<vfx_play::VfxPlay>,
}

/// A creature that speaks a line in the offscreen view (`--face`).
struct FaceDemo {
    /// The creature's poses in the scene.
    poses: Vec<usize>,
    actor: Arc<dragonage::facefx::Actor>,
    anims: Arc<dragonage::facefx::AnimSet>,
    /// A fixed time in the line, or the elapsed time if `None`.
    at: Option<f32>,
    /// Extra node values, as `(node index, value)`.
    extra: Vec<(usize, f32)>,
    driver: face::FaceDriver,
    scratch: Vec<[f32; 16]>,
}

/// A background draw (a skydome). It is scaled to enclose the area, and centred on the camera.
///
/// The dome's own origin sits on the camera, not the centre of its bounds: the sky shaders take the
/// view direction from the model-space position (`sky.psh`), and the dome's mesh is a hemisphere
/// about its origin (`sb_day`: radius 30, from z = -7.5 up). All the draws of a model share one scale.
struct Sky {
    draw: usize,
    scale: f32,
}

impl Sky {
    /// The background draws `draws` of `scene`, scaled alike so the largest reaches about `radius`.
    fn all(scene: &Scene, draws: &[usize], radius: f32) -> Vec<Sky> {
        let reach = draws
            .iter()
            .map(|&draw| {
                let b = bounds_of(std::iter::once(&scene.draws[draw]));
                b.min.abs().max(b.max.abs()).max_element()
            })
            .fold(1e-3, f32::max);
        if std::env::var_os("ORIGINS_SKY_LOG").is_some() {
            for &draw in draws {
                let b = bounds_of(std::iter::once(&scene.draws[draw]));
                eprintln!(
                    "sky draw {draw} ({}, surface {:?}): bounds {:?} to {:?}, scale {}",
                    scene.draws[draw].material,
                    scene.draws[draw].surface,
                    b.min,
                    b.max,
                    radius / reach
                );
                let mut z: Vec<f32> = scene.draws[draw]
                    .vertices
                    .iter()
                    .map(|v| v.position[2])
                    .collect();
                z.sort_by(f32::total_cmp);
                let n = z.len();
                eprintln!(
                    "  {n} vertices, {} indices; z at 0/25/50/75/100%: {:?}",
                    scene.draws[draw].indices.len(),
                    [z[0], z[n / 4], z[n / 2], z[3 * n / 4], z[n - 1]]
                );
            }
        }
        draws
            .iter()
            .map(|&draw| Sky {
                draw,
                scale: radius / reach,
            })
            .collect()
    }

    fn transform(&self, eye: Vec3) -> Mat4 {
        Mat4::from_translation(eye) * Mat4::from_scale(Vec3::splat(self.scale))
    }
}

impl FaceDemo {
    /// Overwrite the palette slices of the speaking creature's models with the face-animated ones.
    fn pose(&mut self, scene: &Scene, elapsed: f32, palette: &mut [Mat4]) {
        let Some(anim) = self.anims.anims.first() else {
            return;
        };
        let line_t = self.at.unwrap_or(elapsed);
        let mut inputs = anim.inputs(&self.actor, line_t);
        inputs.extend(&self.extra);
        let deltas = self.actor.bone_deltas(&self.actor.evaluate(&inputs));
        for &p in &self.poses {
            let Some(pose) = scene.poses.get(p) else {
                continue;
            };
            let bones = pose.animation.skeleton.bone_count();
            let mut out = vec![render::anim_dragonage::MAT4_IDENTITY; bones];
            self.driver.palette_into(
                &pose.animation,
                &self.actor,
                &deltas,
                elapsed,
                &mut self.scratch,
                &mut out,
            );
            for (slot, m) in palette[pose.base..pose.base + bones].iter_mut().zip(&out) {
                *slot = Mat4::from_cols_array(m);
            }
        }
    }
}

impl Host for Game {
    fn update(&mut self, time: FrameTime, scene: &Scene, camera: &mut Camera, live: &Live<'_>) {
        self.world.tick(time.dt);
        let requests = self.world.take_sound_requests();
        if let Some(audio) = self.audio.as_mut() {
            audio.apply(requests, &self.world);
            audio.set_listener(camera, &self.world);
        }
        if let Some(intro) = self.intro.as_mut() {
            intro.update(time.dt);
            if let Some(audio) = self.audio.as_mut() {
                audio.set_video_mute(intro.is_active());
            }
        }
        if !scene.poses.is_empty() {
            let mut palette = scene.pose_palette(time.elapsed);
            if let Some(demo) = self.face.as_mut() {
                // A frozen FaceFX preview is a cinematic close-up, like the corresponding dialogue.
                live.renderer.set_cinematic_lighting(true);
                demo.pose(scene, time.elapsed, &mut palette);
            }
            if let Err(e) = live.set_palette(&palette) {
                eprintln!("error: {e:#}");
            }
        }
        for sky in &self.sky {
            live.set_transform(sky.draw, sky.transform(camera.eye));
        }
        if let Some(vfx) = &mut self.vfx {
            vfx.area_frame(time.dt, self.world.resources(), live, camera);
        }
    }

    fn overlay(
        &mut self,
        gpu: &gpu::Gpu,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) {
        if let Some(intro) = self.intro.as_mut() {
            intro.draw(gpu, target, format, size);
        }
    }

    fn on_event(&mut self, event: &WindowEvent) -> bool {
        self.intro
            .as_mut()
            .is_some_and(|intro| intro.handle_event(event))
    }
}

/// Render `frames` frames offscreen and write the last one to `out`. Each frame runs the host
/// as a window does, and a scene the host hands over is uploaded before the frame is drawn.
fn render_offscreen(
    host: &mut dyn Host,
    scene: Scene,
    mut camera: Camera,
    width: u32,
    height: u32,
    frames: u32,
    out: &Path,
) -> Result<()> {
    let gpu = gpu::headless().context("offscreen rendering needs a GPU adapter")?;
    let requested = options_file::saved_antialias().unwrap_or(gpu::MAIN_SAMPLES);
    let renderer = Renderer::new_msaa(&gpu, gpu::OFFSCREEN_FORMAT, requested);
    viewer::gamma::set_frame_buffer_effects(options_file::frame_buffer_effects());
    viewer::gamma::set_gamma(options_file::value("VideoOptions.Gamma").unwrap_or(0.5) as f32);
    println!(
        "capture AA {}x (requested {}x), frame effects {}",
        renderer.samples(),
        requested,
        viewer::gamma::frame_buffer_effects()
    );
    let mut scene = scene;
    let mut uploaded = renderer.upload(&gpu, &scene);
    renderer.set_colour_matrix(scene.lighting.grade);
    let aspect = options_file::view_aspect((width, height));
    host.set_size((width, height));

    let started = Instant::now();
    let mut image = None;
    #[cfg(feature = "bench_skin")]
    let facial_shadow_bench = std::env::var_os("ORIGINS_OFFSCREEN_FACE_SHADOW_BENCH").is_some();
    #[cfg(feature = "bench_skin")]
    let probe_bench = std::env::var_os("ORIGINS_OFFSCREEN_PROBE_BENCH").is_some();
    #[cfg(feature = "bench_skin")]
    let lightmap_bench = std::env::var_os("ORIGINS_OFFSCREEN_LIGHTMAP_BENCH").is_some();
    #[cfg(feature = "bench_skin")]
    let foliage_bench = std::env::var_os("ORIGINS_OFFSCREEN_FOLIAGE_BENCH").is_some();
    #[cfg(feature = "bench_skin")]
    let fixed_pose = foliage_bench
        || lightmap_bench
        || facial_shadow_bench
        || probe_bench
        || std::env::var_os("ORIGINS_OFFSCREEN_SKIN_BENCH").is_some();
    #[cfg(not(feature = "bench_skin"))]
    let fixed_pose = false;
    // Optional reproducible camera pan and native frame export for visual comparisons.
    let frame_dir = std::env::var_os("ORIGINS_OFFSCREEN_FRAME_DIR").map(PathBuf::from);
    let pan_degrees = std::env::var("ORIGINS_OFFSCREEN_PAN_DEGREES")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(0.0);
    let initial_yaw = camera.yaw;
    if let Some(dir) = &frame_dir {
        std::fs::create_dir_all(dir)?;
    }
    for frame in 0..frames {
        let time = FrameTime {
            dt: if frame == 0 || fixed_pose {
                0.0
            } else {
                1.0 / OFFSCREEN_FPS
            },
            elapsed: if fixed_pose {
                0.0
            } else {
                frame as f32 / OFFSCREEN_FPS
            },
        };
        renderer.set_animation_time(Some(time.elapsed));
        let live = Live {
            gpu: &gpu,
            renderer: &renderer,
            scene: &uploaded,
        };
        host.update(time, &scene, &mut camera, &live);
        if let Some(next) = host.take_scene() {
            scene = next;
            uploaded = renderer.upload(&gpu, &scene);
            renderer.set_colour_matrix(scene.lighting.grade);
            let live = Live {
                gpu: &gpu,
                renderer: &renderer,
                scene: &uploaded,
            };
            host.scene_replaced(&scene, &mut camera, &live);
        }
        #[cfg(feature = "bench_skin")]
        if fixed_pose {
            // Alternate one lighting feature on a fixed pose in five-frame ABBA blocks.
            let enabled = matches!((frame / 5) % 4, 1 | 2);
            if foliage_bench {
                renderer.set_foliage_backlight(enabled);
            } else if lightmap_bench {
                renderer.set_directional_lightmaps(enabled);
            } else if facial_shadow_bench {
                renderer.set_face_indirect_shadows(enabled);
            } else if probe_bench {
                renderer.set_nearest_character_probe(!enabled);
            } else {
                renderer.set_cinematic_lighting(enabled);
            }
        }
        if pan_degrees != 0.0 {
            camera.yaw = initial_yaw
                + pan_degrees.to_radians() * frame as f32
                    / (frames.saturating_sub(1).max(1)) as f32;
        }
        // The host's overlay (a conversation's screen, for one) is drawn on the image as the window draws it
        let mut over = |view: &wgpu::TextureView| {
            host.overlay(&gpu, view, gpu::OFFSCREEN_FORMAT, (width, height))
        };
        image = Some(renderer.render_main_offscreen_with(
            &gpu,
            &uploaded,
            camera.view_proj(aspect),
            width,
            height,
            &mut over,
        )?);
        if let Some(dir) = &frame_dir {
            image
                .as_ref()
                .unwrap()
                .save(dir.join(format!("{frame:04}.png")))?;
        }
        #[cfg(feature = "bench_skin")]
        if std::env::var_os("ORIGINS_OFFSCREEN_PROFILE_FRAMES").is_some() {
            println!(
                "offscreen frame {frame}\n{}",
                viewer::profile::take_report(1)
            );
        }
    }
    if frames > 1 {
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        println!(
            "{frames} frames in {ms:.1} ms, {:.2} ms per frame (with the readback)",
            ms / f64::from(frames)
        );
    }
    print!("{}", viewer::profile::report(frames));
    print!("{}", dragonage::profile::report(frames));
    let image = image.context("no frames rendered")?;
    image
        .save(out)
        .with_context(|| format!("writing {}", out.display()))?;
    println!(
        "wrote {} ({frames} frames, {width}x{height})",
        out.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_args_from, script_text, slot_name, window_script, Sky};
    use glam::{Mat4, Vec3};
    use viewer::scene::{Draw, Scene, Surface, Texture, Vertex, WaterParams};

    /// A draw of one triangle with the given vertex positions, for a dome of a known size.
    fn dome_draw(points: [[f32; 3]; 3]) -> Draw {
        Draw {
            transform: Mat4::IDENTITY,
            vertices: points
                .iter()
                .map(|&position| Vertex {
                    position,
                    ..Vertex::default()
                })
                .collect(),
            indices: vec![0, 1, 2],
            diffuse: 0,
            lightmap: None,
            lit: false,
            material: "sky".into(),
            influences: None,
            cutout: false,
            fade: false,
            keep_near: false,
            plant_wind: [0.0; 4],
            terrain: false,
            terrain_blend: None,
            surface: Surface::SkyShader,
            water: WaterParams::default(),
            eye: [0.0; 4],
            falloff: viewer::scene::DEFAULT_FALLOFF,
            reflection: viewer::scene::DEFAULT_REFLECTION,
            cast_shadow: true,
            receive_shadow: true,
            normal: None,
            specular: None,
            relief: None,
            emissive: None,
        }
    }

    /// Pass 253: the sky shader takes the view direction from the position in the dome's own model space
    /// (`sky.psh`), so the dome's origin sits on the eye (not the centre of its bounds, which is 11 m
    /// above the origin for `sb_day`), and every draw of the dome (sky and clouds) shares one scale: the
    /// largest coordinate reaches the sky radius.
    #[test]
    fn a_dome_is_centred_on_the_eye_and_its_draws_share_one_scale() {
        let sky = dome_draw([[-30.0, -30.0, -7.0], [30.0, 30.0, 30.0], [0.0, 0.0, 0.0]]);
        let clouds = dome_draw([[-25.0, -25.0, -7.5], [25.0, 25.0, 7.5], [0.0, 0.0, 0.0]]);
        let texture = Texture {
            name: "white".into(),
            width: 1,
            height: 1,
            rgba: vec![255; 4],
            compressed: None,
        };
        let scene = Scene::new(vec![texture], vec![sky, clouds]);
        let domes = Sky::all(&scene, &[0, 1], 600.0);
        assert_eq!(domes.len(), 2);
        assert_eq!(domes[0].scale, 20.0);
        assert_eq!(domes[1].scale, 20.0);
        let eye = Vec3::new(10.0, -5.0, 3.0);
        let at = |sky: &Sky, p: Vec3| sky.transform(eye).transform_point3(p);
        assert_eq!(at(&domes[0], Vec3::ZERO), eye);
        assert_eq!(
            at(&domes[0], Vec3::new(0.0, 0.0, 30.0)),
            eye + Vec3::Z * 600.0
        );
    }

    /// A scenario file gives one step per line, joined with `;`; blank lines and `#` comments are dropped, and an
    /// argument without `@` is the script itself.
    #[test]
    fn a_scenario_file_is_its_steps_joined() {
        let path = std::env::temp_dir().join(format!("origins_engine_scenario_{}.txt", std::process::id()));
        std::fs::write(
            &path,
            "# a comment\nload Slot_2\n\n  play reply 231286  \nframes 60\n",
        )
        .unwrap();
        let arg = format!("@{}", path.display());
        assert_eq!(
            script_text(&arg).unwrap(),
            "load Slot_2; play reply 231286; frames 60"
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(script_text("frames 10").unwrap(), "frames 10");
    }

    /// `--load` opens the window into a save and runs the window script after the load; `SlotN` and `Slot_N`
    /// name the same save, and `--load` does not take a screenshot.
    #[test]
    fn load_opens_the_window_into_a_save() {
        let args = |list: &[&str]| -> Vec<String> { list.iter().map(|s| s.to_string()).collect() };
        let opts = parse_args_from(&args(&[
            "game",
            "--load",
            "Slot5",
            "--window-script",
            "frames 3; screenshot a.png",
        ]))
        .unwrap();
        assert_eq!(opts.load.as_deref(), Some("Slot_5"));
        assert_eq!(
            window_script(&opts),
            "load Slot_5; frames 3; screenshot a.png"
        );
        let plain = parse_args_from(&args(&["game", "--window-script", "frames 3"])).unwrap();
        assert_eq!(plain.load, None);
        assert_eq!(window_script(&plain), "frames 3");
        assert!(parse_args_from(&args(&[
            "game",
            "--load",
            "Slot_2",
            "--screenshot",
            "a.png"
        ]))
        .is_err());
        assert_eq!(slot_name("Slot_12"), "Slot_12");
        assert_eq!(slot_name("Slot"), "Slot");
        assert_eq!(slot_name("/saves/x.das"), "/saves/x.das");
    }
}
