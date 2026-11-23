//! Model, room and area viewer for Dragon Age: Origins resources.
//!
//! `model` and `room` render offscreen to a PNG, which is how the output is checked without a
//! display. `anim` poses a skinned model with an animation, at one time or as a frame sequence.
//! `window` opens a window with a fly camera, using the same renderer, and loops an animation
//! given with `--anim`.

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{anyhow, bail, Context, Result};
use aurora::dao::index_dao;
use aurora::resman::ResMan;
use viewer::assets;
use viewer::camera::Camera;
use viewer::gpu;
use viewer::scene::{Animation, Scene};
use viewer::window;

const USAGE: &str = "usage:
  viewer model <resref> [options]          render a model to a PNG (bind pose if skinned)
  viewer anim <model> <anim> [options]     render a skinned model posed by an animation
  viewer room <resref> [options]           render a room, or every room of an area (ARL), to a PNG
  viewer window <resref> [options]         open a window with a fly camera (a model, or a room
                                           or area if there is no such model)
  viewer texture <name> [options]          decode a DDS texture to a PNG
options:
  --out FILE      PNG output (default: <resref>.png). For anim: the PNG of --t, or the
                  directory of --frames (default: <model>_<anim>)
  --size WxH      image size (default: 1024x768)
  --yaw DEG       heading around Z (default: 35)
  --pitch DEG     elevation above the horizon (default: 20)
  --dist MULT     distance multiplier on the automatic framing (default: 1)
  --anim NAME     animation to loop in a window (ani resref)
  --t SECONDS     anim: the time to render (default: 0)
  --frames N      anim: render N frames, at --fps, into the --out directory
  --fps F         anim: frame rate of --frames (default: 30)
  --game DIR      Dragon Age install (default: $DAO_PATH)";

/// Parsed command-line options.
#[derive(Debug, Default)]
struct Options {
    resref: String,
    /// Animation resource name: the second positional of `anim`, or `--anim`.
    anim: Option<String>,
    out: Option<PathBuf>,
    size: Option<(u32, u32)>,
    yaw: Option<f32>,
    pitch: Option<f32>,
    dist: Option<f32>,
    t: Option<f32>,
    frames: Option<u32>,
    fps: Option<f32>,
    game: Option<PathBuf>,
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

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((command, rest)) = args.split_first() else {
        bail!(USAGE);
    };
    if matches!(command.as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return Ok(());
    }

    let opts = parse_options(command, rest)?;
    match command.as_str() {
        "model" => render_png(&opts, assets::load_model_scene),
        "anim" => render_anim(&opts),
        "room" => render_png(&opts, assets::load_room_scene),
        "window" => open_window(&opts),
        "texture" => write_texture(&opts),
        "material" => dump_material(&opts),
        _ => bail!("unknown command {command:?}\n{USAGE}"),
    }
}

