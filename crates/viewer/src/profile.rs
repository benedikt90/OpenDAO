//! Wall-clock time per phase of a run, for `--profile`. Off by default, when a phase costs one
//! atomic load. Phases are named by the code that times them, and [`report`] prints the total
//! and the per-frame time of each.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static ENABLED: AtomicBool = AtomicBool::new(false);
/// Each phase's name, total time and number of runs, in the order they first ran.
static PHASES: Mutex<Vec<(&'static str, Duration, u32)>> = Mutex::new(Vec::new());

/// Start collecting phase times.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

/// Whether phase times are being collected.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Run `f`, adding its time to the phase `name` when profiling is on.
pub fn time<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
    if !enabled() {
        return f();
    }
    let started = Instant::now();
    let value = f();
    add(name, started.elapsed());
    value
}

/// Add `elapsed` to the phase `name`.
pub fn add(name: &'static str, elapsed: Duration) {
    if !enabled() {
        return;
    }
    let mut phases = PHASES.lock().unwrap_or_else(|e| e.into_inner());
    match phases.iter_mut().find(|p| p.0 == name) {
        Some(p) => {
            p.1 += elapsed;
            p.2 += 1;
        }
        None => phases.push((name, elapsed, 1)),
    }
}

/// Count `n` events under the name `name`, as a phase that takes no time.
pub fn count(name: &'static str, n: u32) {
    if !enabled() {
        return;
    }
    let mut phases = PHASES.lock().unwrap_or_else(|e| e.into_inner());
    match phases.iter_mut().find(|p| p.0 == name) {
        Some(p) => p.2 += n,
        None => phases.push((name, Duration::ZERO, n)),
    }
}

/// The phases as lines of total ms and ms per frame over `frames` frames. Empty when profiling
/// is off.
pub fn report(frames: u32) -> String {
    if !enabled() {
        return String::new();
    }
    let phases = PHASES.lock().unwrap_or_else(|e| e.into_inner());
    let frames = f64::from(frames.max(1));
    let mut out = String::from("profile (ms):\n");
    for (name, total, runs) in phases.iter() {
        let ms = total.as_secs_f64() * 1000.0;
        out.push_str(&format!(
            "  {name:<22} {ms:>9.1} total {:>8.2} per frame  ({runs} runs)\n",
            ms / frames
        ));
    }
    out
}

/// The phases since the last call, as [`report`] lists them over `frames` frames, and clears
/// them. Empty when profiling is off.
pub fn take_report(frames: u32) -> String {
    let text = report(frames);
    PHASES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    text
}

/// The frame times of the window or a scripted run: the interval between frames (their rate)
/// and the CPU time of each frame, summarised every [`SUMMARY_PERIOD`].
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// Frames in the period.
    pub frames: u32,
    /// Frames per second over the period.
    pub fps: f64,
    /// The interval between frame starts, in ms: average, 95th and 99th percentile.
    pub interval: [f64; 3],
    /// The CPU time of a frame, in ms: average, 95th and 99th percentile.
    pub cpu: [f64; 3],
}

/// How often [`frame_end`] returns a [`Summary`].
pub const SUMMARY_PERIOD: Duration = Duration::from_secs(2);

/// The frame stats: the start of the last frame, and the samples of the current period.
struct Frames {
    last_begin: Option<Instant>,
    period_start: Option<Instant>,
    intervals: Vec<f64>,
    cpu: Vec<f64>,
    /// The interval of the frame that began last (for `ORIGINS_FRAME_TIMES`).
    last_interval: f64,
}

static FRAMES: Mutex<Frames> = Mutex::new(Frames {
    last_begin: None,
    period_start: None,
    intervals: Vec::new(),
    cpu: Vec::new(),
    last_interval: 0.0,
});

/// The GPU times of the frame in progress: the main pass, sun shadows, and local shadows.
/// Set by the renderer when it reads its timestamps ([`set_gpu`]), and taken by [`frame_end`].
static GPU_LAST: Mutex<Option<(f64, Option<f64>, Option<f64>)>> = Mutex::new(None);

/// The first frame's start: the origin of the times in `ORIGINS_FRAME_TIMES`.
static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// The file of `ORIGINS_FRAME_TIMES` (opened on first use). One line per frame: the time since the
/// first frame (s), the frame's interval (ms), its CPU time (ms), and the GPU times of the main
/// pass, sun-shadow casters, and local-shadow passes (ms, -1 when not read). The local-shadow
/// time is the sixth column. A harness aid; it turns the stats on.
static TIMES: std::sync::OnceLock<Option<Mutex<std::fs::File>>> = std::sync::OnceLock::new();

fn times_file() -> Option<&'static Mutex<std::fs::File>> {
    TIMES
        .get_or_init(|| {
            let path = std::env::var_os("ORIGINS_FRAME_TIMES").filter(|p| !p.is_empty())?;
            std::fs::File::create(path).ok().map(Mutex::new)
        })
        .as_ref()
}

/// Whether the frame stats are kept: the frame log, the window's F3, or a frame-times file.
fn recording() -> bool {
    logging() || shown() || times_file().is_some()
}

/// Record the GPU times of the frame in progress, in ms: the main pass and, when it ran, the
/// sun and local shadow casters.
pub fn set_gpu(main: f64, shadow: Option<f64>, local: Option<f64>) {
    if let Ok(mut last) = GPU_LAST.lock() {
        *last = Some((main, shadow, local));
    }
}
/// Whether the stats print to stderr: `ORIGINS_FRAME_LOG` set and not 0 (cached on first use).
static LOGGING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
/// Whether the stats are shown in the window's title (toggled by F3).
static SHOWN: AtomicBool = AtomicBool::new(false);
static FRAME_DRAWS: AtomicU32 = AtomicU32::new(0);
static FRAME_SKINNED: AtomicU32 = AtomicU32::new(0);

