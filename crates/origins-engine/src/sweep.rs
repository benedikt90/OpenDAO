//! `origins_engine --sweep`: loads and renders every area of a campaign headlessly, and reports what went
//! wrong.
//!
//! Each area gets a fresh world: the module starts, the PC enters the area, the area's scene is
//! built, and two frames are drawn offscreen. Areas run on `--jobs` lanes. Each area runs on its
//! own thread, so a panic is caught and a hang is cut off after `--timeout` seconds. All rendering
//! goes through one shared GPU device, one area at a time.
//!
//! Output in `--out`: `areas/<area>.png` for each area, `contact-NN.png` sheets of 6x4 thumbnails
//! (red border: failed, blue: all black, orange: no draws), `report.md` and `report.json`.

use dragonage::det::{HashMap, HashSet};
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use aurora::resman::ResMan;
use dragonage::area::load_area;
use dragonage::campaign::Campaign;
use dragonage::world::World;
use image::{imageops, Rgba, RgbaImage};
use viewer::assets::BuiltScene;
use viewer::camera::Camera;
use viewer::gpu::{self, Gpu, Renderer};
use viewer::scene::{Scene, BLACK_TEXTURE, GREY_TEXTURE, MISSING_TEXTURE};
use viewer::window::{FrameTime, Host, Live};

use crate::area_scene;
use crate::{Game, Sky, OFFSCREEN_FPS};

/// Frames drawn per area. The second frame is the one written to the PNG.
const FRAMES: u32 = 2;
/// Stack for a worker thread, since the parsers are not written to be shallow.
const WORKER_STACK: usize = 64 * 1024 * 1024;
const SHEET_COLS: u32 = 6;
const SHEET_ROWS: u32 = 4;
const THUMB_W: u32 = 160;
const THUMB_H: u32 = 120;
/// Fraction of pixels that must be near black for an image to count as all black.
const BLACK_FRACTION: f64 = 0.995;
/// Script error text kept per message in the aggregate.
const MESSAGE_CHARS: usize = 160;

/// Settings for one sweep, from the command line.
pub struct Options {
    pub out: PathBuf,
    pub jobs: usize,
    pub size: (u32, u32),
    pub timeout: Duration,
    /// Only these areas, by ARE resref. Empty for every area of the campaign.
    pub only: Vec<String>,
}

/// The state every area shares: resources, the campaign and the one GPU device.
struct Shared {
    rm: Arc<ResMan>,
    names: Vec<(String, u16)>,
    campaign: Campaign,
    gfx: Mutex<Gfx>,
    size: (u32, u32),
}

struct Gfx {
    gpu: Gpu,
    renderer: Renderer,
}

/// What one area measured when it ran to the end.
struct Measured {
    load: Duration,
    render: Duration,
    creatures: usize,
    placeables: usize,
    waypoints: usize,
    draws: usize,
    /// Draws whose diffuse is not in the install (drawn grey, or magenta with ORIGINS_MAGENTA_MISSING).
    missing_diffuse_draws: usize,
    /// Draws of an untextured material, drawn black.
    black_draws: usize,
    /// Draws multiplied by a lightmap.
    lightmapped_draws: usize,
    /// Mean luma of the lightmap and diffuse textures a scene uses, averaged over the distinct textures.
    lightmap_luma: Option<f64>,
    diffuse_luma: Option<f64>,
    /// Triangles whose winding disagrees with their vertex normals, and all triangles.
    flipped_tris: usize,
    tris: usize,
    /// Bounds of the drawn geometry, min and max corners, in metres.
    bounds: [[f32; 3]; 2],
    textures: usize,
    scripts_run: u64,
    pending_events: usize,
    script_warnings: u64,
    script_errors: Vec<String>,
    unimplemented: BTreeMap<String, u64>,
    missing: Vec<String>,
    image: RgbaImage,
}

#[derive(Clone, Debug, PartialEq)]
enum Status {
    Ok,
    Failed(String),
    Panic(String),
    Timeout,
}

impl Status {
    fn label(&self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Failed(_) => "failed",
            Status::Panic(_) => "panic",
            Status::Timeout => "timeout",
        }
    }

    fn message(&self) -> &str {
        match self {
            Status::Ok => "",
            Status::Failed(m) | Status::Panic(m) => m,
            Status::Timeout => "no result within the time limit",
        }
    }
}

