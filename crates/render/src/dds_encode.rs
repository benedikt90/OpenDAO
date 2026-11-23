//! DXT1 (BC1) encoder for save screenshots: an RGBA image in, a `DDS ` file out, in the layout
//! the game's own `screen.dds` uses (a 124-byte header with flags 0x1007, a DXT1 FourCC, no mip
//! levels, and a linear size of `width * height / 2`). The output parses with [`crate::dds::parse`].
//!
//! Each 4 x 4 block takes its two endpoints from the extreme pixels by brightness, and each pixel
//! takes the nearest of the four palette colours. Alpha is ignored (the screenshot is opaque).

use crate::dds::PixelFormat;

/// Encode `rgba` (`width * height * 4` bytes, row-major, top row first) as a DDS file. Both sides
/// must be multiples of four (the block size); the save screenshot is 512 x 256.
pub fn encode_dxt1(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    assert!(
        width.is_multiple_of(4) && height.is_multiple_of(4),
        "DXT1 wants whole 4 x 4 blocks"
    );
    assert_eq!(rgba.len(), (width * height * 4) as usize, "pixel data size");

    let mut out = Vec::with_capacity(128 + (width * height / 2) as usize);
    out.extend_from_slice(b"DDS ");
    let mut header = [0u32; 31];
    header[0] = 124; // dwSize
    header[1] = 0x1007; // flags: caps, height, width, pixel format
    header[2] = height;
    header[3] = width;
    header[4] = width * height / 2; // linear size of the DXT1 data
    header[6] = 0; // mip count: the file has the one level
                   // Words count from the struct's start (the file's offset 4): the pixel format is at 72 (word
                   // 18), its flags at 76 (19), its FourCC at 80 (20); the caps are at 108 (word 27)
    header[18] = 32; // pixel format size
    header[19] = 0x4; // pixel format flags: FourCC
    header[20] = u32::from_le_bytes(*b"DXT1");
    header[27] = 0x1000; // caps: texture
    for word in header {
        out.extend_from_slice(&word.to_le_bytes());
    }

    for by in (0..height).step_by(4) {
        for bx in (0..width).step_by(4) {
            out.extend_from_slice(&encode_block(width, rgba, bx, by));
        }
    }
    out
}

/// One 4 x 4 block: two RGB565 endpoints (colour 0 above colour 1 for the four-colour mode) and
/// 2 bits per pixel.
fn encode_block(width: u32, rgba: &[u8], bx: u32, by: u32) -> [u8; 8] {
    let mut pixels = [[0u8; 3]; 16];
    for y in 0..4 {
        for x in 0..4 {
            let at = (((by + y) * width + bx + x) * 4) as usize;
            pixels[(y * 4 + x) as usize] = [rgba[at], rgba[at + 1], rgba[at + 2]];
        }
    }
    // Endpoints: the brightest and the darkest pixel of the block
    let brightness = |p: &[u8; 3]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    let lightest = *pixels.iter().max_by_key(|p| brightness(p)).unwrap();
    let darkest = *pixels.iter().min_by_key(|p| brightness(p)).unwrap();

    let (c0, c1) = (pack565(lightest), pack565(darkest));
    // The four-colour mode needs c0 > c1; a flat block uses c0 == c1, which is also fine.
    let (c0, c1) = if c0 < c1 { (c1, c0) } else { (c0, c1) };
    let palette = palette(c0, c1);

    let mut indices = 0u32;
    for (i, p) in pixels.iter().enumerate() {
        let nearest = (0..4).min_by_key(|&k| distance(p, &palette[k])).unwrap() as u32;
        indices |= nearest << (2 * i);
    }
    let mut block = [0u8; 8];
    block[0..2].copy_from_slice(&c0.to_le_bytes());
    block[2..4].copy_from_slice(&c1.to_le_bytes());
    block[4..8].copy_from_slice(&indices.to_le_bytes());
    block
}