fn parse_options(command: &str, args: &[String]) -> Result<Options> {
    let mut opts = Options::default();
    let mut positional = Vec::new();
    let mut iter = args.iter();

    while let Some(arg) = iter.next() {
        let mut value = || {
            iter.next()
                .cloned()
                .ok_or_else(|| anyhow!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--out" => opts.out = Some(PathBuf::from(value()?)),
            "--size" => opts.size = Some(parse_size(&value()?)?),
            "--yaw" => opts.yaw = Some(parse_number(arg, &value()?)?),
            "--pitch" => opts.pitch = Some(parse_number(arg, &value()?)?),
            "--dist" => opts.dist = Some(parse_number(arg, &value()?)?),
            "--anim" => opts.anim = Some(value()?),
            "--t" => opts.t = Some(parse_number(arg, &value()?)?),
            "--frames" => opts.frames = Some(parse_frames(&value()?)?),
            "--fps" => opts.fps = Some(parse_number(arg, &value()?)?),
            "--game" => opts.game = Some(PathBuf::from(value()?)),
            flag if flag.starts_with("--") => bail!("unknown option {flag}\n{USAGE}"),
            _ => positional.push(arg.clone()),
        }
    }

    match (command, positional.as_slice()) {
        ("anim", [resref, anim]) => {
            opts.resref = resref.clone();
            if opts.anim.replace(anim.clone()).is_some() {
                bail!("give the animation once, as an argument or with --anim\n{USAGE}");
            }
        }
        (_, [resref]) => opts.resref = resref.clone(),
        ("anim", _) => bail!("anim wants a model and an animation\n{USAGE}"),
        _ => bail!("expected one resource name\n{USAGE}"),
    }
    if opts.t.is_some() && opts.frames.is_some() {
        bail!("--t and --frames are exclusive\n{USAGE}");
    }
    Ok(opts)
}

fn parse_frames(text: &str) -> Result<u32> {
    let n: u32 = text
        .parse()
        .with_context(|| format!("--frames: {text:?} is not a count"))?;
    if n == 0 {
        bail!("--frames must be at least 1");
    }
    Ok(n)
}

fn parse_number(flag: &str, text: &str) -> Result<f32> {
    let value: f32 = text
        .parse()
        .with_context(|| format!("{flag}: {text:?} is not a number"))?;
    if !value.is_finite() {
        bail!("{flag}: {text:?} is not finite");
    }
    Ok(value)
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

/// Index the install named by `--game`, or by `DAO_PATH`.
fn index(opts: &Options) -> Result<ResMan> {
    let game = match &opts.game {
        Some(dir) => dir.clone(),
        None => std::env::var_os("DAO_PATH")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("no install given: pass --game DIR or set DAO_PATH"))?,
    };
    index_dao(&game).with_context(|| format!("indexing {}", game.display()))
}

/// The camera for `scene` from the command-line angles.
fn camera_for(opts: &Options, scene: &Scene) -> Camera {
    // Diagnostic: frame the first placed draw of a material while retaining the real room.
    if let Ok(name) = std::env::var("ORIGINS_VIEWER_TARGET_MATERIAL") {
        if let Some(draw) = scene
            .draws
            .iter()
            .find(|d| d.material.eq_ignore_ascii_case(&name) && !d.vertices.is_empty())
        {
            let (mut lo, mut hi) = (glam::Vec3::splat(f32::MAX), glam::Vec3::splat(f32::MIN));
            for v in &draw.vertices {
                let p = draw
                    .transform
                    .transform_point3(glam::Vec3::from(v.position));
                lo = lo.min(p);
                hi = hi.max(p);
            }
            let distance = std::env::var("ORIGINS_VIEWER_TARGET_DISTANCE")
                .ok()
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v > 0.05)
                .unwrap_or(1.0);
            return Camera::orbit(
                (lo + hi) * 0.5,
                opts.yaw.unwrap_or(35.0),
                opts.pitch.unwrap_or(20.0),
                distance,
                20.0,
            );
        }
    }
    Camera::frame(
        &scene.bounds,
        opts.yaw.unwrap_or(35.0),
        opts.pitch.unwrap_or(20.0),
        opts.dist.unwrap_or(1.0),
    )
}

fn render_png(opts: &Options, load: fn(&ResMan, &str) -> Result<Scene>) -> Result<()> {
    let rm = index(opts)?;
    let scene = load(&rm, &opts.resref)?;
    let (width, height) = opts.size.unwrap_or((1024, 768));
    let camera = camera_for(opts, &scene);

    let gpu = gpu::headless().context("offscreen rendering needs a GPU adapter")?;
    let renderer = gpu::Renderer::new(&gpu, gpu::OFFSCREEN_FORMAT);
    let uploaded = renderer.upload(&gpu, &scene);
    let aspect = width as f32 / height as f32;
    let image =
        renderer.render_offscreen(&gpu, &uploaded, camera.view_proj(aspect), width, height)?;

    let out = opts
        .out
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("{}.png", opts.resref)));
    image
        .save(&out)
        .with_context(|| format!("writing {}", out.display()))?;
    println!(
        "wrote {}: {} draws, {} textures, bounds {:?}..{:?}",
        out.display(),
        scene.draws.len(),
        scene.textures.len(),
        scene.bounds.min,
        scene.bounds.max
    );
    Ok(())
}

/// Decode a DDS texture to a PNG, for checking textures and lightmap atlases.
fn write_texture(opts: &Options) -> Result<()> {
    let rm = index(opts)?;
    let texture = assets::decode_texture(&rm, &opts.resref)?;
    let image =
        image::RgbaImage::from_raw(texture.width, texture.height, texture.pixels().into_owned())
            .ok_or_else(|| anyhow!("texture {} has the wrong size", opts.resref))?;
    let out = opts
        .out
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("{}.png", opts.resref)));
    image
        .save(&out)
        .with_context(|| format!("writing {}", out.display()))?;
    println!(
        "wrote {}: {}x{}",
        out.display(),
        texture.width,
        texture.height
    );
    Ok(())
}