/// One area's line in the report.
struct AreaResult {
    name: String,
    environment: String,
    status: Status,
    load_ms: u64,
    render_ms: u64,
    creatures: usize,
    placeables: usize,
    waypoints: usize,
    draws: usize,
    missing_diffuse_draws: usize,
    black_draws: usize,
    lightmapped_draws: usize,
    lightmap_luma: Option<f64>,
    diffuse_luma: Option<f64>,
    flipped_tris: usize,
    tris: usize,
    bounds: [[f32; 3]; 2],
    textures: usize,
    scripts_run: u64,
    pending_events: usize,
    script_warnings: u64,
    script_errors: Vec<String>,
    unimplemented: BTreeMap<String, u64>,
    missing: Vec<String>,
    mean_luma: Option<f64>,
    dark_ratio: Option<f64>,
    png: Option<String>,
    image: Option<RgbaImage>,
}

impl AreaResult {
    fn bare(name: &str, environment: &str, status: Status) -> AreaResult {
        AreaResult {
            name: name.to_owned(),
            environment: environment.to_owned(),
            status,
            load_ms: 0,
            render_ms: 0,
            creatures: 0,
            placeables: 0,
            waypoints: 0,
            draws: 0,
            missing_diffuse_draws: 0,
            black_draws: 0,
            lightmapped_draws: 0,
            lightmap_luma: None,
            diffuse_luma: None,
            flipped_tris: 0,
            tris: 0,
            bounds: [[0.0; 3]; 2],
            textures: 0,
            scripts_run: 0,
            pending_events: 0,
            script_warnings: 0,
            script_errors: Vec::new(),
            unimplemented: BTreeMap::new(),
            missing: Vec::new(),
            mean_luma: None,
            dark_ratio: None,
            png: None,
            image: None,
        }
    }

    fn measured(name: &str, environment: &str, m: Measured) -> AreaResult {
        let (mean_luma, dark_ratio) = image_stats(&m.image);
        AreaResult {
            load_ms: millis(m.load),
            render_ms: millis(m.render),
            creatures: m.creatures,
            placeables: m.placeables,
            waypoints: m.waypoints,
            draws: m.draws,
            missing_diffuse_draws: m.missing_diffuse_draws,
            black_draws: m.black_draws,
            lightmapped_draws: m.lightmapped_draws,
            lightmap_luma: m.lightmap_luma,
            diffuse_luma: m.diffuse_luma,
            flipped_tris: m.flipped_tris,
            tris: m.tris,
            bounds: m.bounds,
            textures: m.textures,
            scripts_run: m.scripts_run,
            pending_events: m.pending_events,
            script_warnings: m.script_warnings,
            script_errors: m.script_errors,
            unimplemented: m.unimplemented,
            missing: m.missing,
            mean_luma: Some(mean_luma),
            dark_ratio: Some(dark_ratio),
            image: Some(m.image),
            ..AreaResult::bare(name, environment, Status::Ok)
        }
    }

    fn is_black(&self) -> bool {
        self.dark_ratio.is_some_and(|r| r >= BLACK_FRACTION)
    }
}

fn millis(d: Duration) -> u64 {
    d.as_millis().try_into().unwrap_or(u64::MAX)
}

/// The mean luma (0..255) of an image, and the fraction of pixels that are near black.
fn image_stats(image: &RgbaImage) -> (f64, f64) {
    let total = image.pixels().len().max(1) as f64;
    let mut luma = 0.0;
    let mut dark = 0usize;
    for p in image.pixels() {
        let [r, g, b, _] = p.0;
        luma += 0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b);
        if r.max(g).max(b) < 12 {
            dark += 1;
        }
    }
    (luma / total, dark as f64 / total)
}

/// The areas to sweep, in campaign tree order, as (ARE resref, environment). Each resref once.
fn select_areas(campaign: &Campaign, only: &[String]) -> Result<Vec<(String, String)>> {
    let mut seen = HashSet::default();
    let mut areas = Vec::new();
    for node in campaign.areas() {
        if !seen.insert(node.area.to_ascii_lowercase()) {
            continue;
        }
        if !only.is_empty() && !only.iter().any(|o| o.eq_ignore_ascii_case(&node.area)) {
            continue;
        }
        areas.push((node.area.clone(), node.environment.clone()));
    }
    for wanted in only {
        if !areas
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(wanted))
        {
            bail!("no area {wanted} in campaign {}", campaign.uid);
        }
    }
    Ok(areas)
}

