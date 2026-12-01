//! DDS texture decoder (Microsoft DirectDraw Surface and BioWare's headerless variant).
//!
//! Ports `src/graphics/images/dds.cpp`, the mip/layer model from `decoder.cpp`
//! and the software S3TC decoder from `s3tc.cpp`.
//!
//! Deliberate differences from the C++:
//! - Output rows are top-down in file order. The C++ flips compressed images
//!   vertically but leaves uncompressed ones alone.
//! - BC1 565 endpoints are expanded with bit replication and BC2/BC3 alpha is
//!   scaled to 0..=255. The C++ shifts without replication, so pure white
//!   decodes to (F8, FC, F8).
//! - BC3 alpha indices are read in the same row-major order as BC1/BC2.
//! - Cubemaps are detected from DDSCAPS2 (the C++ ignores them).
//! - 16/24/32 bpp uncompressed data is decoded from arbitrary channel masks
//!   (the C++ accepts only a few fixed layouts).

use byteorder::{LittleEndian, ReadBytesExt};

const MAGIC: &[u8; 4] = b"DDS ";
const HEADER_SIZE: u32 = 124;

const DDSD_MIPMAPCOUNT: u32 = 0x0002_0000;
const DDPF_FOURCC: u32 = 0x0000_0004;
const DDPF_PALETTEINDEXED8: u32 = 0x0000_0020;
const DDPF_RGB: u32 = 0x0000_0040;
const DDPF_LUMINANCE: u32 = 0x0002_0000;
const DDSCAPS2_CUBEMAP: u32 = 0x0000_0200;
const DDSCAPS2_CUBEMAP_FACES: u32 = 0x0000_FC00;
const DDSCAPS2_VOLUME: u32 = 0x0020_0000;

/// Errors from parsing a DDS file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DdsError {
    #[error("truncated DDS data")]
    Truncated,
    #[error("invalid DDS header size {0}")]
    HeaderSize(u32),
    #[error("unsupported DDS dimensions {0}x{1}")]
    Dimensions(u32, u32),
    #[error("BioWare DDS width and height must be powers of two")]
    NotPowerOfTwo,
    #[error("unsupported BioWare bytes per pixel {0}")]
    BiowareBpp(u32),
    #[error("invalid BioWare data size {0}")]
    BiowareDataSize(u32),
    #[error("unsupported DDS pixel format: {0}")]
    UnsupportedFormat(String),
    #[error("unsupported DDS feature: {0}")]
    Unsupported(&'static str),
    #[error("cubemap has {0} faces, expected 6")]
    CubemapFaces(u32),
}

type Result<T> = std::result::Result<T, DdsError>;

/// Pixel layout of the decoded image data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// 8 bits per channel, red first, no alpha.
    Rgb8,
    /// 8 bits per channel, red first, with alpha.
    Rgba8,
    /// BC1 (DXT1): 8-byte 4x4 blocks, color only (1-bit alpha).
    Bc1,
    /// BC2 (DXT3): 16-byte 4x4 blocks, explicit 4-bit alpha.
    Bc2,
    /// BC3 (DXT5): 16-byte 4x4 blocks, interpolated alpha.
    Bc3,
}

impl PixelFormat {
    /// True for the block-compressed formats.
    pub fn is_compressed(self) -> bool {
        matches!(self, PixelFormat::Bc1 | PixelFormat::Bc2 | PixelFormat::Bc3)
    }

    /// Size in bytes of one mip level of the given dimensions in this format.
    pub fn mip_size(self, width: u32, height: u32) -> usize {
        let (w, h) = (width as usize, height as usize);
        match self {
            PixelFormat::Rgb8 => w * h * 3,
            PixelFormat::Rgba8 => w * h * 4,
            PixelFormat::Bc1 => block_count(w, h) * 8,
            PixelFormat::Bc2 | PixelFormat::Bc3 => block_count(w, h) * 16,
        }
    }
}

fn block_count(width: usize, height: usize) -> usize {
    width.div_ceil(4) * height.div_ceil(4)
}

/// One mip level of one layer (face, for cubemaps).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mip {
    pub width: u32,
    pub height: u32,
    /// Pixel data in the owning image's `format`.
    pub data: Vec<u8>,
}

/// A parsed DDS image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Width of mip level 0.
    pub width: u32,
    /// Height of mip level 0.
    pub height: u32,
    pub format: PixelFormat,
    /// Number of layers: 6 for cubemaps, 1 otherwise.
    pub layers: usize,
    pub is_cubemap: bool,
    /// Number of mip levels per layer.
    pub mip_count: usize,
    /// All mip levels, layer-major: index = `layer * mip_count + level`.
    pub mipmaps: Vec<Mip>,
}

impl Image {
    /// The mip level `level` of layer `layer`, or `None` if out of range.
    pub fn mipmap(&self, layer: usize, level: usize) -> Option<&Mip> {
        if layer >= self.layers || level >= self.mip_count {
            return None;
        }
        self.mipmaps.get(layer * self.mip_count + level)
    }

    /// Mip level `mip` of layer 0, converted to 8-bit RGBA.
    ///
    /// # Panics
    /// If `mip` is out of range.
    pub fn to_rgba8(&self, mip: usize) -> Vec<u8> {
        self.to_rgba8_layer(0, mip)
    }