/// RGB565 of a colour, rounded to the nearest level of each channel.
fn pack565(p: [u8; 3]) -> u16 {
    let r = (u32::from(p[0]) * 31 + 127) / 255;
    let g = (u32::from(p[1]) * 63 + 127) / 255;
    let b = (u32::from(p[2]) * 31 + 127) / 255;
    ((r << 11) | (g << 5) | b) as u16
}

/// The colour of a 565 value, expanded to 8 bits per channel (the decoder's expansion).
fn expand565(c: u16) -> [u8; 3] {
    let r = u32::from((c >> 11) & 31);
    let g = u32::from((c >> 5) & 63);
    let b = u32::from(c & 31);
    [
        ((r << 3) | (r >> 2)) as u8,
        ((g << 2) | (g >> 4)) as u8,
        ((b << 3) | (b >> 2)) as u8,
    ]
}

/// The four colours a block with endpoints `c0 > c1` decodes to.
fn palette(c0: u16, c1: u16) -> [[u8; 3]; 4] {
    let a = expand565(c0);
    let b = expand565(c1);
    let mix = |x: u8, y: u8, wx: u32, wy: u32| ((u32::from(x) * wx + u32::from(y) * wy) / 3) as u8;
    [
        a,
        b,
        [
            mix(a[0], b[0], 2, 1),
            mix(a[1], b[1], 2, 1),
            mix(a[2], b[2], 2, 1),
        ],
        [
            mix(a[0], b[0], 1, 2),
            mix(a[1], b[1], 1, 2),
            mix(a[2], b[2], 1, 2),
        ],
    ]
}

/// The BC1 or BC3 blocks of `rgba` (`width` by `height` texels, row-major, any size), as a mip
/// level of a texture is stored. A partial block at the right or bottom edge is padded with its
/// edge texels. The colour endpoints always give the four-colour mode, so no texel is transparent
/// unless its source is (BC3 alpha is coded per block, as its own palette).
///
/// # Panics
/// If `format` is not BC1 or BC3, or `rgba` is not `width * height * 4` bytes.
pub fn encode_blocks(format: PixelFormat, width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    assert!(
        matches!(format, PixelFormat::Bc1 | PixelFormat::Bc3),
        "encode_blocks makes BC1 and BC3"
    );
    assert_eq!(rgba.len(), (width * height * 4) as usize, "pixel data size");
    let (blocks_x, blocks_y) = (width.div_ceil(4), height.div_ceil(4));
    // Block rows are independent, so a big level is encoded in bands on the cores (the bytes are
    // the same as one pass), as the tinted textures of a loading area are (pass 802).
    let bands = if blocks_x * blocks_y < 16 * 1024 {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get().min(8) as u32)
    }
    .min(blocks_y);
    let rows_per_band = blocks_y.div_ceil(bands);
    let band = |first: u32, last: u32| {
        let mut out = Vec::with_capacity(((last - first) * blocks_x) as usize * 16);
        for by in first..last {
            for bx in 0..blocks_x {
                let mut texels = [[0u8; 4]; 16];
                for (i, texel) in texels.iter_mut().enumerate() {
                    let x = (bx * 4 + (i % 4) as u32).min(width - 1);
                    let y = (by * 4 + (i / 4) as u32).min(height - 1);
                    let at = ((y * width + x) * 4) as usize;
                    *texel = [rgba[at], rgba[at + 1], rgba[at + 2], rgba[at + 3]];
                }
                if format == PixelFormat::Bc3 {
                    out.extend_from_slice(&encode_alpha_block(&texels));
                }
                out.extend_from_slice(&encode_colour_block(&texels));
            }
        }
        out
    };
    if bands <= 1 {
        return band(0, blocks_y);
    }
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..bands)
            .map(|i| {
                let (first, last) = (i * rows_per_band, ((i + 1) * rows_per_band).min(blocks_y));
                s.spawn(move || band(first, last))
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("an encoder band panicked"))
            .collect()
    })
}