/// The sweep of one campaign: every area, then the report files.
pub fn run(
    rm: Arc<ResMan>,
    names: Vec<(String, u16)>,
    campaign: Campaign,
    options: Options,
) -> Result<()> {
    let areas = select_areas(&campaign, &options.only)?;
    if areas.is_empty() {
        bail!("no areas to sweep");
    }
    std::fs::create_dir_all(options.out.join("areas"))
        .with_context(|| format!("creating {}", options.out.display()))?;

    let gpu = gpu::headless().context("the sweep needs a GPU adapter")?;
    let renderer = Renderer::new(&gpu, gpu::OFFSCREEN_FORMAT);
    let shared = Arc::new(Shared {
        rm,
        names,
        campaign,
        gfx: Mutex::new(Gfx { gpu, renderer }),
        size: options.size,
    });

    let started = Instant::now();
    let total = areas.len();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let jobs = options.jobs.clamp(1, total);
    let mut indexed: Vec<(usize, AreaResult)> = thread::scope(|scope| {
        let lanes: Vec<_> = (0..jobs)
            .map(|_| {
                scope.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        if i >= total {
                            break;
                        }
                        let (name, environment) = &areas[i];
                        let result = run_one(&shared, name, environment, options.timeout);
                        let n = done.fetch_add(1, Ordering::SeqCst) + 1;
                        println!(
                            "[{n:>3}/{total}] {:<28} {:<8} load {:>6} ms  render {:>5} ms  draws {:>4}  missing {:>3}  script errors {}",
                            result.name,
                            result.status.label(),
                            result.load_ms,
                            result.render_ms,
                            result.draws,
                            result.missing.len(),
                            result.script_errors.len(),
                        );
                        out.push((i, result));
                    }
                    out
                })
            })
            .collect();
        lanes
            .into_iter()
            .flat_map(|lane| lane.join().expect("a sweep lane panicked"))
            .collect()
    });
    indexed.sort_by_key(|(i, _)| *i);
    let mut results: Vec<AreaResult> = indexed.into_iter().map(|(_, r)| r).collect();

    for result in &mut results {
        if let Some(image) = &result.image {
            let file = format!("areas/{}.png", result.name);
            image
                .save(options.out.join(&file))
                .with_context(|| format!("writing {file}"))?;
            result.png = Some(file);
        }
    }
    let sheets = contact_sheets(&options.out, &results)?;
    let elapsed = started.elapsed();
    let report = Report {
        results: &results,
        sheets: &sheets,
        size: options.size,
        jobs,
        elapsed,
        campaign: &shared.campaign.uid,
    };
    std::fs::write(options.out.join("report.md"), report.markdown())
        .context("writing report.md")?;
    std::fs::write(options.out.join("report.json"), report.json().render())
        .context("writing report.json")?;

    let failed = results.iter().filter(|r| r.status != Status::Ok).count();
    println!(
        "swept {total} areas in {:.1} s: {} ok, {failed} not ok; report in {}",
        elapsed.as_secs_f64(),
        total - failed,
        options.out.join("report.md").display()
    );
    Ok(())
}

/// Run one area on its own thread, and wait at most `timeout` for it.
fn run_one(shared: &Arc<Shared>, name: &str, environment: &str, timeout: Duration) -> AreaResult {
    let (tx, rx) = mpsc::channel();
    let worker = Arc::clone(shared);
    let (area, env) = (name.to_owned(), environment.to_owned());
    let spawned = thread::Builder::new()
        .name(format!("area {name}"))
        .stack_size(WORKER_STACK)
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| sweep_one(&worker, &area, &env)));
            // The receiver is gone after a timeout, which is fine: the result is dropped.
            let _ = tx.send(outcome);
        });
    if let Err(e) = spawned {
        return AreaResult::bare(
            name,
            environment,
            Status::Failed(format!("cannot start a thread: {e}")),
        );
    }
    match rx.recv_timeout(timeout) {
        Ok(Ok(Ok(measured))) => AreaResult::measured(name, environment, measured),
        Ok(Ok(Err(e))) => AreaResult::bare(name, environment, Status::Failed(format!("{e:#}"))),
        Ok(Err(payload)) => AreaResult::bare(
            name,
            environment,
            Status::Panic(panic_text(payload.as_ref())),
        ),
        // The thread keeps running; the sweep moves on and the process exit ends it.
        Err(mpsc::RecvTimeoutError::Timeout) => {
            AreaResult::bare(name, environment, Status::Timeout)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => AreaResult::bare(
            name,
            environment,
            Status::Panic("the worker ended without a result".into()),
        ),
    }
}