    /// Mip level `mip` of layer `layer`, converted to 8-bit RGBA.
    ///
    /// # Panics
    /// If `layer` or `mip` is out of range.
    pub fn to_rgba8_layer(&self, layer: usize, mip: usize) -> Vec<u8> {
        let m = self
            .mipmap(layer, mip)
            .expect("DDS layer or mip level out of range");
        decode_to_rgba8(self.format, m)
    }
}

/// Parse a DDS file, either the standard header or BioWare's headerless variant.
pub fn parse(data: &[u8]) -> Result<Image> {
    parse_inner(data, false).map(|(image, _)| image)
}

/// Parse a DDS file, keeping a volume texture's slices: the image is the slices stacked from top to
/// bottom (an atlas `width` wide and `height * slices` tall, one mip level), and the count is the
/// second value. Any other texture gives its image and 1. An effect animates a volume by stepping
/// through its slices (the viewer's particles do, `particles.rs` `flipbook_cell`).
pub fn parse_slices(data: &[u8]) -> Result<(Image, u32)> {
    parse_inner(data, true)
}

fn parse_inner(data: &[u8], stack: bool) -> Result<(Image, u32)> {
    if data.starts_with(MAGIC) {
        parse_standard(data, stack)
    } else {
        parse_bioware(data).map(|image| (image, 1))
    }
}

// ---------------------------------------------------------------------------
// Little-endian readers over a shrinking slice.

fn u32le(r: &mut &[u8]) -> Result<u32> {
    r.read_u32::<LittleEndian>()
        .map_err(|_| DdsError::Truncated)
}

fn take<'a>(r: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    if r.len() < n {
        return Err(DdsError::Truncated);
    }
    let (head, tail) = r.split_at(n);
    *r = tail;
    Ok(head)
}

fn read_le(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .enumerate()
        .fold(0u64, |acc, (i, b)| acc | ((*b as u64) << (8 * i)))
}

