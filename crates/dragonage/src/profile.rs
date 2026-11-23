//! Wall-clock time and call counts of the world's phases, for `--profile`. The viewer's
//! `viewer::profile` cannot be used from this crate (the viewer depends on it), so this is a
//! copy of its interface. Off by default: a phase costs one atomic load. The phases are named
//! by the code that times them, and [`report`] prints the total and the per-frame time.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static ENABLED: AtomicBool = AtomicBool::new(false);
/// Each phase's name, total time and number of runs, in the order they first ran.
static PHASES: Mutex<Vec<(&'static str, Duration, u64)>> = Mutex::new(Vec::new());
/// Counts under names known only at run time, by name.
static NAMED: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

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
pub fn count(name: &'static str, n: u64) {
    if !enabled() {
        return;
    }
    let mut phases = PHASES.lock().unwrap_or_else(|e| e.into_inner());
    match phases.iter_mut().find(|p| p.0 == name) {
        Some(p) => p.2 += n,
        None => phases.push((name, Duration::ZERO, n)),
    }
}

/// Whether the counts by name are collected: profiling is on and the environment variable
/// `DAO_PROFILE_NAMES` is set. Naming a count costs a string and a lock, which would be most of
/// the time of a routine call, so it is off unless asked for.
pub fn names_enabled() -> bool {
    static NAMES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    enabled() && *NAMES.get_or_init(|| std::env::var_os("DAO_PROFILE_NAMES").is_some())
}

/// Count `n` events under a name only known at run time (a script's name), listed by
/// [`report`] as the top names. See [`names_enabled`].
pub fn count_named(name: &str, n: u64) {
    if !names_enabled() {
        return;
    }
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    *named.entry(name.to_string()).or_default() += n;
}

/// The phases since the last call, as the first part of [`report`] lists them over `frames`
/// frames, and clears them (the frame log's world phases, `ORIGINS_FRAME_LOG`). Empty when
/// profiling is off.
pub fn take_phases(frames: u32) -> String {
    if !enabled() {
        return String::new();
    }
    let mut phases = PHASES.lock().unwrap_or_else(|e| e.into_inner());
    let frames = f64::from(frames.max(1));
    let mut out = String::from("world profile (ms):\n");
    for (name, total, runs) in phases.iter() {
        let ms = total.as_secs_f64() * 1000.0;
        out.push_str(&format!(
            "  {name:<26} {ms:>9.1} total {:>8.3} per frame  ({runs} runs)\n",
            ms / frames
        ));
    }
    phases.clear();
    out
}

/// The phases as lines of total ms and ms per frame over `frames` frames, then the top named
/// counts. Empty when profiling is off.
pub fn report(frames: u32) -> String {
    if !enabled() {
        return String::new();
    }
    let phases = PHASES.lock().unwrap_or_else(|e| e.into_inner());
    let frames = f64::from(frames.max(1));
    let mut out = String::from("world profile (ms):\n");
    for (name, total, runs) in phases.iter() {
        let ms = total.as_secs_f64() * 1000.0;
        out.push_str(&format!(
            "  {name:<26} {ms:>9.1} total {:>8.3} per frame  ({runs} runs)\n",
            ms / frames
        ));
    }
    let named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let mut top: Vec<(&String, &u64)> = named.iter().collect();
    top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    out.push_str("world profile, top names:\n");
    for (name, n) in top.iter().take(40) {
        out.push_str(&format!(
            "  {name:<40} {n:>8}  ({:.2} per frame)\n",
            **n as f64 / frames
        ));
    }
    out
}
