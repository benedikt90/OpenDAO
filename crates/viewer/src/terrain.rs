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
        assert!(bake(
            "t",
            &low,
            (4, 4),
            &[255u8, 255, 0, 255].repeat((w * h) as usize),
            (w, h),
            4.0
        )
        .is_none());
    }
}
