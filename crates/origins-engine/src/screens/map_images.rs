//! The full map's live exploration mask. The HUD minimap uses the base image.
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use dragonage::exploration::ExplorationMap;
use dragonage::hud_backend::HudArea;
use viewer::gui::{ImageSource, Placement};
use viewer::scene::Texture;

const MASK_SIZE: usize = 256;
const EXPLORED: &str = "explored:";

pub(crate) struct MapImages<'a> {
    source: &'a mut dyn ImageSource,
    area: &'a HudArea,
    map: &'a ExplorationMap,
    revision: u64,
}

impl<'a> MapImages<'a> {
    pub fn new(
        source: &'a mut dyn ImageSource,
        area: &'a HudArea,
        map: &'a ExplorationMap,
    ) -> Self {
        let mut state = DefaultHasher::new();
        map.bytes().hash(&mut state);
        map.dimensions().hash(&mut state);
        area.resref.hash(&mut state);
        Self {
            source,
            area,
            map,
            revision: state.finish(),
        }
    }

    fn explored_texture(&mut self, name: &str) -> Option<Texture> {
        let texture = self.source.load(name)?;
        let brush = self.source.load("mapvisbrush")?;
        let (lower, upper) = self.area.bounds?;
        let mask = visibility_mask(
            self.map.dimensions(),
            self.map.bytes(),
            upper[0] - lower[0],
            &brush,
        );
        let mut rgba = texture.pixels().into_owned();
        let width = texture.width as usize;
        let used_w = texture.width as f32 * self.area.map_used.0;
        let used_h = texture.height as f32 * self.area.map_used.1;
        for (y, row) in rgba.chunks_exact_mut(width * 4).enumerate() {
            let v = (y as f32 + 0.5) / used_h;
            for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                if pixel[3] == 0 {
                    continue;
                }
                let u = (x as f32 + 0.5) / used_w;
                let visible = sample(&mask, MASK_SIZE, MASK_SIZE, u, v);
                pixel[3] = (f32::from(pixel[3]) * visible / 255.0).round() as u8;
            }
        }
        Some(Texture {
            name: format!("{EXPLORED}{name}"),
            rgba,
            compressed: None,
            ..texture
        })
    }
}

/// Bilinear sampling at texel centres, clamped at the boundary.
fn sample(data: &[u8], width: usize, height: usize, u: f32, v: f32) -> f32 {
    let x = (u * width as f32 - 0.5).clamp(0.0, (width - 1) as f32);
    let y = (v * height as f32 - 0.5).clamp(0.0, (height - 1) as f32);
    let col = x as usize;
    let row = y as usize;
    let next = (col + 1).min(width - 1);
    let interp = |r: usize| {
        f32::from(data[r * width + col]) * (1.0 - x.fract())
            + f32::from(data[r * width + next]) * x.fract()
    };
    interp(row) * (1.0 - y.fract()) + interp((row + 1).min(height - 1)) * y.fract()
}

/// 0x7c9c60 draws a rotated stamp per visited cell. 0x72f040 seeds the
/// MSVCRT generator with the projected centre to choose the brush angle.
/// The 256-square target, half-unit quad and original MaxAlpha material come
/// from 0x72f630, 0x72f7b4 and mapvisbrush.mao.
fn visibility_mask(
    [cols, rows]: [usize; 2],
    bits: &[u8],
    world_width: f32,
    brush: &Texture,
) -> Vec<u8> {
    let mut mask = vec![0; MASK_SIZE * MASK_SIZE];
    let alpha: Vec<u8> = brush
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[3])
        .collect();
    let radius = MASK_SIZE as f32 * (36.0 * 1.25) / world_width;
    let extent = radius * std::f32::consts::SQRT_2;
    for y in 0..rows {
        for x in 0..cols {
            let bit = y * cols + x;
            if bits[bit / 8] & (1 << (bit % 8)) == 0 {
                continue;
            }
            let u = x as f32 / cols as f32;
            let v = y as f32 / rows as f32;
            let ndc_x = u * 2.0 - 1.0;
            let ndc_y = v * 2.0 - 1.0;
            let seed = ((f64::from(ndc_x) * 10.0 + f64::from(ndc_y)) as f32).to_bits();
            let rand = (seed.wrapping_mul(214013).wrapping_add(2531011) >> 16) & 0x7fff;
            let (sin, cos) = ((rand % 360) as f32).to_radians().sin_cos();
            let cx = u * MASK_SIZE as f32;
            let cy = (1.0 - v) * MASK_SIZE as f32;
            let range = |c: f32| {
                (c - extent).floor() as usize..((c + extent).ceil() as usize).min(MASK_SIZE)
            };
            for my in range(cy) {
                for mx in range(cx) {
                    let dest = &mut mask[my * MASK_SIZE + mx];
                    if *dest == 255 {
                        continue;
                    }
                    let dx = (mx as f32 + 0.5 - cx) / (radius * 2.0);
                    let dy = (my as f32 + 0.5 - cy) / (radius * 2.0);
                    let bu = 0.5 + cos * dx - sin * dy;
                    let bv = 0.5 + sin * dx + cos * dy;
                    if (0.0..=1.0).contains(&bu) && (0.0..=1.0).contains(&bv) {
                        *dest = (*dest).max(
                            sample(&alpha, brush.width as usize, brush.height as usize, bu, bv)
                                .round() as u8,
                        );
                    }
                }
            }
        }
    }
    mask
}

impl ImageSource for MapImages<'_> {
    fn locate(&mut self, name: &str) -> Option<(String, Placement)> {
        let (texture, place) = self.source.locate(name)?;
        if self
            .area
            .map
            .as_deref()
            .is_some_and(|n| texture.eq_ignore_ascii_case(n))
        {
            return Some((format!("{EXPLORED}{texture}"), place));
        }
        Some((texture, place))
    }

    fn load(&mut self, texture: &str) -> Option<Texture> {
        if let Some(name) = texture.strip_prefix(EXPLORED) {
            return self
                .explored_texture(name)
                .or_else(|| self.source.load(name));
        }
        if texture.eq_ignore_ascii_case("mapmask") {
            // Flash erases a grouped layer with the painted mask. The GUI
            // renderer draws directly to the screen, so the map's image above
            // already includes that alpha. Leave the erase clip transparent.
            return Some(Texture {
                name: texture.to_string(),
                width: 1,
                height: 1,
                rgba: vec![0; 4],
                compressed: None,
            });
        }
        self.source.load(texture)
    }

    fn revision(&self, texture: &str) -> u64 {
        if texture.starts_with(EXPLORED) {
            self.revision
        } else {
            self.source.revision(texture)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_stamps_are_placed_with_north_up() {
        let brush = Texture {
            name: "brush".into(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
            compressed: None,
        };
        let mut bits = vec![0; 51]; // 20 x 20 cells, one extra byte
        assert!(visibility_mask([20, 20], &bits, 120.0, &brush)
            .iter()
            .all(|&v| v == 0));
        let bit = 20 * 16 + 5;
        bits[bit / 8] |= 1 << (bit % 8);
        let mask = visibility_mask([20, 20], &bits, 120.0, &brush);
        assert_eq!(mask[51 * MASK_SIZE + 64], 255);
        assert_eq!(mask[205 * MASK_SIZE + 64], 0);
        assert_eq!(mask[51 * MASK_SIZE + 245], 0);
    }
}