fn panic_text(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        format!("panic: {s}")
    } else if let Some(s) = payload.downcast_ref::<String>() {
        format!("panic: {s}")
    } else {
        "panic with a non-text payload".to_owned()
    }
}

/// Load one area, enter it, build its scene and draw it. Runs on the area's own thread.
fn sweep_one(sh: &Shared, name: &str, environment: &str) -> Result<Measured> {
    let started = Instant::now();
    let mut world = World::new(sh.rm.clone());
    world.set_resource_names(&sh.names);
    world.load_module(&sh.campaign)?;
    let pc = world.create_fake_pc();
    world.enter_module(pc);

    let area =
        load_area(&sh.rm, name, environment).with_context(|| format!("loading area {name}"))?;
    world.enter_area(&area)?;
    let built = area_scene::build_area(&sh.rm, &area)?;
    let load = started.elapsed();

    let BuiltScene {
        scene,
        backgrounds,
        warnings,
        ..
    } = built;
    let mut camera = Camera::frame(&scene.bounds, 35.0, 20.0, 1.0);
    let sky_radius = camera.far * 0.8;
    let sky = Sky::all(&scene, &backgrounds, sky_radius);
    let mut host = Game {
        world,
        sky,
        audio: None,
        intro: None,
        face: None,
        vfx: None,
    };

    let render_started = Instant::now();
    let (width, height) = sh.size;
    let image = {
        let gfx = sh
            .gfx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        render_frames(&mut host, &gfx, &scene, &mut camera, width, height)?
    };
    let render = render_started.elapsed();

    let stats = host.world.stats();
    Ok(Measured {
        load,
        render,
        creatures: area.creatures.len(),
        placeables: area.placeables.len(),
        waypoints: area.waypoints.len(),
        draws: scene.draws.len(),
        missing_diffuse_draws: scene
            .draws
            .iter()
            .filter(|d| d.diffuse == MISSING_TEXTURE || d.diffuse == GREY_TEXTURE)
            .count(),
        black_draws: scene
            .draws
            .iter()
            .filter(|d| d.diffuse == BLACK_TEXTURE)
            .count(),
        lightmapped_draws: scene.draws.iter().filter(|d| d.lightmap.is_some()).count(),
        lightmap_luma: mean_luma_of(&scene, scene.draws.iter().filter_map(|d| d.lightmap)),
        diffuse_luma: mean_luma_of(&scene, scene.draws.iter().map(|d| d.diffuse)),
        flipped_tris: scene.draws.iter().map(flipped_triangles).sum(),
        tris: scene.draws.iter().map(|d| d.indices.len() / 3).sum(),
        bounds: [scene.bounds.min.into(), scene.bounds.max.into()],
        textures: scene.textures.len(),
        scripts_run: stats.scripts.values().sum(),
        pending_events: host.world.pending_events(),
        script_warnings: stats.warnings,
        script_errors: stats.errors.clone(),
        unimplemented: stats.unimplemented.clone(),
        missing: warnings,
        image,
    })
}

/// Draw `FRAMES` frames of `scene` and return the last one. The world ticks in each frame, as in
/// the offscreen run of `main`.
fn render_frames(
    host: &mut Game,
    gfx: &Gfx,
    scene: &Scene,
    camera: &mut Camera,
    width: u32,
    height: u32,
) -> Result<RgbaImage> {
    let uploaded = gfx.renderer.upload(&gfx.gpu, scene);
    let aspect = width as f32 / height as f32;
    let mut image = None;
    for frame in 0..FRAMES {
        let time = FrameTime {
            dt: if frame == 0 { 0.0 } else { 1.0 / OFFSCREEN_FPS },
            elapsed: frame as f32 / OFFSCREEN_FPS,
        };
        let live = Live {
            gpu: &gfx.gpu,
            renderer: &gfx.renderer,
            scene: &uploaded,
        };
        host.update(time, scene, camera, &live);
        image = Some(gfx.renderer.render_offscreen(
            &gfx.gpu,
            &uploaded,
            camera.view_proj(aspect),
            width,
            height,
        )?);
    }
    image.context("no frames rendered")
}