/// Print a material object (MAO), for checking which slots and values a material sets.
fn dump_material(opts: &Options) -> Result<()> {
    let rm = index(opts)?;
    let bytes = rm.get(&opts.resref, assets::MAO)?;
    let material = render::model_dragonage::MaterialData::parse(&bytes)?;
    println!("{material:#?}");
    Ok(())
}

/// The directory the frames of an animation were written to.
fn dir_of(frames: &[(f32, PathBuf)]) -> &std::path::Path {
    frames[0].1.parent().unwrap_or(std::path::Path::new("."))
}

/// Render a skinned model posed by an animation: one PNG at `--t` (default 0), or `--frames` PNGs
/// at `--fps` into a directory. The camera frames the bind pose, so the frames line up.
fn render_anim(opts: &Options) -> Result<()> {
    let anim_name = opts
        .anim
        .as_deref()
        .ok_or_else(|| anyhow!("anim wants an animation resource name\n{USAGE}"))?;
    let rm = index(opts)?;
    let scene = assets::load_model_scene(&rm, &opts.resref)?;
    let skeleton = assets::load_skeleton(&rm, &opts.resref)?
        .ok_or_else(|| anyhow!("model {} has no skeleton to animate", opts.resref))?;
    let clip = assets::load_anim(&rm, anim_name)?;
    let animation = Animation::new(skeleton, clip);
    let camera = camera_for(opts, &scene);

    // Each frame is a time and a file name.
    let stem = format!("{}_{}", opts.resref, anim_name);
    let frames: Vec<(f32, PathBuf)> = match opts.frames {
        None => {
            let t = opts.t.unwrap_or(0.0);
            let out = opts
                .out
                .clone()
                .unwrap_or_else(|| PathBuf::from(format!("{stem}_t{t:.2}.png")));
            vec![(t, out)]
        }
        Some(count) => {
            let fps = opts.fps.unwrap_or(30.0);
            if fps <= 0.0 {
                bail!("--fps must be positive");
            }
            let dir = opts.out.clone().unwrap_or_else(|| PathBuf::from(&stem));
            fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            (0..count)
                .map(|i| (i as f32 / fps, dir.join(format!("frame_{i:03}.png"))))
                .collect()
        }
    };

    let (width, height) = opts.size.unwrap_or((1024, 768));
    let aspect = width as f32 / height as f32;
    let gpu = gpu::headless().context("offscreen rendering needs a GPU adapter")?;
    let renderer = gpu::Renderer::new(&gpu, gpu::OFFSCREEN_FORMAT);
    let uploaded = renderer.upload(&gpu, &scene);
    let view_proj = camera.view_proj(aspect);

    for (t, out) in &frames {
        renderer.set_palette(&gpu, &uploaded, &animation.palette(*t))?;
        let image = renderer.render_offscreen(&gpu, &uploaded, view_proj, width, height)?;
        image
            .save(out)
            .with_context(|| format!("writing {}", out.display()))?;
    }
    let skinned = scene
        .draws
        .iter()
        .filter(|d| d.influences.is_some())
        .count();
    let (tracked, bones) = animation.coverage();
    let summary = format!(
        "{skinned} of {} draws skinned, {tracked} of {bones} bones animated, {anim_name} is {:.3}s",
        scene.draws.len(),
        animation.clip.duration
    );
    match opts.frames {
        None => println!(
            "wrote {}: {summary}, t={:.3}s",
            frames[0].1.display(),
            frames[0].0
        ),
        Some(count) => println!(
            "wrote {count} frames to {}: {summary}",
            dir_of(&frames).display()
        ),
    }
    Ok(())
}

fn open_window(opts: &Options) -> Result<()> {
    let rm = index(opts)?;
    let scene = assets::load_scene(&rm, &opts.resref)?;
    let animation = match &opts.anim {
        None => None,
        Some(name) => {
            let skeleton = assets::load_skeleton(&rm, &opts.resref)?
                .ok_or_else(|| anyhow!("model {} has no skeleton to animate", opts.resref))?;
            Some(Animation::new(skeleton, assets::load_anim(&rm, name)?))
        }
    };
    let camera = camera_for(opts, &scene);
    let title = match &opts.anim {
        Some(name) => format!("viewer: {} {}", opts.resref, name),
        None => format!("viewer: {}", opts.resref),
    };
    window::run(scene, camera, title, animation)
}
