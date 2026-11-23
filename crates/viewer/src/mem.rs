//! Memory attribution for `ORIGINS_MEM_LOG=1`: the bytes of the big allocations, by category, at
//! each report (an area load, and each `status` step of a scripted run). Off by default. Nothing
//! here runs unless the variable is set, apart from one `enabled` check at each report.
//!
//! The categories are what the code allocates, counted from the sizes it asks for. The total
//! the GPU holds is the Metal device's own count (`currentAllocatedSize`, the figure wgpu's
//! allocator report would give on this backend, which has none), so the difference between the
//! two is GPU memory the categories do not name. The resident set comes from `ps`.

use crate::scene::{Influence, Scene, Vertex};

/// A category and its size in bytes.
pub type Row = (&'static str, u64);

/// Whether the report is on: `ORIGINS_MEM_LOG` is set and not `0`.
pub fn enabled() -> bool {
    std::env::var_os("ORIGINS_MEM_LOG").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Bytes of an RGBA8 image of `width` by `height` with its full mip chain down to 1x1. A
/// texture is uploaded this way (see `gpu::Renderer::upload`).
pub fn rgba8_mip_bytes(width: u32, height: u32) -> u64 {
    let (mut w, mut h) = (u64::from(width.max(1)), u64::from(height.max(1)));
    let mut total = 0;
    loop {
        total += w * h * 4;
        if w == 1 && h == 1 {
            return total;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
}

/// The resident set of this process in bytes, from `ps` (macOS has no `/proc`). Zero if `ps`
/// cannot say.
pub fn rss_bytes() -> u64 {
    std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
        .map_or(0, |kib| kib * 1024)
}

/// The physical footprint of this process in bytes, as Activity Monitor counts memory, from
/// `footprint` (macOS). Zero if the tool cannot say.
pub fn footprint_bytes() -> u64 {
    let out = std::process::Command::new("footprint")
        .arg(std::process::id().to_string())
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .unwrap_or_default();
    let Some(line) = out.lines().find(|l| l.contains("Footprint:")) else {
        return 0;
    };
    let mut words = line
        .split("Footprint:")
        .nth(1)
        .unwrap_or("")
        .split_whitespace();
    let value: f64 = words.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let unit = match words.next().unwrap_or("B") {
        "KB" => 1024.0,
        "MB" => 1024.0 * 1024.0,
        "GB" => 1024.0 * 1024.0 * 1024.0,
        _ => 1.0,
    };
    (value * unit) as u64
}

/// The bytes the device has allocated for GPU resources, from Metal. None off macOS.
pub fn gpu_allocated(device: &wgpu::Device) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: only reads the device's allocation counter, under the device's lock.
        let hal = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }?;
        let raw = hal.raw_device().lock();
        Some(raw.current_allocated_size())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = device;
        None
    }
}

/// The CPU-side copies a scene keeps: its textures (RGBA8, mip 0 only), its draws' vertices and
/// indices, and its palette. These stay in memory after upload for as long as the scene does.
pub fn scene_rows(scene: &Scene) -> Vec<Row> {
    let texture_bytes: u64 = scene.textures.iter().map(|t| t.rgba.len() as u64).sum();
    let vertices: u64 = scene.draws.iter().map(|d| d.vertices.len() as u64).sum();
    let indices: u64 = scene.draws.iter().map(|d| d.indices.len() as u64).sum();
    let influences: u64 = scene
        .draws
        .iter()
        .filter_map(|d| d.influences.as_ref())
        .map(|i| i.len() as u64)
        .sum();
    vec![
        ("cpu textures (rgba8 mip 0)", texture_bytes),
        (
            "cpu draw vertices",
            vertices * std::mem::size_of::<Vertex>() as u64,
        ),
        ("cpu draw indices", indices * 2),
        (
            "cpu draw influences",
            influences * std::mem::size_of::<Influence>() as u64,
        ),
        (
            "cpu palette",
            scene.palette.len() as u64 * std::mem::size_of::<glam::Mat4>() as u64,
        ),
    ]
}

/// Print a table of rows, with their total, the GPU total when known, and the resident set. The
/// GPU rows are those named `gpu ...`.
pub fn print_table(label: &str, rows: &[Row], rss: u64, gpu: Option<u64>) {
    let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
    let mut out = format!("mem [{label}]\n");
    // A name starting with `#` counts entries rather than bytes.
    for (name, value) in rows {
        if name.starts_with('#') {
            out.push_str(&format!("  {name:<34} {value:>10}\n"));
        } else {
            out.push_str(&format!("  {name:<34} {:>10.1} MiB\n", mib(*value)));
        }
    }
    let named: u64 = rows
        .iter()
        .filter(|r| !r.0.starts_with('#'))
        .map(|r| r.1)
        .sum();
    out.push_str(&format!(
        "  {:<34} {:>10.1} MiB\n",
        "sum of the rows",
        mib(named)
    ));
    match gpu {
        Some(gpu) => {
            let gpu_named: u64 = rows
                .iter()
                .filter(|(name, _)| name.starts_with("gpu "))
                .map(|r| r.1)
                .sum();
            out.push_str(&format!(
                "  {:<34} {:>10.1} MiB\n  {:<34} {:>10.1} MiB\n",
                "gpu allocated (metal, all)",
                mib(gpu),
                "gpu allocated, not named",
                mib(gpu.saturating_sub(gpu_named)),
            ));
        }
        None => out.push_str("  gpu allocated: not available on this backend\n"),
    }
    out.push_str(&format!(
        "  {:<34} {:>10.1} MiB\n",
        "resident set (ps)",
        mib(rss)
    ));
    out.push_str(&format!(
        "  {:<34} {:>10.1} MiB\n",
        "physical footprint",
        mib(footprint_bytes())
    ));
    print!("{out}");
}

/// The materials that hold the most vertices, with their draw counts and vertex bytes: where a
/// scene's geometry goes. `ORIGINS_MEM_LOG=2` prints them.
pub fn top_materials(scene: &Scene, n: usize) -> String {
    let mut by: std::collections::HashMap<&str, (usize, u64)> = std::collections::HashMap::new();
    for d in &scene.draws {
        let e = by.entry(d.material.as_str()).or_insert((0, 0));
        e.0 += 1;
        e.1 += (d.vertices.len() * std::mem::size_of::<Vertex>()) as u64;
    }
    let mut v: Vec<_> = by.into_iter().collect();
    v.sort_by_key(|entry| std::cmp::Reverse(entry.1 .1));
    let mut out = format!(
        "top materials by vertex bytes ({} draws, {} materials):\n",
        scene.draws.len(),
        v.len()
    );
    for (name, (draws, bytes)) in v.into_iter().take(n) {
        out.push_str(&format!(
            "  {name:<40} {draws:>5} draws {:>9.1} MiB\n",
            bytes as f64 / (1024.0 * 1024.0)
        ));
    }
    out
}

/// The live GPU objects of the device, by kind, from wgpu's counters: buffers, textures and bind
/// groups. Empty unless built with the `counters` feature, which the device counts need.
#[cfg(feature = "counters")]
pub fn object_rows(device: &wgpu::Device) -> Vec<Row> {
    let hal = device.get_internal_counters().hal;
    let count = |c: isize| c.max(0) as u64;
    vec![
        ("# gpu buffers (live)", count(hal.buffers.read())),
        ("# gpu textures (live)", count(hal.textures.read())),
        ("# gpu bind groups (live)", count(hal.bind_groups.read())),
    ]
}

/// The live GPU objects of the device (see the `counters` feature). Empty without it.
#[cfg(not(feature = "counters"))]
pub fn object_rows(_device: &wgpu::Device) -> Vec<Row> {
    Vec::new()
}