/// Thumbnail sheets of `SHEET_COLS` x `SHEET_ROWS` areas, in report order. A red border marks a
/// failed area, blue an all-black image, and orange an area with no draws.
fn contact_sheets(out: &Path, results: &[AreaResult]) -> Result<Vec<String>> {
    let per_sheet = (SHEET_COLS * SHEET_ROWS) as usize;
    let mut files = Vec::new();
    for (sheet, chunk) in results.chunks(per_sheet).enumerate() {
        let mut canvas = RgbaImage::from_pixel(
            SHEET_COLS * THUMB_W,
            SHEET_ROWS * THUMB_H,
            Rgba([24, 24, 24, 255]),
        );
        for (slot, result) in chunk.iter().enumerate() {
            let x = (slot as u32 % SHEET_COLS) * THUMB_W;
            let y = (slot as u32 / SHEET_COLS) * THUMB_H;
            let mut tile = match &result.image {
                Some(image) => {
                    imageops::resize(image, THUMB_W, THUMB_H, imageops::FilterType::Triangle)
                }
                None => RgbaImage::from_pixel(THUMB_W, THUMB_H, Rgba([70, 70, 70, 255])),
            };
            let border = if result.status != Status::Ok {
                Some([220, 40, 40, 255])
            } else if result.is_black() {
                Some([40, 90, 230, 255])
            } else if result.draws == 0 {
                Some([240, 150, 30, 255])
            } else {
                None
            };
            if let Some(color) = border {
                draw_border(&mut tile, Rgba(color), 4);
            }
            imageops::replace(&mut canvas, &tile, i64::from(x), i64::from(y));
        }
        let file = format!("contact-{:02}.png", sheet + 1);
        canvas
            .save(out.join(&file))
            .with_context(|| format!("writing {file}"))?;
        files.push(file);
    }
    Ok(files)
}

fn draw_border(image: &mut RgbaImage, color: Rgba<u8>, width: u32) {
    let (w, h) = image.dimensions();
    for y in 0..h {
        for x in 0..w {
            if x < width || y < width || x >= w - width || y >= h - width {
                image.put_pixel(x, y, color);
            }
        }
    }
}

/// Mean luma of the distinct textures `indices` name, or `None` if there are none.
fn mean_luma_of(scene: &Scene, indices: impl Iterator<Item = usize>) -> Option<f64> {
    let distinct: BTreeSet<usize> = indices.collect();
    let lumas: Vec<f64> = distinct
        .into_iter()
        .map(|i| {
            let pixels = scene.textures[i].pixels();
            let total = (pixels.len() / 4).max(1) as f64;
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| {
                    0.299 * f64::from(p[0]) + 0.587 * f64::from(p[1]) + 0.114 * f64::from(p[2])
                })
                .sum::<f64>()
                / total
        })
        .collect();
    (!lumas.is_empty()).then(|| lumas.iter().sum::<f64>() / lumas.len() as f64)
}

/// The triangles of `draw` whose winding (counter-clockwise front face) disagrees with the
/// normals of their vertices. A front face that points away from its normal is culled when it
/// faces the camera, so a large count means the mesh looks hollow or missing from one side.
fn flipped_triangles(draw: &viewer::scene::Draw) -> usize {
    draw.indices
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|tri| {
            let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| draw.vertices[usize::from(i)]);
            let p = |v: viewer::scene::Vertex| glam::Vec3::from(v.position);
            let n = glam::Vec3::from(a.normal)
                + glam::Vec3::from(b.normal)
                + glam::Vec3::from(c.normal);
            (p(b) - p(a)).cross(p(c) - p(a)).dot(n) < 0.0
        })
        .count()
}

/// The key a missing resource is counted under: the warning up to its first colon, such as
/// `texture arl_wall_01` or `model plc_chest`.
fn missing_key(warning: &str) -> String {
    match warning.split_once(':') {
        Some((head, _)) => head.trim().to_owned(),
        None => warning.trim().to_owned(),
    }
}

/// The message of a script error, cut to `MESSAGE_CHARS` characters.
fn short_message(message: &str) -> String {
    message.chars().take(MESSAGE_CHARS).collect()
}