pub fn count_frame_draws(draws: u32, skinned: u32) {
    if shown() {
        FRAME_DRAWS.fetch_add(draws, Ordering::Relaxed);
        FRAME_SKINNED.fetch_add(skinned, Ordering::Relaxed);
    }
}

pub fn frame_draws() -> (u32, u32) {
    (FRAME_DRAWS.load(Ordering::Relaxed), FRAME_SKINNED.load(Ordering::Relaxed))
}

/// Whether the stats print to stderr. Turns the phase times on, which print with them.
pub fn logging() -> bool {
    *LOGGING.get_or_init(|| {
        let on = std::env::var_os("ORIGINS_FRAME_LOG").is_some_and(|v| !v.is_empty() && v != "0");
        if on {
            enable();
        }
        on
    })
}

/// Whether the stats are shown (see [`toggle_shown`]).
pub fn shown() -> bool {
    SHOWN.load(Ordering::Relaxed)
}

/// Show or hide the stats (the window's F3). The panel is independent of phase profiling.
pub fn toggle_shown() -> bool {
    let on = !shown();
    if on && !logging() && times_file().is_none() {
        let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
        frames.last_begin = None;
        frames.period_start = None;
        frames.intervals.clear();
        frames.cpu.clear();
    }
    SHOWN.store(on, Ordering::Relaxed);
    on
}

/// The start of a frame. Its interval since the previous start is recorded.
pub fn frame_begin() -> Instant {
    let now = Instant::now();
    if !recording() {
        return now;
    }
    if shown() {
        FRAME_DRAWS.store(0, Ordering::Relaxed);
        FRAME_SKINNED.store(0, Ordering::Relaxed);
    }
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(last) = frames.last_begin {
        let interval = (now - last).as_secs_f64() * 1000.0;
        frames.intervals.push(interval);
        frames.last_interval = interval;
    }
    frames.last_begin = Some(now);
    now
}

/// The end of a frame that began at `begin`: its CPU time is recorded. Once per
/// [`SUMMARY_PERIOD`] it returns the period's [`Summary`]; the caller prints or shows it, with
/// [`take_report`] for the phases.
pub fn frame_end(begin: Instant) -> Option<Summary> {
    if !recording() {
        return None;
    }
    let now = Instant::now();
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    let cpu = (now - begin).as_secs_f64() * 1000.0;
    frames.cpu.push(cpu);
    if let Some(file) = times_file() {
        let origin = *ORIGIN.get_or_init(|| begin);
        let gpu = GPU_LAST.lock().ok().and_then(|mut g| g.take());
        let (main, shadow, local) = gpu.map_or((-1.0, -1.0, -1.0), |(m, s, l)| (m, s.unwrap_or(-1.0), l.unwrap_or(-1.0)));
        let line = format!(
            "{:.3} {:.3} {:.3} {:.3} {:.3} {:.3}\n",
            (begin - origin).as_secs_f64(),
            frames.last_interval,
            cpu,
            main,
            shadow,
            local
        );
        if let Ok(mut f) = file.lock() {
            use std::io::Write;
            let _ = f.write_all(line.as_bytes());
        }
    }
    let start = *frames.period_start.get_or_insert(now);
    let elapsed = now - start;
    if elapsed < SUMMARY_PERIOD {
        return None;
    }
    let count = frames.cpu.len() as u32;
    let summary = Summary {
        frames: count,
        fps: f64::from(count) / elapsed.as_secs_f64(),
        interval: percentiles(&mut frames.intervals),
        cpu: percentiles(&mut frames.cpu),
    };
    frames.intervals.clear();
    frames.cpu.clear();
    frames.period_start = Some(now);
    Some(summary)
}

/// The average, 95th and 99th percentile of `values` (in ms), which are sorted in place.
fn percentiles(values: &mut [f64]) -> [f64; 3] {
    if values.is_empty() {
        return [0.0; 3];
    }
    values.sort_by(f64::total_cmp);
    let at = |p: f64| values[((values.len() - 1) as f64 * p).round() as usize];
    let avg = values.iter().sum::<f64>() / values.len() as f64;
    [avg, at(0.95), at(0.99)]
}

impl Summary {
    /// The window title with the stats: the frame rate, the interval and the CPU time of a frame.
    pub fn title(&self) -> String {
        format!(
            "origins_engine  {:.1} fps  {:.1} ms (p95 {:.1})  cpu {:.1} ms (p95 {:.1}, p99 {:.1})",
            self.fps, self.interval[0], self.interval[1], self.cpu[0], self.cpu[1], self.cpu[2]
        )
    }

    /// The summary as the stderr lines of `ORIGINS_FRAME_LOG`, with the phases of the period.
    pub fn log(&self, phases: &str) -> String {
        format!(
            "[frame] {} frames, {:.1} fps; interval avg {:.2} p95 {:.2} p99 {:.2} ms; cpu avg {:.2} p95 {:.2} p99 {:.2} ms\n{phases}",
            self.frames,
            self.fps,
            self.interval[0],
            self.interval[1],
            self.interval[2],
            self.cpu[0],
            self.cpu[1],
            self.cpu[2]
        )
    }
}
