//! Fallback terrain albedo (`ORIGINS_TERRAIN_BAKE=1`; the default is the GPU blend in `shader.wgsl`): the detail of the palette textures on the piece's low level of detail map.
//!
//! A terrain piece (`terrain.mat`, `HighLod`) is blended by `terrain1.psh` from up to three tiles of a
//! palette atlas (`<layout>__pal.dds`: 512 x 512 tiles in two columns and four rows, of which the
//! first column holds diffuse tiles here and the second is filler), which the masks `_v`, `_a` and
//! `_a2` select and weight, each tile tiled `mml_mUVScaleValues` times over the piece. The mask
//! encoding was not decoded (NOTES.md, "Lighting model"). The piece's `LowLodMap` is the same blend
//! baked at 64 x 64, so its colour is right but it has no detail.
//!
//! This bakes a 1024 x 1024 diffuse for the piece from both: per texel, the low map's colour
//! times the detail of the palette tiles it resembles, `tile(uv * scale) / mean(tile)`, weighted by
//! how near the tile's mean colour is to the low map's colour there. The mean of the result
//! follows the low map (the engine's blend), and the cobbles, grass blades and dirt grain are the
//! palette's. A guess at the blend that keeps the verified level: where the mask choice is not the
//! nearest mean colour the detail is the wrong tile's.

use render::dds::PixelFormat;
use render::dds_encode::encode_blocks;

use crate::scene::{Compressed, Texture};
use std::sync::atomic::{AtomicBool, Ordering};

static RELIEF: AtomicBool = AtomicBool::new(false);

pub fn set_relief_enabled(enabled: bool) {
    RELIEF.store(enabled, Ordering::Relaxed);
}

pub(crate) fn relief_enabled() -> bool {
    RELIEF.load(Ordering::Relaxed)
}

fn height_pixels(map: &Texture) -> (u32, u32, std::borrow::Cow<'_, [u8]>) {
    if let Some((width, height, data, format)) = map.compressed.as_ref().and_then(|compressed| {
        let level = (map.width.min(map.height) / 128).max(1).ilog2() as usize;
        let data = compressed.mips.get(level)?;
        let width = (map.width >> level).max(1);
        let height = (map.height >> level).max(1);
        Some((width, height, data, compressed.format))
    }) {
        let pixels = render::dds::decode_block_mip(format, width, height, data);
        (width, height, std::borrow::Cow::Owned(pixels))
    } else {
        (map.width, map.height, map.pixels())
    }
}

fn height_range(
    width: u32,
    height: u32,
    pixels: &[u8],
    origin: [f32; 2],
    span: [f32; 2],
) -> Option<[f32; 2]> {
    if width == 0 || height == 0 || pixels.len() != width as usize * height as usize * 4 {
        return None;
    }
    let mut samples = [0u8; 256];
    for (i, sample) in samples.iter_mut().enumerate() {
        let u = origin[0] + ((i % 16) as f32 + 0.5) * span[0] / 16.0;
        let v = origin[1] + ((i / 16) as f32 + 0.5) * span[1] / 16.0;
        let at = (v * height as f32) as usize * width as usize + (u * width as f32) as usize;
        *sample = pixels[at * 4];
    }
    samples.sort_unstable();
    let range = samples[243] - samples[12];
    (range >= 8).then(|| [f32::from(samples[12]) / 255.0, 255.0 / f32::from(range)])
}

/// The 5th percentile and inverse range to the 95th, or no signal for a flat placeholder.
pub(crate) fn material_relief_levels(map: &Texture) -> Option<[f32; 2]> {
    let (width, height, pixels) = height_pixels(map);
    height_range(width, height, &pixels, [0.0; 2], [1.0; 2]).or_else(|| {
        // Thin raised details can occupy less than 5% of a texture and disappear in its mips.
        let base = map.pixels();
        let (lo, hi) = base.chunks_exact(4).fold((255, 0), |(lo, hi), pixel| {
            (lo.min(pixel[0]), hi.max(pixel[0]))
        });
        (hi > lo).then(|| [f32::from(lo) / 255.0, 255.0 / f32::from(hi - lo)])
    })
}