/// The aggregate report, as markdown and as JSON.
struct Report<'a> {
    results: &'a [AreaResult],
    sheets: &'a [String],
    size: (u32, u32),
    jobs: usize,
    elapsed: Duration,
    campaign: &'a str,
}

/// Count of areas per resource key, and the first warning seen for each key.
fn top_missing(results: &[AreaResult]) -> Vec<(String, usize, String)> {
    let mut counts: HashMap<String, (usize, String)> = HashMap::default();
    for result in results {
        let mut seen = HashSet::default();
        for warning in &result.missing {
            let key = missing_key(warning);
            if seen.insert(key.clone()) {
                let entry = counts.entry(key).or_insert((0, warning.clone()));
                entry.0 += 1;
            }
        }
    }
    let mut rows: Vec<(String, usize, String)> = counts
        .into_iter()
        .map(|(key, (count, example))| (key, count, example))
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

/// Count of occurrences per script error message (cut short), most frequent first.
fn top_script_errors(results: &[AreaResult]) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::default();
    for result in results {
        for error in &result.script_errors {
            *counts.entry(short_message(error)).or_default() += 1;
        }
    }
    let mut rows: Vec<(String, usize)> = counts.into_iter().collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

fn unimplemented_totals(results: &[AreaResult]) -> Vec<(String, u64)> {
    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    for result in results {
        for (name, count) in &result.unimplemented {
            *totals.entry(name.clone()).or_default() += count;
        }
    }
    let mut rows: Vec<(String, u64)> = totals.into_iter().collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

/// Area names sorted by total time, slowest first.
fn slowest(results: &[AreaResult]) -> Vec<&AreaResult> {
    let mut rows: Vec<&AreaResult> = results.iter().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.load_ms + r.render_ms));
    rows
}

/// A cell of a markdown table, kept on one line.
fn cell(text: &str) -> String {
    text.replace(['|', '\n', '\r'], " ")
}