/// The colour block of 16 texels: endpoints from the brightest and darkest texel, made to
/// differ so the four-colour mode holds, then the nearest palette colour per texel.
fn encode_colour_block(texels: &[[u8; 4]; 16]) -> [u8; 8] {
    let rgb = |t: &[u8; 4]| [t[0], t[1], t[2]];
    let brightness = |t: &[u8; 4]| u32::from(t[0]) + u32::from(t[1]) + u32::from(t[2]);
    let lightest = texels.iter().max_by_key(|t| brightness(t)).unwrap();
    let darkest = texels.iter().min_by_key(|t| brightness(t)).unwrap();
    let (mut c0, mut c1) = (pack565(rgb(lightest)), pack565(rgb(darkest)));
    if c0 < c1 {
        std::mem::swap(&mut c0, &mut c1);
    }
    if c0 == c1 {
        if c0 > 0 {
            c1 = c0 - 1;
        } else {
            c0 = 1;
        }
    }
    let palette = palette(c0, c1);
    let mut indices = 0u32;
    for (i, t) in texels.iter().enumerate() {
        let nearest = (0..4)
            .min_by_key(|&k| distance(&rgb(t), &palette[k]))
            .unwrap() as u32;
        indices |= nearest << (2 * i);
    }
    let mut block = [0u8; 8];
    block[0..2].copy_from_slice(&c0.to_le_bytes());
    block[2..4].copy_from_slice(&c1.to_le_bytes());
    block[4..8].copy_from_slice(&indices.to_le_bytes());
    block
}

/// The alpha block of a BC3 texel block: the two endpoints (the eight-value mode, so `a0 > a1`),
/// then 3 bits per texel.
fn encode_alpha_block(texels: &[[u8; 4]; 16]) -> [u8; 8] {
    let lo = texels.iter().map(|t| t[3]).min().unwrap();
    let hi = texels.iter().map(|t| t[3]).max().unwrap();
    let (a0, a1) = if hi > lo {
        (hi, lo)
    } else if hi > 0 {
        (hi, hi - 1)
    } else {
        (1, 0)
    };
    let steps = 7u32;
    let mut palette = [a0, a1, 0, 0, 0, 0, 0, 0];
    for j in 1..steps {
        palette[(j + 1) as usize] =
            (((steps - j) * u32::from(a0) + j * u32::from(a1)) / steps) as u8;
    }
    let mut bits = 0u64;
    for (i, t) in texels.iter().enumerate() {
        let nearest = (0..8)
            .min_by_key(|&k| i32::from(t[3]).abs_diff(i32::from(palette[k])))
            .unwrap() as u64;
        bits |= nearest << (3 * i);
    }
    let mut block = [0u8; 8];
    block[0] = a0;
    block[1] = a1;
    block[2..8].copy_from_slice(&bits.to_le_bytes()[0..6]);
    block
}