/// Height palettes pack each material into its own range. Normalise each tile using
/// its 5th and 95th percentiles, leaving flat entries out of the relief shader.
pub(crate) fn relief_levels(map: &Texture) -> [[f32; 4]; 4] {
    let (width, height, pixels) = height_pixels(map);
    let mut levels = [[0.0; 4]; 4];
    for tile in 0..8 {
        let origin = [
            (tile / 4) as f32 * 0.5 + 0.0625,
            (tile % 4) as f32 * 0.25 + 0.03125,
        ];
        if let Some([low, inverse]) = height_range(width, height, &pixels, origin, [0.375, 0.1875]) {
            levels[tile / 4][tile % 4] = low;
            levels[2 + tile / 4][tile % 4] = inverse;
        }
    }
    // A valid atlas can contain fine or sparse details the sampled mip misses.
    // Inspect the authored base once before calling an entire palette flat.
    if levels[2..].iter().flatten().all(|&inverse| inverse == 0.0) {
        let pixels = map.pixels();
        let (w, h) = (map.width as usize, map.height as usize);
        if pixels.len() == w * h * 4 {
            for tile in 0..8 {
                let x = (tile / 4 * 8 + 1) * w / 16;
                let y = (tile % 4 * 8 + 1) * h / 32;
                let (mut lo, mut hi) = (255u8, 0u8);
                for row in y..y + h * 6 / 32 {
                    for column in x..x + w * 6 / 16 {
                        let value = pixels[(row * w + column) * 4];
                        lo = lo.min(value);
                        hi = hi.max(value);
                    }
                }
                if hi.saturating_sub(lo) >= 8 {
                    levels[tile / 4][tile % 4] = f32::from(lo) / 255.0;
                    levels[2 + tile / 4][tile % 4] = 255.0 / f32::from(hi - lo);
                }
            }
        }
    }
    levels
}

/// The side of the baked texture.
pub const BAKE_SIZE: u32 = 1024;
/// Side of a palette cell in texels, and of the tile inside it (the cell less its border).
const CELL: u32 = 512;
/// The tile's offset and size inside its cell, in texels (`mml_vPalette_parameters`: 0.0625,
/// 0.03125 and 0.375, 0.1875 of the 1024 x 2048 atlas).
const TILE_OFFSET: u32 = 64;
const TILE_SIZE: u32 = 384;
/// How sharply the detail follows the nearest tile mean: the colour distance (0 to 255) at which
/// a tile's weight falls to 1/e.
const SIGMA: f32 = 28.0;

/// One palette tile: its mean colour and its texels.
struct Tile {
    mean: [f32; 3],
    /// Origin of the tile in the atlas, in texels.
    x: u32,
    y: u32,
}

/// The tiles of a palette atlas of `width` x `height` RGBA texels that carry a picture: the cells
/// that are not the atlas's flat filler (255, 255, 0).
fn tiles(palette: &[u8], width: u32, height: u32) -> Vec<Tile> {
    let mut out = Vec::new();
    for row in 0..height / CELL {
        for col in 0..width / CELL {
            let (x, y) = (col * CELL + TILE_OFFSET, row * CELL + TILE_OFFSET);
            let mut sum = [0.0f64; 3];
            let mut count = 0.0;
            for j in (0..TILE_SIZE).step_by(8) {
                for i in (0..TILE_SIZE).step_by(8) {
                    let at = (((y + j) * width + x + i) * 4) as usize;
                    for c in 0..3 {
                        sum[c] += f64::from(palette[at + c]);
                    }
                    count += 1.0;
                }
            }
            let mean = [
                (sum[0] / count) as f32,
                (sum[1] / count) as f32,
                (sum[2] / count) as f32,
            ];
            let filler = mean[0] > 250.0 && mean[1] > 250.0 && mean[2] < 5.0;
            if !filler {
                out.push(Tile { mean, x, y });
            }
        }
    }
    out
}

/// Bilinear sample of an RGBA image at texel coordinates (wrapping), RGB only.
fn sample(image: &[u8], width: u32, height: u32, x: f32, y: f32) -> [f32; 3] {
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let at = |ix: i64, iy: i64| -> [f32; 3] {
        let ix = ix.rem_euclid(i64::from(width)) as u32;
        let iy = iy.rem_euclid(i64::from(height)) as u32;
        let o = ((iy * width + ix) * 4) as usize;
        [
            f32::from(image[o]),
            f32::from(image[o + 1]),
            f32::from(image[o + 2]),
        ]
    };
    let (ix, iy) = (x0 as i64, y0 as i64);
    let (a, b, c, d) = (
        at(ix, iy),
        at(ix + 1, iy),
        at(ix, iy + 1),
        at(ix + 1, iy + 1),
    );
    let mut out = [0.0; 3];
    for k in 0..3 {
        let top = a[k] + (b[k] - a[k]) * fx;
        let bottom = c[k] + (d[k] - c[k]) * fx;
        out[k] = top + (bottom - top) * fy;
    }
    out
}