impl Report<'_> {
    fn count(&self, label: &str) -> usize {
        self.results
            .iter()
            .filter(|r| r.status.label() == label)
            .count()
    }

    fn markdown(&self) -> String {
        const TOP: usize = 25;
        let mut md = String::new();
        let total = self.results.len();
        let ok = self.count("ok");
        let _ = writeln!(md, "# Area sweep: {}\n", self.campaign);
        let _ = writeln!(
            md,
            "{total} areas at {}x{}, {} jobs, {:.1} s. ok {ok}, failed {}, panic {}, timeout {}.\n",
            self.size.0,
            self.size.1,
            self.jobs,
            self.elapsed.as_secs_f64(),
            self.count("failed"),
            self.count("panic"),
            self.count("timeout"),
        );
        let draws: usize = self.results.iter().map(|r| r.draws).sum();
        let _ = writeln!(
            md,
            "{draws} draws in total. Contact sheets: {}.\n",
            self.sheets.join(", ")
        );

        md.push_str("## Not ok\n\n| area | status | message |\n|---|---|---|\n");
        for r in self.results.iter().filter(|r| r.status != Status::Ok) {
            let _ = writeln!(
                md,
                "| {} | {} | {} |",
                r.name,
                r.status.label(),
                cell(r.status.message())
            );
        }

        md.push_str(
            "\n## Most missing resources\n\n| resource | areas | example |\n|---|---|---|\n",
        );
        for (key, count, example) in top_missing(self.results).into_iter().take(TOP) {
            let _ = writeln!(md, "| {} | {count} | {} |", cell(&key), cell(&example));
        }

        md.push_str("\n## Most frequent script errors\n\n| count | message |\n|---|---|\n");
        for (message, count) in top_script_errors(self.results).into_iter().take(TOP) {
            let _ = writeln!(md, "| {count} | {} |", cell(&message));
        }

        md.push_str("\n## Unimplemented routines\n\n| routine | calls |\n|---|---|\n");
        for (name, count) in unimplemented_totals(self.results).into_iter().take(TOP) {
            let _ = writeln!(md, "| {} | {count} |", cell(&name));
        }

        md.push_str("\n## Areas with no draws\n\n");
        let no_draws: Vec<&str> = self
            .results
            .iter()
            .filter(|r| r.draws == 0)
            .map(|r| r.name.as_str())
            .collect();
        md.push_str(&if no_draws.is_empty() {
            "none\n".to_owned()
        } else {
            format!("{}\n", no_draws.join(", "))
        });

        md.push_str("\n## All-black images\n\n");
        let black: Vec<&str> = self
            .results
            .iter()
            .filter(|r| r.is_black())
            .map(|r| r.name.as_str())
            .collect();
        md.push_str(&if black.is_empty() {
            "none\n".to_owned()
        } else {
            format!("{}\n", black.join(", "))
        });

        md.push_str(
            "\n## Slowest areas\n\n| area | load ms | render ms | status |\n|---|---|---|---|\n",
        );
        for r in slowest(self.results).into_iter().take(10) {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} |",
                r.name,
                r.load_ms,
                r.render_ms,
                r.status.label()
            );
        }

        md.push_str("\n## Every area\n\n| area | environment | status | load ms | render ms | creatures | placeables | waypoints | draws | missing_diffuse | black | flipped % | textures | missing | script errors | mean luma | dark | png |\n");
        md.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
        for r in self.results {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                r.name,
                cell(&r.environment),
                r.status.label(),
                r.load_ms,
                r.render_ms,
                r.creatures,
                r.placeables,
                r.waypoints,
                r.draws,
                r.missing_diffuse_draws,
                r.black_draws,
                if r.tris == 0 { "-".to_owned() } else { format!("{:.0}", 100.0 * r.flipped_tris as f64 / r.tris as f64) },
                r.textures,
                r.missing.len(),
                r.script_errors.len(),
                r.mean_luma.map_or("-".to_owned(), |v| format!("{v:.1}")),
                if r.is_black() { "black" } else { "" },
                r.png.as_deref().unwrap_or("-"),
            );
        }
        md
    }

    fn json(&self) -> Json {
        let areas = self
            .results
            .iter()
            .map(|r| {
                Json::Obj(vec![
                    ("name", Json::from(r.name.as_str())),
                    ("environment", Json::from(r.environment.as_str())),
                    ("status", Json::from(r.status.label())),
                    ("message", Json::from(r.status.message())),
                    ("load_ms", Json::from(r.load_ms)),
                    ("render_ms", Json::from(r.render_ms)),
                    ("creatures", Json::from(r.creatures)),
                    ("placeables", Json::from(r.placeables)),
                    ("waypoints", Json::from(r.waypoints)),
                    ("draws", Json::from(r.draws)),
                    ("missing_diffuse_draws", Json::from(r.missing_diffuse_draws)),
                    ("black_draws", Json::from(r.black_draws)),
                    ("lightmapped_draws", Json::from(r.lightmapped_draws)),
                    (
                        "lightmap_luma",
                        r.lightmap_luma.map_or(Json::Null, Json::Float),
                    ),
                    (
                        "diffuse_luma",
                        r.diffuse_luma.map_or(Json::Null, Json::Float),
                    ),
                    ("flipped_tris", Json::from(r.flipped_tris)),
                    ("tris", Json::from(r.tris)),
                    (
                        "bounds_min",
                        Json::Arr(
                            r.bounds[0]
                                .iter()
                                .map(|v| Json::Float(f64::from(*v)))
                                .collect(),
                        ),
                    ),
                    (
                        "bounds_max",
                        Json::Arr(
                            r.bounds[1]
                                .iter()
                                .map(|v| Json::Float(f64::from(*v)))
                                .collect(),
                        ),
                    ),
                    ("textures", Json::from(r.textures)),
                    ("scripts_run", Json::from(r.scripts_run)),
                    ("pending_events", Json::from(r.pending_events)),
                    ("script_warnings", Json::from(r.script_warnings)),
                    (
                        "script_errors",
                        Json::Arr(
                            r.script_errors
                                .iter()
                                .map(|e| Json::from(e.as_str()))
                                .collect(),
                        ),
                    ),
                    (
                        "unimplemented",
                        Json::Arr(
                            r.unimplemented
                                .iter()
                                .map(|(k, v)| {
                                    Json::Obj(vec![
                                        ("routine", Json::from(k.as_str())),
                                        ("calls", Json::from(*v)),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                    (
                        "missing",
                        Json::Arr(r.missing.iter().map(|m| Json::from(m.as_str())).collect()),
                    ),
                    ("mean_luma", r.mean_luma.map_or(Json::Null, Json::Float)),
                    ("all_black", Json::Bool(r.is_black())),
                    ("png", r.png.as_deref().map_or(Json::Null, Json::from)),
                ])
            })
            .collect();
        let missing = top_missing(self.results)
            .into_iter()
            .map(|(key, count, example)| {
                Json::Obj(vec![
                    ("resource", Json::from(key.as_str())),
                    ("areas", Json::from(count)),
                    ("example", Json::from(example.as_str())),
                ])
            })
            .collect();
        let errors = top_script_errors(self.results)
            .into_iter()
            .map(|(message, count)| {
                Json::Obj(vec![
                    ("message", Json::from(message.as_str())),
                    ("count", Json::from(count)),
                ])
            })
            .collect();
        let names = |rows: Vec<&AreaResult>| {
            Json::Arr(
                rows.into_iter()
                    .map(|r| Json::from(r.name.as_str()))
                    .collect(),
            )
        };
        Json::Obj(vec![
            ("campaign", Json::from(self.campaign)),
            ("total", Json::from(self.results.len())),
            ("ok", Json::from(self.count("ok"))),
            ("failed", Json::from(self.count("failed"))),
            ("panic", Json::from(self.count("panic"))),
            ("timeout", Json::from(self.count("timeout"))),
            ("elapsed_ms", Json::from(millis(self.elapsed))),
            (
                "size",
                Json::Arr(vec![Json::from(self.size.0), Json::from(self.size.1)]),
            ),
            ("jobs", Json::from(self.jobs)),
            (
                "sheets",
                Json::Arr(self.sheets.iter().map(|s| Json::from(s.as_str())).collect()),
            ),
            ("top_missing", Json::Arr(missing)),
            ("top_script_errors", Json::Arr(errors)),
            (
                "no_draws",
                names(self.results.iter().filter(|r| r.draws == 0).collect()),
            ),
            (
                "all_black",
                names(self.results.iter().filter(|r| r.is_black()).collect()),
            ),
            (
                "slowest",
                Json::Arr(
                    slowest(self.results)
                        .into_iter()
                        .take(10)
                        .map(|r| {
                            Json::Obj(vec![
                                ("name", Json::from(r.name.as_str())),
                                ("ms", Json::from(r.load_ms + r.render_ms)),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("areas", Json::Arr(areas)),
        ])
    }
}

/// A JSON value, written without a serializer dependency.
enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(&'static str, Json)>),
}

impl Json {
    fn render(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out.push('\n');
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(i) => {
                let _ = write!(out, "{i}");
            }
            Json::Float(f) if f.is_finite() => {
                let _ = write!(out, "{f:.3}");
            }
            Json::Float(_) => out.push_str("null"),
            Json::Str(s) => write_string(out, s),
            Json::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Json::Obj(fields) => {
                out.push('{');
                for (i, (key, value)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_string(out, key);
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl From<&str> for Json {
    fn from(s: &str) -> Json {
        Json::Str(s.to_owned())
    }
}

impl From<String> for Json {
    fn from(s: String) -> Json {
        Json::Str(s)
    }
}

impl From<bool> for Json {
    fn from(b: bool) -> Json {
        Json::Bool(b)
    }
}

impl From<usize> for Json {
    fn from(n: usize) -> Json {
        Json::Int(n as i64)
    }
}

impl From<u64> for Json {
    fn from(n: u64) -> Json {
        Json::Int(n as i64)
    }
}

impl From<u32> for Json {
    fn from(n: u32) -> Json {
        Json::Int(i64::from(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_keys_cut_at_the_first_colon() {
        assert_eq!(
            missing_key("texture arl_wall_01: reading"),
            "texture arl_wall_01"
        );
        assert_eq!(missing_key("room a_b: no layout"), "room a_b");
        assert_eq!(missing_key("plain"), "plain");
    }

    #[test]
    fn json_strings_are_escaped() {
        let value = Json::Obj(vec![("k", Json::from("a\"b\\c\nd\u{1}"))]);
        assert_eq!(value.render(), "{\"k\":\"a\\\"b\\\\c\\nd\\u0001\"}\n");
        assert_eq!(Json::Float(f64::NAN).render(), "null\n");
    }

    #[test]
    fn dark_images_are_black() {
        let black = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
        let (_, dark) = image_stats(&black);
        assert!(dark >= BLACK_FRACTION);
        let clear = RgbaImage::from_pixel(4, 4, Rgba([23, 26, 31, 255]));
        assert_eq!(image_stats(&clear).1, 0.0);
    }
}