fn distance(p: &[u8; 3], q: &[u8; 3]) -> u32 {
    (0..3)
        .map(|i| {
            let d = i32::from(p[i]) - i32::from(q[i]);
            (d * d) as u32
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 512 x 256 gradient with a flat band: the encoded file parses as DXT1 at 512 x 256 and
    /// decodes close to the source.
    #[test]
    fn an_encoded_screenshot_parses_and_decodes_close() {
        let (w, h) = (512u32, 256u32);
        let mut rgba = vec![255u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                rgba[at] = (x * 255 / (w - 1)) as u8;
                rgba[at + 1] = (y * 255 / (h - 1)) as u8;
                rgba[at + 2] = if y < 32 { 200 } else { 40 };
            }
        }
        let file = encode_dxt1(w, h, &rgba);
        assert_eq!(&file[..4], b"DDS ");
        assert_eq!(file.len(), 128 + (w * h / 2) as usize);
        let image = crate::dds::parse(&file).expect("the encoded file parses");
        assert_eq!((image.width, image.height), (w, h));
        let decoded = image.to_rgba8(0);
        let mut total = 0u64;
        for (a, b) in rgba.chunks(4).zip(decoded.chunks(4)) {
            for c in 0..3 {
                total += u64::from(a[c].abs_diff(b[c]));
            }
        }
        let mean = total as f64 / (w * h * 3) as f64;
        assert!(mean < 12.0, "mean channel error {mean:.2} is too large");
    }

    /// The blocks of `encode_blocks` decode, with the DDS reader's block decoder, close to the
    /// source; a flat black block stays opaque (the four-colour mode).
    #[test]
    fn mip_blocks_decode_close_and_stay_opaque() {
        let (w, h) = (16u32, 8u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                rgba[at] = (x * 255 / (w - 1)) as u8;
                rgba[at + 1] = (y * 255 / (h - 1)) as u8;
                rgba[at + 2] = if x < 8 { 0 } else { 90 };
                rgba[at + 3] = if y < 4 { 255 } else { 40 };
            }
        }
        for format in [PixelFormat::Bc1, PixelFormat::Bc3] {
            let data = encode_blocks(format, w, h, &rgba);
            assert_eq!(
                data.len(),
                (w / 4 * h / 4) as usize * if format == PixelFormat::Bc1 { 8 } else { 16 }
            );
            let decoded = crate::dds::decode_block_mip(format, w, h, &data);
            let mut total = 0u64;
            for (a, b) in rgba.chunks(4).zip(decoded.chunks(4)) {
                for c in 0..3 {
                    total += u64::from(a[c].abs_diff(b[c]));
                }
            }
            let mean = total as f64 / (w * h * 3) as f64;
            assert!(mean < 12.0, "{format:?}: mean channel error {mean:.2}");
            if format == PixelFormat::Bc3 {
                let alpha_error: u64 = rgba
                    .chunks(4)
                    .zip(decoded.chunks(4))
                    .map(|(a, b)| u64::from(a[3].abs_diff(b[3])))
                    .sum();
                assert!(alpha_error as f64 / (w * h) as f64 <= 4.0, "alpha error");
            }
        }
        let black = [0u8, 0, 0, 255].repeat(16);
        let data = encode_blocks(PixelFormat::Bc1, 4, 4, &black);
        let decoded = crate::dds::decode_block_mip(PixelFormat::Bc1, 4, 4, &data);
        assert!(
            decoded.chunks(4).all(|p| p[3] == 255),
            "a black block is opaque"
        );
    }

    /// A size that is not a multiple of four still gives whole blocks, and its edge texels
    /// decode from the padded block.
    #[test]
    fn partial_blocks_are_padded_from_the_edge() {
        let (w, h) = (3u32, 5u32);
        let rgba = [200u8, 100, 50, 255].repeat((w * h) as usize);
        let data = encode_blocks(PixelFormat::Bc1, w, h, &rgba);
        assert_eq!(data.len(), 2 * 8);
        let decoded = crate::dds::decode_block_mip(PixelFormat::Bc1, w, h, &data);
        assert_eq!(decoded.len(), (w * h * 4) as usize);
        assert!(decoded[..4]
            .iter()
            .zip([200u8, 100, 50, 255])
            .all(|(a, b)| a.abs_diff(b) <= 8));
    }

    #[test]
    fn a_banded_level_equals_its_strips() {
        // 512 x 512 is encoded in bands, a 512 x 128 strip in one pass; the bytes must agree
        let (w, h) = (512u32, 512u32);
        let rgba: Vec<u8> = (0..w * h * 4)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        let whole = encode_blocks(PixelFormat::Bc3, w, h, &rgba);
        let strip = (w * 128 * 4) as usize;
        let strips: Vec<u8> = rgba
            .chunks(strip)
            .flat_map(|c| encode_blocks(PixelFormat::Bc3, w, 128, c))
            .collect();
        assert_eq!(whole, strips);
    }

    #[test]
    fn a_flat_block_decodes_to_its_colour() {
        let rgba: Vec<u8> = [30u8, 120, 210, 255].repeat(16);
        let file = encode_dxt1(4, 4, &rgba);
        let image = crate::dds::parse(&file).unwrap();
        let decoded = image.to_rgba8(0);
        for pixel in decoded.chunks(4) {
            assert!(
                pixel[0].abs_diff(30) <= 8
                    && pixel[1].abs_diff(120) <= 4
                    && pixel[2].abs_diff(210) <= 8
            );
        }
    }
}