/// Bake the diffuse of a terrain piece from its `low` map (RGBA, `low_size` square) and the
/// `palette` atlas, with the tiles repeating `scale` times across the piece. None if the atlas
/// has no tile.
pub fn bake(
    name: &str,
    low: &[u8],
    low_size: (u32, u32),
    palette: &[u8],
    palette_size: (u32, u32),
    scale: f32,
) -> Option<Texture> {
    let tiles = tiles(palette, palette_size.0, palette_size.1);
    if tiles.is_empty() || low.is_empty() {
        return None;
    }
    let n = BAKE_SIZE;
    let mut rgba = vec![255u8; (n * n * 4) as usize];
    for py in 0..n {
        for px in 0..n {
            let (u, v) = ((px as f32 + 0.5) / n as f32, (py as f32 + 0.5) / n as f32);
            // The low map is sampled with texel centres at half-texels.
            let base = sample(
                low,
                low_size.0,
                low_size.1,
                u * low_size.0 as f32 - 0.5,
                v * low_size.1 as f32 - 0.5,
            );
            let (tu, tv) = ((u * scale).fract(), (v * scale).fract());
            let (mut weight_sum, mut ratio) = (0.0f32, [0.0f32; 3]);
            for tile in &tiles {
                let d2: f32 = (0..3).map(|k| (base[k] - tile.mean[k]).powi(2)).sum();
                let w = (-d2.sqrt() / SIGMA).exp();
                let texel = sample(
                    palette,
                    palette_size.0,
                    palette_size.1,
                    tile.x as f32 + tu * TILE_SIZE as f32,
                    tile.y as f32 + tv * TILE_SIZE as f32,
                );
                for k in 0..3 {
                    ratio[k] += w * texel[k] / tile.mean[k].max(1.0);
                }
                weight_sum += w;
            }
            let o = ((py * n + px) * 4) as usize;
            for k in 0..3 {
                let r = if weight_sum > 1e-6 {
                    ratio[k] / weight_sum
                } else {
                    1.0
                };
                rgba[o + k] = (base[k] * r).clamp(0.0, 255.0) as u8;
            }
        }
    }
    let blocks = encode_blocks(PixelFormat::Bc1, n, n, &rgba);
    Some(Texture {
        name: name.to_owned(),
        width: n,
        height: n,
        rgba: Vec::new(),
        compressed: Some(Compressed {
            format: PixelFormat::Bc1,
            mips: vec![blocks],
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn material_relief_keeps_sparse_authored_height_and_ignores_flat_maps() {
        let mut map = Texture {
            name: "height".into(),
            width: 16,
            height: 16,
            rgba: [64, 0, 255, 255].repeat(256),
            compressed: None,
        };
        assert_eq!(material_relief_levels(&map), None);
        map.rgba[0] = 192;
        assert_eq!(material_relief_levels(&map), Some([64.0 / 255.0, 255.0 / 128.0]));
    }

    /// A one-tile atlas with a checker, over a flat low map: the bake has the low map's mean and
    /// the checker's detail.
    #[test]
    fn the_bake_keeps_the_mean_and_adds_the_detail() {
        let (w, h) = (CELL * 2, CELL);
        let mut palette = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                // The second cell is the filler; the first a black and white checker, mean 128.
                let value = if x >= CELL {
                    [255, 255, 0]
                } else if (x / 16 + y / 16) % 2 == 0 {
                    [200, 200, 200]
                } else {
                    [56, 56, 56]
                };
                palette[o..o + 3].copy_from_slice(&value);
                palette[o + 3] = 255;
            }
        }
        let low = vec![128u8; 4 * 4 * 4];
        let texture = bake("t", &low, (4, 4), &palette, (w, h), 4.0).unwrap();
        assert_eq!((texture.width, texture.height), (BAKE_SIZE, BAKE_SIZE));
        let pixels = texture.pixels();
        let mut sum = 0u64;
        let (mut lo, mut hi) = (255u8, 0u8);
        for p in pixels.chunks(4) {
            sum += u64::from(p[0]);
            lo = lo.min(p[0]);
            hi = hi.max(p[0]);
        }
        let mean = sum as f64 / f64::from(BAKE_SIZE * BAKE_SIZE);
        assert!((mean - 128.0).abs() < 10.0, "mean {mean}");
        assert!(hi > 160 && lo < 100, "detail {lo}..{hi}");
        // No tile in the atlas: no bake.
        assert!(
            bake(
                "t",
                &low,
                (4, 4),
                &[255u8, 255, 0, 255].repeat((w * h) as usize),
                (w, h),
                4.0
            )
            .is_none()
        );
    }
}