fn check_dimensions(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 || width >= 0x8000 || height >= 0x8000 {
        return Err(DdsError::Dimensions(width, height));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Standard DDS header.

/// How the file stores a mip level's pixels.
struct Layout {
    /// Format of the decoded data.
    format: PixelFormat,
    /// Set for uncompressed files, which are converted from channel masks.
    masked: Option<MaskedLayout>,
}

struct MaskedLayout {
    bytes_per_pixel: usize,
    /// Masks for red, green, blue, alpha.
    masks: [u32; 4],
}

fn parse_standard(data: &[u8], stack: bool) -> Result<(Image, u32)> {
    let mut r = &data[MAGIC.len()..];

    if u32le(&mut r)? != HEADER_SIZE {
        return Err(DdsError::HeaderSize(read_le(&data[4..8]) as u32));
    }
    let flags = u32le(&mut r)?;
    let height = u32le(&mut r)?;
    let width = u32le(&mut r)?;
    take(&mut r, 4)?; // pitch
    let depth = u32le(&mut r)?;
    let mip_field = u32le(&mut r)?;
    take(&mut r, 44)?; // reserved

    // DDS_PIXELFORMAT
    take(&mut r, 4)?; // size
    let pf_flags = u32le(&mut r)?;
    let mut fourcc = [0u8; 4];
    fourcc.copy_from_slice(take(&mut r, 4)?);
    let bit_count = u32le(&mut r)?;
    let masks = [
        u32le(&mut r)?,
        u32le(&mut r)?,
        u32le(&mut r)?,
        u32le(&mut r)?,
    ];

    // DDS_CAPS, then reserved
    take(&mut r, 4)?; // caps1
    let caps2 = u32le(&mut r)?;
    take(&mut r, 12)?; // caps3, caps4, reserved

    check_dimensions(width, height)?;

    let layout = detect_layout(pf_flags, fourcc, bit_count, masks)?;
    if caps2 & DDSCAPS2_VOLUME != 0 {
        // A volume texture (a 3D texture, `depth` slices) is decoded as its middle slice. The viewer
        // has no 3D textures, so the effect that uses one shows a flat slice of it, not the volume.
        let depth = depth.max(1);
        if stack && depth > 1 && (layout.masked.is_some() || height % 4 == 0) {
            return stacked_slices(&mut r, &layout, width, height, depth);
        }
        return middle_slice(&mut r, &layout, width, height, depth).map(|image| (image, 1));
    }

    let mip_count = if flags & DDSD_MIPMAPCOUNT == 0 {
        1
    } else {
        mip_field.max(1) as usize
    };

    let is_cubemap = caps2 & DDSCAPS2_CUBEMAP != 0;
    let layers = if is_cubemap {
        let faces = (caps2 & DDSCAPS2_CUBEMAP_FACES).count_ones();
        if faces != 6 {
            return Err(DdsError::CubemapFaces(faces));
        }
        6
    } else {
        1
    };

    let mipmaps = read_mip_chain(&mut r, &layout, width, height, layers, mip_count)?;

    Ok((
        Image {
            width,
            height,
            format: layout.format,
            layers,
            is_cubemap,
            mip_count,
            mipmaps,
        },
        1,
    ))
}

fn detect_layout(
    pf_flags: u32,
    fourcc: [u8; 4],
    bit_count: u32,
    masks: [u32; 4],
) -> Result<Layout> {
    if pf_flags & DDPF_FOURCC != 0 {
        let format = match &fourcc {
            b"DXT1" => PixelFormat::Bc1,
            b"DXT3" => PixelFormat::Bc2,
            b"DXT5" => PixelFormat::Bc3,
            b"DX10" => return Err(DdsError::Unsupported("DX10 extended header")),
            other => {
                return Err(DdsError::UnsupportedFormat(format!(
                    "FourCC {:?}",
                    String::from_utf8_lossy(other)
                )))
            }
        };
        return Ok(Layout {
            format,
            masked: None,
        });
    }

    if pf_flags & DDPF_PALETTEINDEXED8 != 0 {
        return Err(DdsError::Unsupported("palettized textures"));
    }
    if pf_flags & DDPF_LUMINANCE != 0 && bit_count == 8 && masks == [0xff, 0, 0, 0] {
        return Ok(Layout {
            format: PixelFormat::Rgb8,
            masked: Some(MaskedLayout {
                bytes_per_pixel: 1,
                masks: [0xff, 0xff, 0xff, 0],
            }),
        });
    }
    if pf_flags & DDPF_RGB == 0 || !matches!(bit_count, 16 | 24 | 32) {
        return Err(DdsError::UnsupportedFormat(format!(
            "flags {pf_flags:#x}, {bit_count} bits per pixel"
        )));
    }
    if masks.iter().any(|m| u64::from(*m) >> bit_count != 0) {
        return Err(DdsError::UnsupportedFormat(
            "channel mask wider than bit count".to_string(),
        ));
    }

    let format = if masks[3] != 0 {
        PixelFormat::Rgba8
    } else {
        PixelFormat::Rgb8
    };
    Ok(Layout {
        format,
        masked: Some(MaskedLayout {
            bytes_per_pixel: (bit_count / 8) as usize,
            masks,
        }),
    })
}

/// Read `layers` chains of `mip_count` levels, each level halving in size.
fn read_mip_chain(
    r: &mut &[u8],
    layout: &Layout,
    width: u32,
    height: u32,
    layers: usize,
    mip_count: usize,
) -> Result<Vec<Mip>> {
    let mut mipmaps = Vec::new();
    for _ in 0..layers {
        let (mut w, mut h) = (width, height);
        for _ in 0..mip_count {
            mipmaps.push(read_mip(r, layout, w.max(1), h.max(1))?);
            w >>= 1;
            h >>= 1;
        }
    }
    Ok(mipmaps)
}

/// The middle slice (`depth / 2`) of a volume's first mip level, as a 2D image of one mip level.
fn middle_slice(
    r: &mut &[u8],
    layout: &Layout,
    width: u32,
    height: u32,
    depth: u32,
) -> Result<Image> {
    let (w, h) = (width.max(1), height.max(1));
    let slice = match &layout.masked {
        None => layout.format.mip_size(w, h),
        Some(m) => (w * h) as usize * m.bytes_per_pixel,
    };
    take(r, (depth / 2) as usize * slice)?;
    let mip = read_mip(r, layout, w, h)?;
    Ok(Image {
        width: w,
        height: h,
        format: layout.format,
        layers: 1,
        is_cubemap: false,
        mip_count: 1,
        mipmaps: vec![mip],
    })
}

/// All the slices of a volume texture's first level, stacked into one image (see [`parse_slices`]).
/// Block-compressed slices stack as they are: a slice's height is a whole number of block rows.
fn stacked_slices(
    r: &mut &[u8],
    layout: &Layout,
    width: u32,
    height: u32,
    depth: u32,
) -> Result<(Image, u32)> {
    let (w, h) = (width.max(1), height.max(1));
    let mut data = Vec::new();
    for _ in 0..depth {
        data.extend_from_slice(&read_mip(r, layout, w, h)?.data);
    }
    let image = Image {
        width: w,
        height: h * depth,
        format: layout.format,
        layers: 1,
        is_cubemap: false,
        mip_count: 1,
        mipmaps: vec![Mip {
            width: w,
            height: h * depth,
            data,
        }],
    };
    Ok((image, depth))
}

fn read_mip(r: &mut &[u8], layout: &Layout, width: u32, height: u32) -> Result<Mip> {
    let (w, h) = (width as usize, height as usize);
    let data = match &layout.masked {
        None => take(r, layout.format.mip_size(width, height))?.to_vec(),
        Some(m) => {
            let src = take(r, w * h * m.bytes_per_pixel)?;
            convert_masked(src, m, layout.format)
        }
    };
    Ok(Mip {
        width,
        height,
        data,
    })
}

/// Convert packed pixels described by channel masks into RGB or RGBA bytes.
fn convert_masked(src: &[u8], layout: &MaskedLayout, format: PixelFormat) -> Vec<u8> {
    // The face maps in DAO store BGRA. Read their byte channels directly instead of scaling
    // four bit fields per pixel. RGBA already has the decoder's output layout.
    if layout.bytes_per_pixel == 4 {
        match layout.masks {
            [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] => {
                return src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|&[b, g, r, a]| [r, g, b, a])
                    .collect();
            }
            [0x0000_00FF, 0x0000_FF00, 0x00FF_0000, 0xFF00_0000] => return src.to_vec(),
            _ => {}
        }
    }
    let [rm, gm, bm, am] = layout.masks;
    let mut out = Vec::new();
    for px in src.chunks_exact(layout.bytes_per_pixel) {
        let v = read_le(px) as u32;
        out.push(extract_channel(v, rm));
        out.push(extract_channel(v, gm));
        out.push(extract_channel(v, bm));
        if format == PixelFormat::Rgba8 {
            out.push(extract_channel(v, am));
        }
    }
    out
}

/// Extract one channel from `v` and scale it from its bit width to 0..=255.
fn extract_channel(v: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let raw = u64::from((v & mask) >> mask.trailing_zeros());
    let max = (1u64 << mask.count_ones()) - 1;
    ((raw * 255 + max / 2) / max) as u8
}

// ---------------------------------------------------------------------------
// BioWare DDS: no magic, a 20-byte header, then as many whole mip levels as fit.

fn parse_bioware(data: &[u8]) -> Result<Image> {
    let mut r = data;

    let width = u32le(&mut r)?;
    let height = u32le(&mut r)?;
    check_dimensions(width, height)?;
    if !width.is_power_of_two() || !height.is_power_of_two() {
        return Err(DdsError::NotPowerOfTwo);
    }

    let bpp = u32le(&mut r)?;
    let (format, expected_size) = match bpp {
        3 => (PixelFormat::Bc1, (width as usize * height as usize) / 2),
        4 => (PixelFormat::Bc3, width as usize * height as usize),
        _ => return Err(DdsError::BiowareBpp(bpp)),
    };

    let data_size = u32le(&mut r)?;
    if data_size as usize != expected_size {
        return Err(DdsError::BiowareDataSize(data_size));
    }
    take(&mut r, 4)?; // unknown float

    // Keep reading levels while they fit in the remaining data.
    let mut mipmaps = Vec::new();
    let (mut w, mut h) = (width, height);
    loop {
        let size = format.mip_size(w, h);
        if size > r.len() {
            break;
        }
        mipmaps.push(Mip {
            width: w,
            height: h,
            data: take(&mut r, size)?.to_vec(),
        });
        w >>= 1;
        h >>= 1;
        if w == 0 || h == 0 {
            break;
        }
    }
    if mipmaps.is_empty() {
        return Err(DdsError::Truncated);
    }

    Ok(Image {
        width,
        height,
        format,
        layers: 1,
        is_cubemap: false,
        mip_count: mipmaps.len(),
        mipmaps,
    })
}

// ---------------------------------------------------------------------------
// Decoding to RGBA8.

fn decode_to_rgba8(format: PixelFormat, mip: &Mip) -> Vec<u8> {
    match format {
        PixelFormat::Rgba8 => mip.data.clone(),
        PixelFormat::Rgb8 => mip
            .data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        PixelFormat::Bc1 | PixelFormat::Bc2 | PixelFormat::Bc3 => {
            decode_blocks(format, &mip.data, mip.width as usize, mip.height as usize)
        }
    }
}

/// One mip level of a BC1, BC2 or BC3 surface, as the file stores it (`data`), converted to RGBA8.
///
/// # Panics
/// If `format` is not block-compressed.
pub fn decode_block_mip(format: PixelFormat, width: u32, height: u32, data: &[u8]) -> Vec<u8> {
    assert!(format.is_compressed(), "decode_block_mip needs a BC format");
    decode_blocks(format, data, width as usize, height as usize)
}

/// Decode a BC1/2/3 surface. Blocks are stored row by row, each 4x4 pixels.
fn decode_blocks(format: PixelFormat, src: &[u8], width: usize, height: usize) -> Vec<u8> {
    let block_size = if format == PixelFormat::Bc1 { 8 } else { 16 };
    let blocks_x = width.div_ceil(4);
    let mut out = vec![0u8; width * height * 4];

    for (index, block) in src.chunks_exact(block_size).enumerate() {
        let bx = (index % blocks_x) * 4;
        let by = (index / blocks_x) * 4;
        let pixels = match format {
            PixelFormat::Bc1 => decode_bc1(block),
            PixelFormat::Bc2 => decode_bc2(block),
            _ => decode_bc3(block),
        };
        for y in 0..height.saturating_sub(by).min(4) {
            for x in 0..width.saturating_sub(bx).min(4) {
                let dst = ((by + y) * width + bx + x) * 4;
                out[dst..dst + 4].copy_from_slice(&pixels[y * 4 + x]);
            }
        }
    }
    out
}

fn expand5(v: u32) -> u8 {
    ((v << 3) | (v >> 2)) as u8
}

fn expand6(v: u32) -> u8 {
    ((v << 2) | (v >> 4)) as u8
}

fn rgb565(c: u16) -> [u8; 3] {
    let c = u32::from(c);
    [
        expand5((c >> 11) & 0x1F),
        expand6((c >> 5) & 0x3F),
        expand5(c & 0x1F),
    ]
}

/// Integer weighted average `(wa * a + wb * b) / (wa + wb)`.
fn mix(a: u8, b: u8, wa: u32, wb: u32) -> u8 {
    ((u32::from(a) * wa + u32::from(b) * wb) / (wa + wb)) as u8
}

/// The four-entry color palette of a BC1 block. BC2/BC3 always use the four-color
/// interpolation, so they pass `four_color = true`.
fn color_palette(c0: u16, c1: u16, four_color: bool) -> [[u8; 4]; 4] {
    let a = rgb565(c0);
    let b = rgb565(c1);
    let mix_ch = |i: usize, wa: u32, wb: u32| mix(a[i], b[i], wa, wb);

    if four_color {
        [
            [a[0], a[1], a[2], 255],
            [b[0], b[1], b[2], 255],
            [mix_ch(0, 2, 1), mix_ch(1, 2, 1), mix_ch(2, 2, 1), 255],
            [mix_ch(0, 1, 2), mix_ch(1, 1, 2), mix_ch(2, 1, 2), 255],
        ]
    } else {
        [
            [a[0], a[1], a[2], 255],
            [b[0], b[1], b[2], 255],
            [mix_ch(0, 1, 1), mix_ch(1, 1, 1), mix_ch(2, 1, 1), 255],
            [0, 0, 0, 0], // transparent black
        ]
    }
}

fn decode_bc1(block: &[u8]) -> [[u8; 4]; 16] {
    let c0 = read_le(&block[0..2]) as u16;
    let c1 = read_le(&block[2..4]) as u16;
    let palette = color_palette(c0, c1, c0 > c1);
    let indices = read_le(&block[4..8]);
    std::array::from_fn(|k| palette[((indices >> (2 * k)) & 3) as usize])
}

fn decode_bc2(block: &[u8]) -> [[u8; 4]; 16] {
    let alphas = read_le(&block[0..8]);
    let c0 = read_le(&block[8..10]) as u16;
    let c1 = read_le(&block[10..12]) as u16;
    let palette = color_palette(c0, c1, true);
    let indices = read_le(&block[12..16]);
    std::array::from_fn(|k| {
        let alpha = (((alphas >> (4 * k)) & 0xF) * 17) as u8;
        let c = palette[((indices >> (2 * k)) & 3) as usize];
        [c[0], c[1], c[2], alpha]
    })
}

fn decode_bc3(block: &[u8]) -> [[u8; 4]; 16] {
    let alpha_palette = bc3_alpha_palette(block[0], block[1]);
    let alpha_indices = read_le(&block[2..8]);
    let c0 = read_le(&block[8..10]) as u16;
    let c1 = read_le(&block[10..12]) as u16;
    let palette = color_palette(c0, c1, true);
    let indices = read_le(&block[12..16]);
    std::array::from_fn(|k| {
        let alpha = alpha_palette[((alpha_indices >> (3 * k)) & 7) as usize];
        let c = palette[((indices >> (2 * k)) & 3) as usize];
        [c[0], c[1], c[2], alpha]
    })
}

/// The eight-entry alpha palette of a BC3 block.
fn bc3_alpha_palette(a0: u8, a1: u8) -> [u8; 8] {
    let mut p = [a0, a1, 0, 0, 0, 0, 0, 0];
    // Six interpolated values when a0 > a1, otherwise four plus 0 and 255.
    let steps: u32 = if a0 > a1 { 7 } else { 5 };
    for j in 1..steps {
        p[(j + 1) as usize] = (((steps - j) * u32::from(a0) + j * u32::from(a1)) / steps) as u8;
    }
    if a0 <= a1 {
        p[6] = 0;
        p[7] = 255;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct Pf {
        flags: u32,
        fourcc: [u8; 4],
        bit_count: u32,
        masks: [u32; 4],
    }

    fn dxt(fourcc: &[u8; 4]) -> Pf {
        Pf {
            flags: DDPF_FOURCC,
            fourcc: *fourcc,
            bit_count: 0,
            masks: [0; 4],
        }
    }

    fn rgb(bit_count: u32, masks: [u32; 4]) -> Pf {
        Pf {
            flags: DDPF_RGB | u32::from(masks[3] != 0),
            fourcc: [0; 4],
            bit_count,
            masks,
        }
    }

    fn push_u32(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_le_bytes());
    }

    /// Build a standard 128-byte DDS header.
    fn header(width: u32, height: u32, mips: Option<u32>, caps2: u32, pf: &Pf) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"DDS ");
        push_u32(&mut v, HEADER_SIZE);
        let flags = 0x1007 | if mips.is_some() { DDSD_MIPMAPCOUNT } else { 0 };
        push_u32(&mut v, flags);
        push_u32(&mut v, height);
        push_u32(&mut v, width);
        push_u32(&mut v, 0); // pitch
        push_u32(&mut v, 0); // depth
        push_u32(&mut v, mips.unwrap_or(0));
        v.extend_from_slice(&[0u8; 44]);
        push_u32(&mut v, 32); // pixel format size
        push_u32(&mut v, pf.flags);
        v.extend_from_slice(&pf.fourcc);
        push_u32(&mut v, pf.bit_count);
        for m in pf.masks {
            push_u32(&mut v, m);
        }
        push_u32(&mut v, 0x1000); // caps1
        push_u32(&mut v, caps2);
        push_u32(&mut v, 0); // caps3
        push_u32(&mut v, 0); // caps4
        push_u32(&mut v, 0); // reserved
        assert_eq!(v.len(), 128);
        v
    }

    fn bc1_block(c0: u16, c1: u16, indices: u32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&c0.to_le_bytes());
        v.extend_from_slice(&c1.to_le_bytes());
        push_u32(&mut v, indices);
        v
    }

    fn with_body(mut header: Vec<u8>, body: &[u8]) -> Vec<u8> {
        header.extend_from_slice(body);
        header
    }

    #[test]
    fn bc1_four_color_block() {
        // c0 > c1: red, blue and their two interpolated colors.
        // Pixel indices 0,1,2,3 in the first row, all others 0 (red).
        let block = bc1_block(0xF800, 0x001F, 0xE4);
        let data = with_body(header(4, 4, None, 0, &dxt(b"DXT1")), &block);
        let img = parse(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Bc1);
        let rgba = img.to_rgba8(0);
        let px = |x: usize, y: usize| rgba[(y * 4 + x) * 4..][..4].to_vec();
        assert_eq!(px(0, 0), vec![255, 0, 0, 255]);
        assert_eq!(px(1, 0), vec![0, 0, 255, 255]);
        assert_eq!(px(2, 0), vec![170, 0, 85, 255]);
        assert_eq!(px(3, 0), vec![85, 0, 170, 255]);
        assert_eq!(px(0, 1), vec![255, 0, 0, 255]);
    }

    #[test]
    fn bc1_three_color_block_has_transparent_index() {
        // c0 <= c1: index 2 is the midpoint, index 3 is transparent black.
        let block = bc1_block(0x001F, 0xF800, 2 | (3 << 2));
        let data = with_body(header(4, 4, None, 0, &dxt(b"DXT1")), &block);
        let rgba = parse(&data).unwrap().to_rgba8(0);
        let px = |x: usize| rgba[x * 4..][..4].to_vec();
        assert_eq!(px(0), vec![127, 0, 127, 255]);
        assert_eq!(px(1), vec![0, 0, 0, 0]);
        assert_eq!(px(2), vec![0, 0, 255, 255]);
    }

    #[test]
    fn bc1_multi_block_row_and_pixel_expansion() {
        // 8x4 image: a white block then a red block. White uses full 565 expansion.
        let mut body = bc1_block(0xFFFF, 0xFFFF, 0);
        body.extend(bc1_block(0xF800, 0xF800, 0));
        let data = with_body(header(8, 4, None, 0, &dxt(b"DXT1")), &body);
        let rgba = parse(&data).unwrap().to_rgba8(0);
        let px = |x: usize, y: usize| rgba[(y * 8 + x) * 4..][..4].to_vec();
        assert_eq!(px(0, 0), vec![255, 255, 255, 255]);
        assert_eq!(px(3, 3), vec![255, 255, 255, 255]);
        assert_eq!(px(4, 0), vec![255, 0, 0, 255]);
        assert_eq!(px(7, 3), vec![255, 0, 0, 255]);
    }

    #[test]
    fn bc1_partial_block_is_cropped() {
        let data = with_body(
            header(3, 3, None, 0, &dxt(b"DXT1")),
            &bc1_block(0xFFFF, 0xFFFF, 0),
        );
        let img = parse(&data).unwrap();
        let rgba = img.to_rgba8(0);
        assert_eq!((img.width, img.height), (3, 3));
        assert_eq!(rgba.len(), 3 * 3 * 4);
        assert!(rgba.iter().all(|&b| b == 255));
    }

    #[test]
    fn bc2_explicit_alpha() {
        // Alpha nibbles: pixel 0 = 0, pixel 1..14 = 8 (136), pixel 15 = 15 (255).
        let mut block = vec![0x80, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0xF8];
        block.extend_from_slice(&0xF800u16.to_le_bytes());
        block.extend_from_slice(&0xF800u16.to_le_bytes());
        push_u32(&mut block, 0);
        let data = with_body(header(4, 4, None, 0, &dxt(b"DXT3")), &block);
        let img = parse(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Bc2);
        let rgba = img.to_rgba8(0);
        assert_eq!(&rgba[0..4], &[255, 0, 0, 0]);
        assert_eq!(&rgba[4..8], &[255, 0, 0, 136]);
        assert_eq!(&rgba[60..64], &[255, 0, 0, 255]);
    }

    #[test]
    fn bc3_alpha_interpolation() {
        assert_eq!(
            bc3_alpha_palette(200, 100),
            [200, 100, 185, 171, 157, 142, 128, 114]
        );
        assert_eq!(
            bc3_alpha_palette(0, 255),
            [0, 255, 51, 102, 153, 204, 0, 255]
        );

        // Alpha: a0=200, a1=100; pixel 0 uses index 2, pixel 1 uses index 7.
        // Color: solid white.
        let mut block = vec![200, 100, 58, 0, 0, 0, 0, 0];
        block.extend_from_slice(&0xFFFFu16.to_le_bytes());
        block.extend_from_slice(&0xFFFFu16.to_le_bytes());
        push_u32(&mut block, 0);
        let data = with_body(header(4, 4, None, 0, &dxt(b"DXT5")), &block);
        let img = parse(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Bc3);
        let rgba = img.to_rgba8(0);
        assert_eq!(&rgba[0..4], &[255, 255, 255, 185]);
        assert_eq!(&rgba[4..8], &[255, 255, 255, 114]);
        assert_eq!(&rgba[8..12], &[255, 255, 255, 200]);
    }

    #[test]
    fn bc3_six_step_alpha_with_zero_and_full() {
        // a0 <= a1: index 6 is 0, index 7 is 255.
        let mut block = vec![0, 255, 6 | (7 << 3), 0, 0, 0, 0, 0];
        block.extend_from_slice(&0xFFFFu16.to_le_bytes());
        block.extend_from_slice(&0xFFFFu16.to_le_bytes());
        push_u32(&mut block, 0);
        let data = with_body(header(4, 4, None, 0, &dxt(b"DXT5")), &block);
        let rgba = parse(&data).unwrap().to_rgba8(0);
        assert_eq!(rgba[3], 0);
        assert_eq!(rgba[7], 255);
    }

    #[test]
    fn standard_bgra32_masks() {
        let pf = rgb(32, [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000]);
        // Little-endian pixel 0x80FF8040: B=0x40, G=0x80, R=0xFF, A=0x80.
        let data = with_body(header(1, 1, None, 0, &pf), &0x80FF_8040u32.to_le_bytes());
        let img = parse(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Rgba8);
        assert_eq!(img.to_rgba8(0), vec![255, 128, 64, 128]);
    }

    #[test]
    fn byte_aligned_32_bit_mips_keep_channel_order_and_alpha() {
        let cases = [
            (
                [0x0000_00FF, 0x0000_FF00, 0x00FF_0000, 0xFF00_0000],
                [1, 2, 3, 4],
            ),
            (
                [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000],
                [3, 2, 1, 4],
            ),
        ];
        for (masks, rgba) in cases {
            let data = with_body(
                header(2, 1, Some(2), 0, &rgb(32, masks)),
                &[1, 2, 3, 4].repeat(3),
            );
            let image = parse(&data).unwrap();
            assert_eq!(image.to_rgba8(0), rgba.repeat(2));
            assert_eq!(image.to_rgba8(1), rgba);
        }
    }

    #[test]
    fn a_volume_is_decoded_as_its_middle_slice() {
        let pf = rgb(32, [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000]);
        let mut head = header(1, 1, None, DDSCAPS2_VOLUME, &pf);
        head[24..28].copy_from_slice(&4u32.to_le_bytes()); // depth 4
                                                           // Four one-pixel slices, red 0, 10, 20, 30: the middle one (index 2) is red 20
        let mut body = Vec::new();
        for i in 0..4u32 {
            body.extend_from_slice(&(0xFF00_0000 | ((10 * i) << 16)).to_le_bytes());
        }
        let img = parse(&with_body(head, &body)).unwrap();
        assert_eq!((img.width, img.height, img.mip_count), (1, 1, 1));
        assert_eq!(img.to_rgba8(0), vec![20, 0, 0, 255]);
    }

    #[test]
    fn a_volume_keeps_its_slices_stacked_when_asked() {
        let pf = rgb(32, [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000]);
        let mut head = header(1, 1, None, DDSCAPS2_VOLUME, &pf);
        head[24..28].copy_from_slice(&4u32.to_le_bytes()); // depth 4
        let mut body = Vec::new();
        for i in 0..4u32 {
            body.extend_from_slice(&(0xFF00_0000 | ((10 * i) << 16)).to_le_bytes());
        }
        let (img, slices) = parse_slices(&with_body(head, &body)).unwrap();
        assert_eq!((img.width, img.height, slices), (1, 4, 4));
        let rgba = img.to_rgba8(0);
        assert_eq!(
            rgba.iter().step_by(4).copied().collect::<Vec<_>>(),
            [0, 10, 20, 30]
        );
    }

    #[test]
    fn standard_rgb24_masks() {
        let pf = rgb(24, [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0]);
        // Packed little-endian value 0x302010 has R=0x30, G=0x20, B=0x10.
        let data = with_body(header(1, 1, None, 0, &pf), &[0x10, 0x20, 0x30]);
        let img = parse(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Rgb8);
        assert_eq!(img.to_rgba8(0), vec![48, 32, 16, 255]);
    }

    #[test]
    fn standard_rgb565_masks() {
        let pf = rgb(16, [0xF800, 0x07E0, 0x001F, 0]);
        let data = with_body(header(2, 1, None, 0, &pf), &[0xFF, 0xFF, 0x00, 0xF8]);
        let img = parse(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Rgb8);
        assert_eq!(img.to_rgba8(0), vec![255, 255, 255, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn standard_argb4444_masks() {
        let pf = rgb(16, [0x0F00, 0x00F0, 0x000F, 0xF000]);
        // 0xF800: R=8, G=0, B=0, A=15.
        let data = with_body(header(1, 1, None, 0, &pf), &[0x00, 0xF8]);
        let img = parse(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Rgba8);
        assert_eq!(img.to_rgba8(0), vec![136, 0, 0, 255]);
    }

    #[test]
    fn cubemap_faces_are_layers() {
        // Faces in file order: +X, -X, +Y, -Y, +Z, -Z.
        let colors: [u16; 6] = [0xF800, 0x07E0, 0x001F, 0xFFFF, 0x0000, 0xFFE0];
        let expected: [[u8; 4]; 6] = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 255, 255],
            [0, 0, 0, 255],
            [255, 255, 0, 255],
        ];
        let mut body = Vec::new();
        for c in colors {
            body.extend(bc1_block(c, c, 0));
        }
        let caps2 = DDSCAPS2_CUBEMAP | DDSCAPS2_CUBEMAP_FACES;
        let data = with_body(header(4, 4, None, caps2, &dxt(b"DXT1")), &body);
        let img = parse(&data).unwrap();
        assert!(img.is_cubemap);
        assert_eq!(img.layers, 6);
        assert_eq!(img.mip_count, 1);
        for (layer, want) in expected.iter().enumerate() {
            assert_eq!(&img.to_rgba8_layer(layer, 0)[0..4], want, "face {layer}");
        }
    }

    #[test]
    fn cubemap_with_five_faces_is_rejected() {
        let caps2 = DDSCAPS2_CUBEMAP | 0x7E00;
        let data = with_body(header(4, 4, None, caps2, &dxt(b"DXT1")), &[0u8; 8 * 5]);
        assert_eq!(parse(&data).unwrap_err(), DdsError::CubemapFaces(5));
    }

    #[test]
    fn mip_chain_sizes_and_dimensions() {
        // 8x8 DXT1 with 4 levels: 4 blocks, then 1 block for each of 4x4, 2x2, 1x1.
        let data = with_body(header(8, 8, Some(4), 0, &dxt(b"DXT1")), &[0u8; 56]);
        let img = parse(&data).unwrap();
        assert_eq!(img.mip_count, 4);
        assert_eq!(img.layers, 1);
        let dims: Vec<(u32, u32, usize)> = (0..4)
            .map(|i| {
                let m = img.mipmap(0, i).unwrap();
                (m.width, m.height, m.data.len())
            })
            .collect();
        assert_eq!(dims, vec![(8, 8, 32), (4, 4, 8), (2, 2, 8), (1, 1, 8)]);
        assert!(img.mipmap(0, 4).is_none());
    }

    #[test]
    fn bioware_dxt5_with_mips_and_trailing_bytes() {
        let mut data = Vec::new();
        push_u32(&mut data, 4); // width
        push_u32(&mut data, 4); // height
        push_u32(&mut data, 4); // bpp
        push_u32(&mut data, 16); // data size (w*h)
        push_u32(&mut data, 0); // unknown float
                                // First block: alpha 255 everywhere, white.
        data.extend_from_slice(&[255, 255, 0, 0, 0, 0, 0, 0]);
        data.extend_from_slice(&0xFFFFu16.to_le_bytes());
        data.extend_from_slice(&0xFFFFu16.to_le_bytes());
        push_u32(&mut data, 0);
        // Remaining levels: 2x2 and 1x1, one block each.
        data.extend_from_slice(&[0u8; 32]);
        data.extend_from_slice(&[1, 2, 3]); // trailing bytes that do not form a level

        let img = parse(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Bc3);
        assert_eq!(img.mip_count, 3);
        assert_eq!(img.layers, 1);
        assert!(!img.is_cubemap);
        assert_eq!((img.width, img.height), (4, 4));
        let dims: Vec<(u32, u32)> = (0..3)
            .map(|i| {
                let m = img.mipmap(0, i).unwrap();
                (m.width, m.height)
            })
            .collect();
        assert_eq!(dims, vec![(4, 4), (2, 2), (1, 1)]);
        assert_eq!(&img.to_rgba8(0)[0..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn bioware_dxt1_mip_levels() {
        let mut data = Vec::new();
        for v in [4u32, 4, 3, 8, 0] {
            push_u32(&mut data, v);
        }
        data.extend_from_slice(&[0u8; 24]); // 4x4, 2x2, 1x1 at 8 bytes each
        let img = parse(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Bc1);
        assert_eq!(img.mip_count, 3);
    }

    #[test]
    fn bioware_rejects_bad_headers() {
        let make = |w: u32, h: u32, bpp: u32, size: u32| {
            let mut d = Vec::new();
            for v in [w, h, bpp, size, 0] {
                push_u32(&mut d, v);
            }
            d.extend_from_slice(&[0u8; 16]);
            d
        };
        assert_eq!(
            parse(&make(3, 4, 4, 12)).unwrap_err(),
            DdsError::NotPowerOfTwo
        );
        assert_eq!(
            parse(&make(4, 4, 5, 16)).unwrap_err(),
            DdsError::BiowareBpp(5)
        );
        assert_eq!(
            parse(&make(4, 4, 4, 15)).unwrap_err(),
            DdsError::BiowareDataSize(15)
        );
    }

    #[test]
    fn rejects_unsupported_standard_formats() {
        let palette = Pf {
            flags: DDPF_PALETTEINDEXED8 | DDPF_RGB,
            fourcc: [0; 4],
            bit_count: 8,
            masks: [0xFF, 0, 0, 0],
        };
        let data = with_body(header(4, 4, None, 0, &palette), &[0u8; 16]);
        assert_eq!(
            parse(&data).unwrap_err(),
            DdsError::Unsupported("palettized textures")
        );

        let dx10 = with_body(header(4, 4, None, 0, &dxt(b"DX10")), &[0u8; 16]);
        assert_eq!(
            parse(&dx10).unwrap_err(),
            DdsError::Unsupported("DX10 extended header")
        );

        let ati1 = with_body(header(4, 4, None, 0, &dxt(b"ATI1")), &[0u8; 8]);
        assert!(matches!(
            parse(&ati1).unwrap_err(),
            DdsError::UnsupportedFormat(_)
        ));
    }

    #[test]
    fn rejects_bad_standard_header() {
        let mut data = b"DDS ".to_vec();
        push_u32(&mut data, 100);
        assert_eq!(parse(&data).unwrap_err(), DdsError::HeaderSize(100));

        let zero = header(0, 4, None, 0, &dxt(b"DXT1"));
        assert_eq!(parse(&zero).unwrap_err(), DdsError::Dimensions(0, 4));
    }

    #[test]
    fn truncated_input_is_an_error() {
        assert_eq!(parse(&[]).unwrap_err(), DdsError::Truncated);
        assert_eq!(parse(b"DDS ").unwrap_err(), DdsError::Truncated);

        let full = header(4, 4, None, 0, &dxt(b"DXT1"));
        assert_eq!(parse(&full[..40]).unwrap_err(), DdsError::Truncated);

        // Header complete, but the 4x4 DXT1 level needs 8 bytes and has 4.
        let short = with_body(full, &[0u8; 4]);
        assert_eq!(parse(&short).unwrap_err(), DdsError::Truncated);

        // BioWare header with no level data at all.
        let mut bw = Vec::new();
        for v in [4u32, 4, 3, 8, 0] {
            push_u32(&mut bw, v);
        }
        assert_eq!(parse(&bw).unwrap_err(), DdsError::Truncated);
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn to_rgba8_panics_on_bad_mip() {
        let data = with_body(header(4, 4, None, 0, &dxt(b"DXT1")), &bc1_block(0, 0, 0));
        parse(&data).unwrap().to_rgba8(1);
    }
}
