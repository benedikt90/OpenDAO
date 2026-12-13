//! wgpu renderer shared by the offscreen (PNG) path and the window.
//!
//! Forward pipelines share the fragment source and specialize by surface. A camera uniform is at
//! group 0, and per draw an object uniform plus the diffuse and lightmap textures and a sampler
//! are at group 1. Skinned draws also use the bone palette at group 2 (see `shader.wgsl`).
//!
//! Frames are drawn in two passes. The opaque draws write depth, then the translucent draws
//! (alpha-blended, additive and water, see [`Surface`]) are drawn back to front with the same
//! depth buffer read-only, so they are hidden by what is in front of them but not by each other.
//! Back faces are culled and counter-clockwise triangles face front, the OpenGL default that the
//! C++ engine uses.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::mpsc;

use anyhow::{anyhow, bail, Context, Result};
use glam::{Mat3, Mat4, Vec3};
use wgpu::util::DeviceExt;

use crate::camera::Frustum;
use crate::mirror;
use crate::particles::{self, Layers, ParticlePipelines};
use crate::profile;
use crate::scene::{
    Aabb, Influence, Lighting, PointLightSource, Scene, Surface, TerrainParams, Texture, Vertex,
    WaterParams, MAX_PROBES, WHITE_TEXTURE,
};
use crate::shadow;

/// The point lights the shader takes per frame, the nearest to the eye (see `shader.wgsl`).
pub const MAX_POINT_LIGHTS: usize = 256;

/// Anisotropy of the texture sampler: the most texels of a surface seen at a grazing angle that
/// are averaged, which keeps distant ground and walls from shimmering.
const MAX_ANISOTROPY: u16 = 16;

/// The texture filtering the options ask for (`AnisotropicFilteringLevel`, `UseTrilinearFiltering`), read when the
/// renderer is made: the exe's defaults are 0 and off (registration `0x5e7dd0`). Set with [`set_texture_filtering`].
static ANISOTROPY_LEVEL: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(MAX_ANISOTROPY as u32);
static TRILINEAR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Set the texture filtering the next renderer's sampler uses: `anisotropy` is the option's level (0 or 1 is off, else
/// the number of texels averaged, up to 16) and `trilinear` blends between mip levels (an anisotropic sampler always
/// does: wgpu needs linear filters for it). A viewer tool that never calls this keeps 16x and trilinear.
pub fn set_texture_filtering(anisotropy: u32, trilinear: bool) {
    ANISOTROPY_LEVEL.store(anisotropy, std::sync::atomic::Ordering::Relaxed);
    TRILINEAR.store(trilinear, std::sync::atomic::Ordering::Relaxed);
}

static MATERIAL_REFLECTIONS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Select the enhanced specular and reflection shaders for newly created renderers.
pub fn set_material_reflections(enabled: bool) {
    MATERIAL_REFLECTIONS.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn material_reflections() -> bool {
    MATERIAL_REFLECTIONS.load(std::sync::atomic::Ordering::Relaxed)
}

static HAIR_SHADING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Select the close-up hair and beard shader for newly created renderers.
pub fn set_hair_shading_enabled(enabled: bool) {
    HAIR_SHADING.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

static LIVE_WATER_REFLECTIONS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_live_water_reflections(enabled: bool) {
    LIVE_WATER_REFLECTIONS.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// The sampler's anisotropy clamp and mip filter for the options set with [`set_texture_filtering`].
fn texture_filtering() -> (u16, wgpu::FilterMode) {
    let level = ANISOTROPY_LEVEL.load(std::sync::atomic::Ordering::Relaxed);
    let anisotropy = level.clamp(1, u32::from(MAX_ANISOTROPY)) as u16;
    let trilinear = TRILINEAR.load(std::sync::atomic::Ordering::Relaxed);
    let mip = if trilinear || anisotropy > 1 {
        wgpu::FilterMode::Linear
    } else {
        wgpu::FilterMode::Nearest
    };
    (anisotropy, mip)
}

/// Resolve the scene's texture slots before making mip chains or staging GPU writes.
/// Keep material names separate (they affect shading), but share identical image storage.
/// Particle images use the independent effect texture cache.
fn texture_sources(scene: &Scene) -> Vec<Option<usize>> {
    // Texture-only uploads are also used by diagnostics.
    let mut used = vec![scene.draws.is_empty(); scene.textures.len()];
    if !scene.draws.is_empty() {
        used[WHITE_TEXTURE] = true; // Also the fallback for missing material masks.
    }
    for draw in &scene.draws {
        used[draw.diffuse] = true;
        used[draw.lightmap.unwrap_or(WHITE_TEXTURE)] = true;
        for slot in [
            draw.normal,
            draw.specular,
            draw.emissive,
            draw.relief.map(|r| r.0),
        ]
        .into_iter()
        .flatten()
        {
            used[slot] = true;
        }
        if let Some(t) = &draw.terrain_blend {
            for slot in [t.mask_v, t.mask_a, t.mask_a2] {
                used[slot] = true;
            }
        }
    }
    for slot in scene
        .fade_masks
        .into_iter()
        .flatten()
        .chain(scene.water_depth.values().copied())
        .chain(scene.equipment_skin_masks.values().copied())
        .chain(scene.cloth_sheen.values().filter_map(|s| s.skin_mask))
    {
        used[slot] = true;
    }

    let mut candidates = HashMap::<_, Vec<usize>>::new();
    let mut sources = vec![None; used.len()];
    for (i, tex) in scene.textures.iter().enumerate() {
        if !used[i] {
            continue;
        }
        // Sample the base level to avoid hashing hundreds of MiB on every area load.
        // A match always requires full byte equality, including every authored level.
        let data = tex
            .compressed
            .as_ref()
            .and_then(|c| c.mips.first())
            .unwrap_or(&tex.rgba);
        let mut hash = DefaultHasher::new();
        for chunk in data.chunks(data.len().div_ceil(16).max(1)) {
            hash.write(&chunk[..chunk.len().min(16)]);
        }
        let bucket = candidates
            .entry((tex.width, tex.height, data.len(), hash.finish()))
            .or_default();
        let source = bucket.iter().copied().find(|&other| {
            let prev = &scene.textures[other];
            tex.compressed == prev.compressed
                && tex.rgba == prev.rgba
                && scene.texture_mips.get(&i) == scene.texture_mips.get(&other)
        });
        if source.is_none() {
            bucket.push(i);
        }
        sources[i] = Some(source.unwrap_or(i));
    }
    sources
}

/// Prepare only the levels the upload needs. A BC upload takes authored blocks directly;
/// an RGBA upload needs each lower level as pixels. Missing levels continue the authored chain.
fn mip_chains(textures: &[Texture], bc: bool, skip: &[bool]) -> Vec<Vec<(u32, u32, Vec<u8>)>> {
    std::thread::scope(|scope| {
        let jobs: Vec<_> = textures
            .iter()
            .zip(skip)
            .map(|(tex, skip)| {
                let count = mip_count(tex.width, tex.height);
                let complete = tex
                    .compressed
                    .as_ref()
                    .is_some_and(|c| c.mips.len() >= count);
                if *skip || count <= 1 || (bc && complete) {
                    return None;
                }
                Some(scope.spawn(move || texture_levels(tex, bc)))
            })
            .collect();
        jobs.into_iter()
            .map(|job| job.map_or_else(Vec::new, |job| job.join().expect("texture mip worker")))
            .collect()
    })
}

pub(crate) fn texture_levels(tex: &Texture, bc: bool) -> Vec<(u32, u32, Vec<u8>)> {
    let Some(compressed) = &tex.compressed else {
        return mip_levels(tex.width, tex.height, &tex.rgba);
    };
    let mut levels = Vec::new();
    let (mut w, mut h) = (tex.width, tex.height);
    for blocks in compressed.mips.iter().skip(1) {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        if !bc {
            let pixels = render::dds::decode_block_mip(compressed.format, w, h, blocks);
            levels.push((w, h, pixels));
        }
    }
    if w > 1 || h > 1 {
        // Continue from the last authored image so its colour and alpha survive at a distance.
        let decoded;
        let pixels = if let Some((_, _, pixels)) = levels.last() {
            pixels.as_slice()
        } else {
            let blocks = compressed
                .mips
                .last()
                .expect("compressed texture has a base level");
            decoded = render::dds::decode_block_mip(compressed.format, w, h, blocks);
            &decoded
        };
        for (w, h, pixels) in mip_levels(w, h, pixels) {
            let data = if bc {
                render::dds_encode::encode_blocks(compressed.format, w, h, &pixels)
            } else {
                pixels
            };
            levels.push((w, h, data));
        }
    }
    levels
}

/// Preserve the base image's alpha-test coverage at each lower level. Alpha values tied at
/// the cutoff cannot be separated by scaling; choose the attainable coverage nearest the target.
fn foliage_levels(tex: &Texture) -> Vec<(u32, u32, Vec<u8>)> {
    let base = tex.pixels();
    let total = base.len() / 4;
    if total == 0 {
        return Vec::new();
    }
    let covered = base.chunks_exact(4).filter(|p| p[3] >= 128).count();
    let mut levels = texture_levels(tex, false);
    for (_, _, pixels) in &mut levels {
        let mut histogram = [0usize; 256];
        for p in pixels.chunks_exact(4) {
            histogram[p[3] as usize] += 1;
        }
        let count = pixels.len() / 4;
        // Compare integer cross-products, avoiding rounding the desired number of pixels.
        let mut best_threshold = 128usize;
        let mut best_error = usize::MAX;
        let mut n = 0usize;
        for threshold in (1..=256).rev() {
            if threshold < 256 {
                n += histogram[threshold];
            }
            let error = (n * total).abs_diff(covered * count);
            if error < best_error
                || (error == best_error && threshold.abs_diff(128) < best_threshold.abs_diff(128))
            {
                best_error = error;
                best_threshold = threshold;
            }
        }
        for p in pixels.chunks_exact_mut(4) {
            // The 256 threshold represents no covered texels.
            p[3] = if best_threshold == 256 {
                ((u32::from(p[3]) * 127) / 255) as u8
            } else {
                ((u32::from(p[3]) * 128 / best_threshold as u32).min(255)) as u8
            };
        }
    }
    levels
}

/// The buffers of one kind (vertices, indices, influences) of a scene's draws, shared by the draws
/// whose data is the same bytes. A hash of the bytes finds the candidates, and an equal one (compared
/// byte for byte with the draw it was made for) is reused, so a shared buffer is exact.
#[derive(Default)]
struct SharedBuffers {
    /// By hash of the bytes: the draw each buffer was made for, and the buffer.
    by_hash: HashMap<u64, Vec<(usize, Rc<wgpu::Buffer>)>>,
}

impl SharedBuffers {
    /// The buffer of draw `index`, holding `bytes(index)`, made if no earlier draw has the same
    /// bytes. `fresh` counts the bytes of the buffers made.
    fn get<'a>(
        &mut self,
        device: &wgpu::Device,
        index: usize,
        bytes: impl Fn(usize) -> &'a [u8],
        label: &str,
        usage: wgpu::BufferUsages,
        fresh: &mut u64,
    ) -> Rc<wgpu::Buffer> {
        let data = bytes(index);
        let mut hasher = DefaultHasher::new();
        data.hash(&mut hasher);
        let candidates = self.by_hash.entry(hasher.finish()).or_default();
        if let Some((_, buffer)) = candidates
            .iter()
            .find(|(earlier, _)| bytes(*earlier) == data)
        {
            return Rc::clone(buffer);
        }
        *fresh += data.len() as u64;
        let buffer = Rc::new(
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: data,
                usage,
            }),
        );
        candidates.push((index, Rc::clone(&buffer)));
        buffer
    }
}

/// Create the RGBA8 texture of `tex`, with its levels `mips` (level 0 first), and fill it.
pub(crate) fn upload_rgba(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tex: &Texture,
    mips: Vec<(u32, u32, &[u8])>,
) -> wgpu::Texture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(&tex.name),
        size: wgpu::Extent3d {
            width: tex.width,
            height: tex.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: mips.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (mip, (width, height, rgba)) in mips.into_iter().enumerate() {
        write_level(queue, &texture, mip as u32, width, height, rgba, 4 * width);
    }
    texture
}

/// Choose the smallest authored face level large enough for the target. When even the
/// base is smaller, enlarge it. Valid levels run from largest to smallest.
fn probe_face_level(
    size: u32,
    levels: &[Vec<u8>],
    side: u32,
) -> Option<std::borrow::Cow<'_, [u8]>> {
    use std::borrow::Cow;

    let mut source = None;
    let mut width = size;
    for pixels in levels {
        if width == 0 || pixels.len() != width as usize * width as usize * 4 {
            break;
        }
        if width == side {
            return Some(Cow::Borrowed(pixels));
        }
        if width < side && source.is_some() {
            break;
        }
        source = Some((width, pixels));
        width /= 2;
    }
    let (width, pixels) = source?;
    let face = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(width, width, pixels.as_slice())?;
    let resized = image::imageops::resize(&face, side, side, image::imageops::FilterType::Triangle);
    Some(Cow::Owned(resized.into_raw()))
}

/// The cube maps of `probes` as one cube array texture (six layers per probe, `MAX_PROBES` at most),
/// and its view. Each probe is sampled at the array resolution. A probe without a cube stays black;
/// with no probes the texture is a black 1 x 1 cube. The faces are RGBA8 as the scene holds them
/// (the file's blocks are decoded when the scene is built), with all their levels.
fn upload_probe_cubes(
    gpu: &Gpu,
    probes: &[crate::scene::LightProbeSource],
) -> (wgpu::Texture, wgpu::TextureView) {
    let probes = &probes[..probes.len().min(MAX_PROBES)];
    let size = probes
        .iter()
        .find_map(|p| p.cube.as_ref())
        .map_or(1, |c| c.size.max(1));
    let levels = size.ilog2() + 1;
    let layers = probes.len().max(1) as u32 * 6;
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("probe cubes"),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: layers,
        },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    // Upload the available probe faces to their matching cube-array layers.
    let write = |layer: u32, mip: u32, side: u32, data: &[u8]| {
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: mip,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: 0,
                    z: layer,
                },
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * side),
                rows_per_image: Some(side),
            },
            wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: 1,
            },
        );
    };
    if probes.is_empty() {
        for layer in 0..6 {
            write(layer, 0, 1, &[0u8; 4]);
        }
    }
    for (index, probe) in probes.iter().enumerate() {
        let cube = probe.cube.as_ref();
        for face in 0..6u32 {
            for mip in 0..levels {
                let side = (size >> mip).max(1);
                let data =
                    cube.and_then(|c| probe_face_level(c.size, c.faces.get(face as usize)?, side));
                if let Some(data) = data {
                    write(index as u32 * 6 + face, mip, side, &data);
                }
                // WebGPU initializes unwritten subresources to transparent black.
            }
        }
    }
    let view = texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::CubeArray),
        ..Default::default()
    });
    (texture, view)
}

/// Create the block-compressed texture of `tex`, with the blocks of its file for the levels it has
/// and `made` (see [`mip_chains`]) for the rest, and fill it. The GPU holds the texture at the size
/// of its blocks.
fn upload_blocks(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tex: &Texture,
    compressed: &crate::scene::Compressed,
    made: &[(u32, u32, Vec<u8>)],
) -> wgpu::Texture {
    use render::dds::PixelFormat;
    let (format, block_bytes) = match compressed.format {
        PixelFormat::Bc1 => (wgpu::TextureFormat::Bc1RgbaUnorm, 8),
        PixelFormat::Bc2 => (wgpu::TextureFormat::Bc2RgbaUnorm, 16),
        _ => (wgpu::TextureFormat::Bc3RgbaUnorm, 16),
    };
    let levels = compressed.mips.len() + made.len();
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(&tex.name),
        size: wgpu::Extent3d {
            width: tex.width,
            height: tex.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: levels as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (mip, data) in compressed.mips.iter().enumerate() {
        let width = (tex.width >> mip).max(1);
        let height = (tex.height >> mip).max(1);
        write_blocks(
            queue,
            &texture,
            mip as u32,
            width,
            height,
            data,
            block_bytes,
        );
    }
    for (index, (width, height, data)) in made.iter().enumerate() {
        let mip = compressed.mips.len() + index;
        write_blocks(
            queue,
            &texture,
            mip as u32,
            *width,
            *height,
            data,
            block_bytes,
        );
    }
    texture
}

/// Write one level of block data: `width` by `height` texels, whose block rows are
/// `block_bytes` per block. A copy covers whole blocks, so a level smaller than a block is copied
/// as one block.
fn write_blocks(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    mip: u32,
    width: u32,
    height: u32,
    data: &[u8],
    block_bytes: u32,
) {
    let (blocks_x, blocks_y) = (width.div_ceil(4), height.div_ceil(4));
    write_level(
        queue,
        texture,
        mip,
        blocks_x * 4,
        blocks_y * 4,
        data,
        blocks_x * block_bytes,
    );
}

/// Write one level of `texture`, a `width` by `height` image whose rows are `bytes_per_row`
/// apart in `data`.
fn write_level(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    mip: u32,
    width: u32,
    height: u32,
    data: &[u8],
    bytes_per_row: u32,
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: mip,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(bytes_per_row),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

/// The number of levels of a full mip chain of a `width` by `height` image, level 0 included.
fn mip_count(width: u32, height: u32) -> usize {
    (u32::BITS - width.max(height).leading_zeros()) as usize
}

/// The mip levels of an RGBA8 image after level 0, each the last one halved by area averaging,
/// down to 1x1. Each is returned with its size. Level 0 is the image itself, and is
/// written from it directly.
fn mip_levels(width: u32, height: u32, rgba: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let mut levels: Vec<(u32, u32, Vec<u8>)> = Vec::new();
    let (mut w, mut h) = (width, height);
    while w > 1 || h > 1 {
        let next = match levels.last() {
            Some((lw, lh, data)) => halve(*lw, *lh, data),
            None => halve(width, height, rgba),
        };
        (w, h) = (next.0, next.1);
        levels.push(next);
    }
    levels
}

/// The next mip level down from the `w` by `h` image `src`: half the size, averaging each
/// destination texel's source footprint, including fractional edges for odd dimensions.
fn halve(w: u32, h: u32, src: &[u8]) -> (u32, u32, Vec<u8>) {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    if (w > 1 && w % 2 != 0) || (h > 1 && h % 2 != 0) {
        // A destination texel covers w/nw by h/nh source texels. Integer overlap
        // weights include the last row and column even for odd dimensions.
        let area = u64::from(w) * u64::from(h);
        for y in 0..nh {
            let (top, bottom) = (u64::from(y) * u64::from(h), u64::from(y + 1) * u64::from(h));
            for x in 0..nw {
                let (left, right) = (u64::from(x) * u64::from(w), u64::from(x + 1) * u64::from(w));
                let mut sum = [0u64; 4];
                for sy in top / u64::from(nh)..bottom.div_ceil(u64::from(nh)) {
                    let wy = bottom.min((sy + 1) * u64::from(nh)) - top.max(sy * u64::from(nh));
                    for sx in left / u64::from(nw)..right.div_ceil(u64::from(nw)) {
                        let wx = right.min((sx + 1) * u64::from(nw)) - left.max(sx * u64::from(nw));
                        let i = ((sy * u64::from(w) + sx) * 4) as usize;
                        for c in 0..4 {
                            sum[c] += u64::from(src[i + c]) * wx * wy;
                        }
                    }
                }
                let o = ((y * nw + x) * 4) as usize;
                for c in 0..4 {
                    out[o + c] = ((sum[c] + area / 2) / area) as u8;
                }
            }
        }
        return (nw, nh, out);
    }
    for y in 0..nh {
        for x in 0..nw {
            let mut sum = [0u32; 4];
            for sy in [2 * y, 2 * y + 1] {
                for sx in [2 * x, 2 * x + 1] {
                    let i = ((sy.min(h - 1) * w + sx.min(w - 1)) * 4) as usize;
                    for (c, s) in sum.iter_mut().enumerate() {
                        *s += u32::from(src[i + c]);
                    }
                }
            }
            let o = ((y * nw + x) * 4) as usize;
            for (c, s) in sum.iter().enumerate() {
                out[o + c] = ((s + 2) / 4) as u8;
            }
        }
    }
    (nw, nh, out)
}

/// Format of offscreen targets. Values are written as stored, without gamma conversion.
pub const OFFSCREEN_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// The samples per pixel of the main view (4x MSAA), where the device supports it. The portraits
/// and the other pictures are not multisampled.
pub const MAIN_SAMPLES: u32 = 4;
pub(crate) const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const CLEAR_COLOR: wgpu::Color = wgpu::Color {
    r: 0.09,
    g: 0.10,
    b: 0.12,
    a: 1.0,
};
pub(crate) const SHADER: &str = concat!(include_str!("projection.wgsl"), include_str!("shader.wgsl"));
const MIRROR_SHADER: &str = concat!(include_str!("projection.wgsl"), include_str!("mirror.wgsl"));

/// A GPU device and queue.
pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub adapter: wgpu::Adapter,
}

impl Gpu {
    /// A device for the best adapter, compatible with `surface` if given.
    pub fn new(instance: &wgpu::Instance, surface: Option<&wgpu::Surface<'_>>) -> Result<Gpu> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: surface,
        }))
        .map_err(|e| anyhow!("no GPU adapter: {e}"))?;

        // Block-compressed textures are uploaded as their blocks when the adapter has them, and
        // timestamp queries time the passes (see `GpuTiming`)
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("viewer"),
            required_features: adapter.features()
                & (wgpu::Features::TEXTURE_COMPRESSION_BC
                    | wgpu::Features::TIMESTAMP_QUERY
                    | wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES),
            ..Default::default()
        }))
        .context("requesting a GPU device")?;

        Ok(Gpu {
            device,
            queue,
            adapter,
        })
    }
}

/// A device with no window, for offscreen rendering.
impl Gpu {
    /// Whether the device takes block-compressed (BC1 to BC3) textures as they are.
    pub fn block_compression(&self) -> bool {
        self.device
            .features()
            .contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
    }
}

pub fn headless() -> Result<Gpu> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::from_env_or_default());
    Gpu::new(&instance, None)
}

/// GPU time of the main pass, sun shadows, refraction passes and local point shadows. Read
/// only when profiling, see [`GpuTiming::read`]: reading waits for the GPU, so the frame log's
/// GPU times come from frames that also wait. Absent when the device has no timestamp queries.
pub(crate) struct GpuTiming {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    /// Nanoseconds per timestamp tick.
    period_ns: f32,
}

impl GpuTiming {
    const COUNT: u32 = 10;

    pub(crate) fn new(gpu: &Gpu) -> Option<GpuTiming> {
        if !gpu
            .device
            .features()
            .contains(wgpu::Features::TIMESTAMP_QUERY)
        {
            return None;
        }
        let bytes = u64::from(Self::COUNT) * 8;
        Some(GpuTiming {
            queries: gpu.device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("gpu timing"),
                ty: wgpu::QueryType::Timestamp,
                count: Self::COUNT,
            }),
            resolve: gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu timing resolve"),
                size: bytes,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            readback: gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu timing readback"),
                size: bytes,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
            period_ns: gpu.queue.get_timestamp_period(),
        })
    }

    /// The timestamps of the main pass.
    pub(crate) fn main(&self) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(0),
            end_of_pass_write_index: Some(1),
        }
    }

    fn water_reflection(&self) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(8),
            end_of_pass_write_index: Some(9),
        }
    }

    pub(crate) fn refraction(&self, first: bool) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: first.then_some(4),
            end_of_pass_write_index: (!first).then_some(5),
        }
    }

    /// The timestamps of the skinned shadow casters: `first` writes the start of the first
    /// partition's pass, `last` the end of the second's.
    pub(crate) fn shadow(
        &self,
        first: bool,
        last: bool,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        if !(first || last) {
            return None;
        }
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: first.then_some(2),
            end_of_pass_write_index: last.then_some(3),
        })
    }

    pub(crate) fn local_shadow(
        &self,
        first: bool,
        last: bool,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        if !(first || last) {
            return None;
        }
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: first.then_some(6),
            end_of_pass_write_index: last.then_some(7),
        })
    }

    pub(crate) fn read(&self, gpu: &Gpu, shadows: bool) -> Option<(f64, f64, f64, f64)> {
        self.read_all(gpu, shadows).map(|[main, sun, refraction, local, _]| (main, sun, refraction, local))
    }

    /// Read the last frame's main, sun-shadow, refraction, local-shadow and water reflection times in ms.
    /// Waits for the GPU; callers ignore timestamps for passes that did not run.
    fn read_all(&self, gpu: &Gpu, shadows: bool) -> Option<[f64; 5]> {
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("gpu timing"),
            });
        encoder.resolve_query_set(&self.queries, 0..Self::COUNT, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(
            &self.resolve,
            0,
            &self.readback,
            0,
            u64::from(Self::COUNT) * 8,
        );
        gpu.queue.submit(Some(encoder.finish()));
        let slice = self.readback.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        gpu.device.poll(wgpu::PollType::wait()).ok()?;
        rx.recv().ok()?.ok()?;
        let ticks: Vec<u64> = {
            let mapped = slice.get_mapped_range();
            let (stamps, _) = mapped.as_chunks::<8>();
            stamps.iter().map(|c| u64::from_le_bytes(*c)).collect()
        };
        self.readback.unmap();
        let ms = |a: u64, b: u64| b.saturating_sub(a) as f64 * f64::from(self.period_ns) / 1e6;
        let main = ms(ticks[0], ticks[1]);
        let shadow = if shadows { ms(ticks[2], ticks[3]) } else { 0.0 };
        Some([main, shadow, ms(ticks[4], ticks[5]), ms(ticks[6], ticks[7]), ms(ticks[8], ticks[9])])
    }
}

/// Whether the GPU times are read: profiling is on and `ORIGINS_GPU_TIMING` is set and not 0. Not
/// implied by the frame log, because reading waits for the GPU and would make each frame's CPU
/// time include the GPU's.
pub(crate) fn gpu_timing_wanted() -> bool {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    profile::enabled()
        && *WANTED.get_or_init(|| {
            std::env::var("ORIGINS_GPU_TIMING").is_ok_and(|v| !v.is_empty() && v != "0")
        })
}

/// The vertex layout of [`Vertex`], in the order `shader.wgsl` reads it.
pub(crate) const VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x3,
    2 => Float32x2,
    3 => Float32x2,
    6 => Float32x4,
];

/// The second vertex buffer of a skinned draw: four joints and four weights per vertex.
pub(crate) const SKIN_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    4 => Uint32x4,
    5 => Float32x4,
];

/// Object uniform, as in `shader.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ObjectUniform {
    model: [[f32; 4]; 4],
    normal: [[f32; 4]; 4],
    /// x: directional shading on. y: lightmap multiply on. z: alpha-tested (1), or alpha-tested
    /// and faded near the camera (2). w: highlighted.
    flags: [f32; 4],
    /// x: the object id the picking pass writes for this draw (0 for none). y: the surface code
    /// ([`Surface::code`]).
    ids: [u32; 4],
    /// The water constants of a water draw (see [`WaterParams`]), zero for other draws.
    water: WaterParams,
    /// x: 1 for a terrain piece blended from its palette (`shader.wgsl`, `terrain_blend`).
    tflags: [f32; 4],
    /// The piece's blend constants (see [`TerrainParams`]), zero for other draws.
    terrain: TerrainParams,
    /// The remote material of the draw (see [`RemoteMaterial`]): row 0 the decal's tint (rgb) and
    /// the tint's alpha, row 1 the opacity, the fresnel falloff, the invert flag and 1 when the
    /// draw has a decal (the engine's `mml_vRMPSettings`, `ch1.psh` `b4`). Mode 2 stains
    /// the draw with the gore mask. Zero for no decal.
    remote: [[f32; 4]; 2],
    /// The eye constants of an eye draw (`eye0.psh`: the cornea's exponent and intensity, then the
    /// iris's), zero for other draws (see [`Draw::eye`]).
    eye: [f32; 4],
    /// The character falloff constants (see [`Draw::falloff`]).
    falloff: [f32; 4],
    /// x: the probe the draw reads, one more than its index (0: the area's average). y: the gain
    /// of the specular colour, z: `mml_fSpecularReflectionMult` (see [`Draw::reflection`]). w: 1 for
    /// a draw that does not sample the sun's shadow maps (see [`Draw::receive_shadow`]).
    probe: [f32; 4],
    /// The point lights the draw takes (see [`DrawState::lights`]).
    lights: [u32; 4],
    /// Second probe index (one-based) and its weight for character lighting.
    probe_blend: [[f32; 4]; MAX_PROBES / 4],
    probe_blended_sh: [[[f32; 4]; 4]; 3],
    /// Directional highlight profile of an authored metal atlas.
    metal: [f32; 4],
    /// Microfiber sheen strength, inverse roughness, and presence of a skin mask.
    cloth_sheen: [f32; 4],
    plant_wind: [f32; 4],
}

/// A decal the engine blends into a creature's own materials (an effect's remote material, root
/// fields 6327 to 6332 of its model; `character.mat` `mml_tRMPDecal`, `ch1.psh`). A draw with one
/// mixes its lit colour towards the decal's colour by the weight `ch1.psh` computes from the
/// surface's angle to the camera (see `shader.wgsl`, `remote_weight`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RemoteMaterial {
    /// The decal's effect texture (see [`Renderer::effect_texture`]).
    pub decal: usize,
    /// The decal's tint, rgb times the effect's variation tint, and the variation tint's alpha.
    pub tint: [f32; 4],
    /// The effect's opacity, `RemoteMaterialAlpha` (driven by the phases' `gob_remotematerialalpha`).
    pub alpha: f32,
    /// The fresnel falloff.
    pub falloff: f32,
    /// Strongest where the surface faces the camera (true) or at its edges (false).
    pub invert: bool,
    /// The texture packs four gore density slices instead of a visual effect's RGBA decal.
    pub gore: bool,
}

impl RemoteMaterial {
    /// The weight `ch1.psh` mixes the decal in with (pass 292, the `b4` block of the disassembly):
    /// `|(1 - invert) - saturate(|N.V| / falloff - invert)| * decal_alpha * opacity * tint_alpha`.
    /// A CPU mirror of `shader.wgsl` `remote_material`, which the tests hold the shader to.
    pub fn weight(&self, n_dot_v: f32, decal_alpha: f32) -> f32 {
        let invert = if self.invert { 1.0 } else { 0.0 };
        let x = (n_dot_v.abs() / self.falloff.max(1e-4) - invert).clamp(0.0, 1.0);
        ((1.0 - invert) - x).abs() * decal_alpha * self.alpha * self.tint[3]
    }

    /// The lit colour after the decal, in the shader's (linear) space: `lrp(w, decal.rgb * tint.rgb, lit)`,
    /// a mix towards the decal's colour. It is not added to the lit colour (`lrp_pp r2.xyz, r0.x, r3, r1`).
    pub fn mix(&self, lit: [f32; 3], decal: [f32; 4], n_dot_v: f32) -> [f32; 3] {
        let w = self.weight(n_dot_v, decal[3]).clamp(0.0, 1.0);
        std::array::from_fn(|i| lit[i] + (decal[i] * self.tint[i] - lit[i]) * w)
    }
}

/// Camera uniform, as in `shader.wgsl`: the view-projection matrix, then the light and fog of the
/// scene, and the frame's time.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct CameraUniform {
    view_proj: [[f32; 4]; 4],
    /// xyz: unit direction towards the sun.
    sun_to: [f32; 4],
    /// rgb: sun colour.
    sun_color: [f32; 4],
    /// rgb: ambient irradiance. w: optional hair and beard shading.
    ambient: [f32; 4],
    /// x: lightmap RGB multiplier.
    lightmap: [f32; 4],
    /// rgb: fog colour. w: fog density.
    fog: [f32; 4],
    /// x: fog cap. y: time in seconds (scrolls the water). z: 1 for sRGB output, 0 for none.
    fog_params: [f32; 4],
    /// xyz: unit direction from the scene towards the camera, approximated from the view matrix.
    view_dir: [f32; 4],
    /// The sun's view-projection of each shadow partition, near then far (see `shadow::fit`).
    shadow_vp: [[[f32; 4]; 4]; 2],
    /// The partitions' split plane: a point is in the far one where `xyz . p + w > 0`.
    split: [f32; 4],
    /// x: 1 when the sun's shadows are on, 0 when they are off. y: the lightmap's shadow strength.
    shadow_params: [f32; 4],
    /// Indoor focus position and local occlusion radius, zero for the sun path.
    interior_shadow_light: [f32; 4],
    local_shadow_info: [f32; 4],
    /// x: effective emitter radius in metres, independent of attenuation; y: high sample count.
    local_shadow_soft: [f32; 4],
    /// xyz: the position of each point light, w: its radius. Only the first `point_count` are used.
    point_pos: [[f32; 4]; MAX_POINT_LIGHTS],
    /// rgb: the colour of each point light. w: its bits ([`PointLightSource::bits`]).
    point_color: [[f32; 4]; MAX_POINT_LIGHTS],
    /// x: the number of point lights in use. y: diagnostic suppression of character probe and ambient diffuse.
    point_count: [f32; 4],
    /// rgb: the sun colour of dynamic objects. w: 1 when the area has a light probe.
    char_sun: [f32; 4],
    /// The light probe's quadratic forms, red, green, blue.
    probe: [[[f32; 4]; 4]; 3],
    /// xyz: the eye's world position, for the fog's distance.
    eye: [f32; 4],
    /// The sky shader's c0 to c4 (`SkyParams::c`).
    sky_c: [[f32; 4]; 5],
    /// The sky's fog rows (`SkyParams::fog`).
    sky_fog: [[f32; 4]; 2],
    /// The cloud shader's two parameter rows (`SkyParams::cloud`).
    sky_cloud: [[f32; 4]; 2],
    /// xyz: the unit direction to the sun. w: the size of the sun's disc.
    sky_sun: [f32; 4],
    /// xyz: the disc's right axis.
    sky_right: [f32; 4],
    /// xyz: the disc's up axis.
    sky_up: [f32; 4],
    /// x: the tag of the only object each point light lights (0: any object).
    point_owner: [[f32; 4]; MAX_POINT_LIGHTS],
    /// The irradiance matrices (red, green, blue) of each of the scene's probes, in order.
    probe_sh: [[[f32; 4]; 4]; MAX_PROBES * 3],
    /// Nearby actor contact footprints, xyz floor position, w radius (zero marks an unused slot).
    actor_contacts: [[f32; 4]; 16],
    actor_shadow_projection: [[f32; 4]; 16],
    /// For each cube: lower and upper bounds and the original capture position.
    probe_rooms: [[[f32; 4]; 3]; MAX_PROBES],
    /// xy: shared air velocity, z: whether the area uses it, w: its frame clock.
    wind: [f32; 4],
    /// xy: prevailing direction, z: spatial phase, w: traveling gusts enabled.
    wind_space: [f32; 4],
    /// xy: the water's air velocity, w: its frame clock.
    water_wind: [f32; 4],
    water_reflection_vp: [[f32; 4]; 4],
    /// x: water plane height, y: coverage fade, zw: fraction of the reflection target in use.
    water_reflection: [f32; 4],
    /// xy: shelter atlas origin, z: inverse cell size, w: current ground wetness.
    ground_wetness: [f32; 4],
    activity: [f32; 4],
    finish_flags: [f32; 4],
    brushes: [[f32; 4]; 4],
    ripples: [[f32; 4]; 8],
}

#[derive(Clone, Copy, Default)]
pub struct Interactions {
    pub actors: [[f32; 4]; 4],
    pub rings: [[f32; 4]; 8],
}
impl Renderer {
    pub fn interactions(&self, data: Interactions) {
        self.interactions.set(data)
    }
}

/// `ORIGINS_NO_TERRAIN_LIGHT=1`: terrain takes no point lights (the state before pass 296), for comparing.
fn no_terrain_light() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ORIGINS_NO_TERRAIN_LIGHT").is_some())
}

/// `ORIGINS_PROBE_AVG=1`: every draw reads the area's average probe and no cube map (the state before
/// pass 296), for comparing.
fn probe_average() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ORIGINS_PROBE_AVG").is_some())
}

/// `ORIGINS_SKY_DEBUG`: 1 draws no clouds, 2 no sun or moon disc, 3 neither (a debugging aid for the sky).
fn sky_debug() -> f32 {
    std::env::var("ORIGINS_SKY_DEBUG")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

/// The eye of a perspective view-projection: the point whose clip x, y and w are all zero. Zero for a
/// projection with no such point (the sun's orthographic one in the shadow pass).
fn eye_of(view_proj: &Mat4) -> Vec3 {
    let (r0, r1, r3) = (view_proj.row(0), view_proj.row(1), view_proj.row(3));
    let rows = glam::Mat3::from_cols(r0.truncate(), r1.truncate(), r3.truncate()).transpose();
    if rows.determinant().abs() < 1e-12 {
        return Vec3::ZERO;
    }
    -(rows.inverse() * Vec3::new(r0.w, r1.w, r3.w))
}

fn local_shadow_reaches_view(
    light: &PointLightSource,
    indoor_anchor: Option<Vec3>,
    camera: &Frustum,
) -> bool {
    indoor_anchor.map_or_else(
        || camera.intersects_sphere(light.position, light.radius),
        |anchor| light.position.distance_squared(anchor) < light.radius * light.radius,
    )
}

// Outdoors, prefer fixtures near the view. In a room, the shadow budget follows the
// controlled actor so turning in place does not swap the lights that cast its shadows.
fn local_light_score(
    light: &PointLightSource,
    view_proj: Option<Mat4>,
    focus: Vec3,
    retained: bool,
) -> f32 {
    let screen_weight = view_proj.map_or(1.0, |view_proj| {
        let clip = view_proj * light.position.extend(1.0);
        if clip.w > 1e-4 {
            let ndc = clip.truncate() / clip.w;
            1.0 / (1.0 + 2.0 * (ndc.x * ndc.x + ndc.y * ndc.y))
        } else {
            0.1
        }
    });
    light.color.max_element().sqrt() * screen_weight / (1.0 + light.position.distance(focus))
        * if retained { 1.2 } else { 1.0 }
}

// A fixed exposure per unsunned environment avoids pumping when an actor or torch
// crosses the camera. Average n^T M n over a unit sphere using E[n_i^2] = 1/3.
fn indoor_display_gain(lighting: &Lighting) -> f32 {
    let Some(probe) = lighting.probe else {
        return 1.0;
    };
    if lighting.sun_color.max_element() > 0.0 {
        return 1.0;
    }
    let irradiance =
        Vec3::from_array(probe.map(|m| (m.x_axis.x + m.y_axis.y + m.z_axis.z) / 3.0 + m.w_axis.w))
            + lighting.ambient;
    let mean = irradiance.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    if !mean.is_finite() || mean <= 0.0 {
        return 1.0;
    }
    (0.18 / mean).max(1.0).powf(1.0 / 2.2).min(1.15)
}

impl CameraUniform {
    fn new(
        view_proj: Mat4,
        lighting: &Lighting,
        time: f32,
        srgb: bool,
        shadow: Option<&shadow::Fit>,
        points: &[PointLightSource],
        probes: &[[Mat4; 3]],
    ) -> CameraUniform {
        let mut probe_sh = [[[0.0; 4]; 4]; MAX_PROBES * 3];
        for (i, matrices) in probes.iter().take(MAX_PROBES).enumerate() {
            for (k, m) in matrices.iter().enumerate() {
                probe_sh[i * 3 + k] = m.to_cols_array_2d();
            }
        }
        let mut point_pos = [[0.0; 4]; MAX_POINT_LIGHTS];
        let mut point_color = [[0.0; 4]; MAX_POINT_LIGHTS];
        let mut point_owner = [[0.0; 4]; MAX_POINT_LIGHTS];
        for (i, light) in points.iter().take(MAX_POINT_LIGHTS).enumerate() {
            point_pos[i] = light.position.extend(light.radius).to_array();
            point_color[i] = light.color.extend(light.bits() as f32).to_array();
            point_owner[i][0] = light.owner as f32;
        }
        static NO_CHARACTER_PROBE_AMBIENT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let no_character_probe_ambient = *NO_CHARACTER_PROBE_AMBIENT.get_or_init(|| {
            std::env::var("ORIGINS_DIAGNOSTIC_NO_CHARACTER_PROBE_AMBIENT").as_deref() == Ok("1")
        });
        let point_count = [
            points.len().min(MAX_POINT_LIGHTS) as f32,
            f32::from(u8::from(no_character_probe_ambient)),
            0.0,
            0.0,
        ];
        // The third row of a perspective view-projection's w-row is minus the camera's backward
        // axis, which is the direction towards the eye.
        let toward_eye = -view_proj.row(3).truncate().normalize_or_zero();
        CameraUniform {
            view_proj: view_proj.to_cols_array_2d(),
            sun_to: lighting.sun_to.extend(0.0).to_array(),
            sun_color: lighting.sun_color.extend(0.0).to_array(),
            ambient: lighting.ambient.extend(0.0).to_array(),
            lightmap: [lighting.lightmap_scale, 0.0, 0.0, 0.0],
            fog: lighting.fog_color.extend(lighting.fog_density).to_array(),
            fog_params: [lighting.fog_cap, time, f32::from(u8::from(srgb)), 0.0],
            view_dir: toward_eye.extend(0.0).to_array(),
            shadow_vp: shadow.map_or([Mat4::IDENTITY.to_cols_array_2d(); 2], |f| {
                [f.vp[0].to_cols_array_2d(), f.vp[1].to_cols_array_2d()]
            }),
            split: shadow.map_or([0.0; 4], |f| f.split.to_array()),
            shadow_params: [
                shadow.map_or(0.0, |f| match f.interior_light {
                    Some(light) if light.w < 0.0 => 3.0,
                    Some(_) => 2.0,
                    None => 1.0,
                }),
                shadow::lightmap_shadow_k(),
                // z: 1 leaves the point lights off terrain (`ORIGINS_NO_TERRAIN_LIGHT=1`, the pre 296 state)
                f32::from(u8::from(no_terrain_light())),
                shadow.map_or(0.0, |fit| fit.blend_half_width),
            ],
            interior_shadow_light: shadow
                .and_then(|f| f.interior_light)
                .unwrap_or(glam::Vec4::ZERO)
                .to_array(),
            local_shadow_info: [-1.0; 4],
            local_shadow_soft: [
                if std::env::var("ORIGINS_LOCAL_SHADOW_HARD").as_deref() == Ok("1") {
                    0.0
                } else {
                    0.12
                },
                f32::from(u8::from(
                    std::env::var("ORIGINS_LOCAL_SHADOW_QUALITY").as_deref() == Ok("high"),
                )),
                0.0,
                0.0,
            ],
            point_pos,
            point_color,
            point_count,
            char_sun: lighting
                .char_sun_color
                .extend(f32::from(u8::from(
                    lighting.probe.is_some() || !probes.is_empty(),
                )))
                .to_array(),
            probe: lighting.probe.map_or([[[0.0; 4]; 4]; 3], |m| {
                [
                    m[0].to_cols_array_2d(),
                    m[1].to_cols_array_2d(),
                    m[2].to_cols_array_2d(),
                ]
            }),
            eye: eye_of(&view_proj).extend(0.0).to_array(),
            sky_c: lighting.sky.c,
            sky_fog: lighting.sky.fog,
            sky_cloud: lighting.sky.cloud,
            sky_sun: lighting
                .sky
                .to_sun
                .extend(lighting.sky.body_size)
                .to_array(),
            sky_right: lighting.sky.right.extend(sky_debug()).to_array(),
            sky_up: lighting.sky.up.extend(0.0).to_array(),
            point_owner,
            probe_sh,
            actor_contacts: [[0.0; 4]; 16],
            actor_shadow_projection: [[0.0; 4]; 16],
            probe_rooms: [[[0.0; 4]; 3]; MAX_PROBES],
            wind: [0.0; 4],
            wind_space: [0.0; 4],
            water_wind: [0.0; 4],
            water_reflection_vp: Mat4::IDENTITY.to_cols_array_2d(),
            water_reflection: [0.0; 4],
            ground_wetness: [0.0; 4],
            activity: [0.; 4],
            finish_flags: [0.; 4],
            brushes: [[0.; 4]; 4],
            ripples: [[0.; 4]; 8],
        }
    }
}

/// Pipelines and layouts. Independent of any particular scene.
/// The pipelines of the scene at one sample count: the opaque, translucent and additive draws
/// (each static and skinned) and the particles. A renderer has one set for one target (see
/// [`Renderer::new_msaa`]).
pub(crate) struct PipelineSet {
    mirror: Option<wgpu::RenderPipeline>,
    opaque: wgpu::RenderPipeline,
    room: wgpu::RenderPipeline,
    terrain: wgpu::RenderPipeline,
    skinned: wgpu::RenderPipeline,
    /// The opaque pipelines of the alpha-tested draws (the only ones whose fragment stage discards).
    cutout: wgpu::RenderPipeline,
    cutout_skinned: wgpu::RenderPipeline,
    hair: [[wgpu::RenderPipeline; 4]; 2],
    depth_alpha: wgpu::RenderPipeline,
    depth_alpha_skinned: wgpu::RenderPipeline,
    eyelash: wgpu::RenderPipeline,
    eyelash_skinned: wgpu::RenderPipeline,
    /// Translucent pipelines: alpha blended (translucent and water draws) and additive.
    alpha: wgpu::RenderPipeline,
    alpha_skinned: wgpu::RenderPipeline,
    additive: wgpu::RenderPipeline,
    additive_skinned: wgpu::RenderPipeline,
    /// The sky dome and its clouds, seen from inside: no face culling (`Sky.sta`, `Clouds.sta`).
    sky: wgpu::RenderPipeline,
    clouds: wgpu::RenderPipeline,
    particles: ParticlePipelines,
}

/// The multisampled colour and depth targets of the main pass, for one view size. The colour is
/// resolved into the view the frame is drawn to.
struct MsaaTargets {
    size: (u32, u32),
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
}

/// Conservative current-frame volumes in which an off-camera actor can affect a shadow.
pub struct ShadowPoseRegions {
    sun: Vec<Frustum>,
    indirect: Vec<Frustum>,
    camera: Frustum,
    lights: Vec<(Vec3, f32)>,
    all: bool,
}

impl ShadowPoseRegions {
    pub fn intersects(&self, centre: Vec3, radius: f32) -> bool {
        self.all
            || self.sun.iter().any(|f| f.intersects_sphere(centre, radius))
            || (self.camera.intersects_sphere(centre, radius + 5.0)
                && self
                    .indirect
                    .iter()
                    .any(|f| f.intersects_sphere(centre, radius)))
            || self.lights.iter().any(|(p, r)| {
                centre.distance_squared(*p) <= (radius + r).powi(2)
                    && self.camera.intersects_shadow_cone(*p, centre, radius, *r)
            })
    }
}

pub struct Renderer {
    /// The pipelines at one sample count: the view's, and the depth of field's, which is drawn
    /// unsampled (see `draw_cleared`).
    single: PipelineSet,
    scene_format: wgpu::TextureFormat,
    overlay_set: std::sync::OnceLock<PipelineSet>,
    material_reflections: bool,
    mirror_targets: RefCell<Vec<MirrorTarget>>,
    mirror_layout: Option<wgpu::BindGroupLayout>,
    live_water_reflections: bool,
    water_target: RefCell<Option<WaterTarget>>,
    visible: RefCell<VisibleDraws>,
    empty_reflection: wgpu::TextureView,
    /// The pipelines of the main view when it is multisampled, and its sample count.
    multi: Option<(u32, PipelineSet)>,
    /// Builds the main view's pipelines at a sample count (see [`Renderer::set_samples`]).
    build_pipelines: Box<dyn Fn(u32, wgpu::TextureFormat) -> PipelineSet + Send + Sync>,
    msaa: RefCell<Option<MsaaTargets>>,
    /// The decal group 3 holds for a draw with no remote material (a white texel, never read).
    default_decal: wgpu::BindGroup,
    /// The layout of a particle texture's bind group, shared by the sets (see `effect_texture`).
    pub(crate) particle_texture_layout: wgpu::BindGroupLayout,
    pub(crate) camera_layout: wgpu::BindGroupLayout,
    pub(crate) object_layout: wgpu::BindGroupLayout,
    solid_shadow_layout: wgpu::BindGroupLayout,
    pub(crate) palette_layout: wgpu::BindGroupLayout,
    pub(crate) camera_buffer: wgpu::Buffer,
    pub(crate) camera_group: wgpu::BindGroup,
    /// The sun's depth maps and their pipelines (see `shadow.rs`).
    pub(crate) shadows: shadow::Shadows,
    indoor_shadow_enabled: bool,
    indoor_shadow_focus: Cell<Option<usize>>,
    indoor_shadow_light: Cell<Option<usize>>,
    local_shadow: Cell<[Option<shadow::LocalShadow>; shadow::LOCAL_LIGHTS]>,
    actor_contacts: RefCell<Vec<(u32, [f32; 4])>>,
    pub(crate) sampler: wgpu::Sampler,
    /// The sampler of the probes' cube maps: linear, between levels too, clamped at the edges.
    cube_sampler: wgpu::Sampler,
    /// The start of the renderer, for the time the water scrolls by.
    started: std::time::Instant,
    animation_time: Cell<Option<f32>>,
    /// Whether the output is sRGB-encoded (`ORIGINS_SRGB=1`), see `shader.wgsl`.
    srgb: bool,
    /// Enable the optional close-up eye catchlight during cinematic views.
    eye_catchlight: bool,
    /// Optional approximate indirect shadowing on close-up skin.
    face_indirect_shadows: Cell<bool>,
    directional_lightmaps: Cell<bool>,
    foliage_backlight: Cell<bool>,
    highlight_shoulder: Option<bool>,
    interior_exposure: bool,
    skin_scatter: Cell<bool>,
    skin_shading: bool,
    hair_shading: bool,
    dialogue_lighting: Cell<bool>,
    diagnostic_no_dialogue_scatter: Cell<bool>,
    /// The format of the targets the pipelines write to.
    color_format: wgpu::TextureFormat,
    /// The textures particles are drawn with, and the layers the next frames draw.
    pub(crate) effect_textures: particles::EffectTextures,
    pub(crate) layers: RefCell<Layers>,
    interactions: std::cell::Cell<Interactions>,
    /// The depth of field pass (see `dof.rs`) and the parameters of the frames it blurs, if any (set
    /// by [`Renderer::set_dof`]).
    contact: Option<crate::contact::Contact>,
    refraction_enabled: bool,
    refraction: RefCell<Option<crate::refraction::Refraction>>,
    dof: crate::dof::Dof,
    dof_params: Cell<Option<crate::dof::DofParams>>,
    cinematic_lighting: Cell<bool>,
    nearest_character_probe: Cell<bool>,
    /// The area's bloom pass (see `bloom.rs`); off with `ORIGINS_BLOOM=0`.
    bloom: crate::bloom::Bloom,
    fade_vision: std::cell::OnceCell<crate::fade_vision::FadeVision>,
    bloom_enabled: bool,
    /// The gamma curve of the main view (see `gamma.rs`): the scene is drawn into its frame when the gamma is not the
    /// identity, and the curve writes the frame to the target.
    gamma: crate::gamma::Curve,
    /// The `da_blurdesaturate` pass behind the book screens (see `panel_blur.rs`) and its fade, 0 to 1 (see
    /// [`Renderer::set_panel_blur`]).
    panel_blur: crate::panel_blur::PanelBlur,
    panel_blur_amount: Cell<f32>,
    /// The scene's point lights for the frames drawn from now on, in place of the scene's (see
    /// [`Renderer::set_point_override`]).
    point_override: RefCell<Option<Vec<PointLightSource>>>,
    /// The fog for the frames drawn from now on, in place of the area's: colour, density and cap (see
    /// [`Renderer::set_fog_override`]).
    fog_override: RefCell<Option<(Vec3, f32, f32)>>,
    /// The script's atmosphere edits ([`Renderer::set_atmosphere`]).
    atmosphere: RefCell<Vec<crate::sky::AtmoEdit>>,
    /// The bloom for the frames drawn from now on, in place of the area's (see [`Renderer::set_bloom_override`]).
    bloom_override: Cell<Option<crate::bloom::BloomParams>>,
    /// The colour matrix the main view's frames go through, set by the cutscenes' `da_hsvmatrix` tracks (see
    /// [`Renderer::set_colour_matrix`]).
    colour_matrix: Cell<Option<crate::gamma::ColourMatrix>>,
    /// The share of the previous frame the main view keeps, set by the cutscenes' `da_motionblur` tracks (see
    /// [`Renderer::set_motion_blur`]).
    motion_blur: Cell<Option<f32>>,
    /// The GPU timestamps of the passes, when the device has them (see [`GpuTiming`]).
    timing: Option<GpuTiming>,
}

/// Alpha blending: the colour is weighted by its alpha. The alpha of the target is kept opaque.
const ALPHA_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::SrcAlpha,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
};

/// Additive blending: the colour is added to the frame.
const ADDITIVE_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
};

/// A scene uploaded to the GPU.
pub struct GpuScene {
    /// Kept alive for the bind groups, which reference the views and textures.
    _textures: Vec<wgpu::Texture>,
    _views: Vec<wgpu::TextureView>,
    pub(crate) draws: Vec<GpuDraw>,
    terrain_lod: Vec<(Aabb, Rc<Cell<bool>>)>,
    /// Light for the lightmapped draws, written with the camera on every [`Renderer::draw`].
    lighting: Lighting,
    colour_curve: Option<std::sync::Arc<[[f32; 4]; 256]>>,
    fade_masks: Option<[usize; 2]>,
    /// The point lights of the scene (see [`Scene::points`]), written with the camera.
    points: Vec<PointLightSource>,
    light_picks: RefCell<PlacedLightPicks>,
    flicker_params: Vec<crate::scene::LightFlickerParams>,
    flicker: RefCell<(Option<f32>, Vec<crate::scene::LightFlicker>)>,
    /// Where each of the scene's light probes is, and its irradiance matrices (written with the camera).
    mirrors: Vec<MirrorPanel>,
    water_planes: Vec<usize>,
    water_occlusion: RefCell<Option<WaterOcclusion>>,
    wind: Option<crate::wind::Wind>,
    water_wind: Option<crate::wind::Wind>,
    ground_wetness: Option<[f32; 4]>,
    probe_positions: Vec<Vec3>,
    probe_rooms: [[[f32; 4]; 3]; MAX_PROBES],
    probe_sh: Vec<[Mat4; 3]>,
    /// The bounds of the scene's vertices, which the sun's depth range must cover.
    bounds: Aabb,
    /// Bone matrices for the skinned draws. Always at least one matrix, so the bind group is valid.
    palette: wgpu::Buffer,
    pub(crate) palette_group: wgpu::BindGroup,
    pub(crate) solid_shadow_group: wgpu::BindGroup,
    /// Number of matrices the palette buffer holds.
    palette_len: usize,
    /// The bind-pose box of the vertices each joint moves, for the joints of the skinned draws (in
    /// palette order). A palette write moves them into `posed`.
    bind_boxes: Vec<(usize, Aabb)>,
    /// The model-space box of each joint's bind box under the palette matrix now written, by
    /// palette index (empty for a joint with no box). The skinned draws' bounds are made of these
    /// (see [`GpuDraw::in_view`]). Kept as the palette is written, so it is never stale.
    pub(crate) posed: RefCell<PoseBounds>,
    /// The bytes of each GPU category, as uploaded (see `mem`).
    mem: Vec<crate::mem::Row>,
}

pub(crate) struct PoseBounds {
    boxes: Vec<Aabb>,
    revision: u64,
}

struct MirrorPanel {
    draw: usize,
    plane: glam::Vec4,
    bounds: Aabb,
    tinted: bool,
    indices: wgpu::Buffer,
    index_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MirrorUniform {
    view_proj: [[f32; 4]; 4],
    viewport: [f32; 4],
}

struct PlanarTarget {
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    camera: wgpu::Buffer,
    camera_group: wgpu::BindGroup,
}

impl PlanarTarget {
    fn new(renderer: &Renderer, gpu: &Gpu, side: u32) -> Self {
        let size = (side, side);
        let color = target_view(
            gpu,
            size,
            renderer.scene_format,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let depth = target_view(
            gpu,
            size,
            DEPTH_FORMAT,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let camera = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("planar reflection camera"),
            size: std::mem::size_of::<CameraUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let camera_group = camera_bind_group(
            &gpu.device,
            &renderer.camera_layout,
            &camera,
            &renderer.shadows,
            &renderer.empty_reflection,
        );
        Self { color, depth, camera, camera_group }
    }
}

struct WaterTarget {
    capture: PlanarTarget,
    main_group: wgpu::BindGroup,
}

/// Reuse the main pass's real water draw and depth test. A readback can finish
/// a frame later, so the render thread never waits on visibility.
struct WaterOcclusion {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    pending: Option<(Vec<usize>, mpsc::Receiver<bool>)>,
    visible: Vec<(usize, bool)>,
}

impl WaterOcclusion {
    const MAX_PLANES: usize = 32;

    fn new(gpu: &Gpu, planes: usize) -> Self {
        let count = planes.min(Self::MAX_PLANES) as u32;
        let buffer = |label, usage| gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label), size: u64::from(count) * 8, usage, mapped_at_creation: false,
        });
        Self {
            queries: gpu.device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("water occlusion"), ty: wgpu::QueryType::Occlusion, count,
            }),
            resolve: buffer("water occlusion resolve", wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            readback: buffer("water occlusion readback", wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ),
            pending: None,
            visible: Vec::new(),
        }
    }

    fn poll(&mut self, gpu: &Gpu) {
        let Some((_, receive)) = &self.pending else { return };
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        let Ok(success) = receive.try_recv() else { return };
        let (planes, _) = self.pending.take().unwrap();
        self.visible.clear();
        if success {
            let slice = self.readback.slice(..planes.len() as u64 * 8);
            let mapped = slice.get_mapped_range();
            self.visible.extend(planes.into_iter().zip(mapped.as_chunks::<8>().0.iter().map(|bytes| u64::from_le_bytes(*bytes) > 0)));
            drop(mapped);
            self.readback.unmap();
        }
    }

    fn resolve(&self, encoder: &mut wgpu::CommandEncoder, planes: usize) {
        encoder.resolve_query_set(&self.queries, 0..planes as u32, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.readback, 0, planes as u64 * 8);
    }

    fn request(&mut self, planes: Vec<usize>) {
        let (send, receive) = mpsc::channel();
        self.readback.slice(..planes.len() as u64 * 8).map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result.is_ok());
        });
        self.pending = Some((planes, receive));
    }
}

impl WaterTarget {
    fn new(renderer: &Renderer, gpu: &Gpu) -> Self {
        let capture = PlanarTarget::new(renderer, gpu, mirror::WATER_MAX_SIDE);
        let main_group = camera_bind_group(
            &gpu.device,
            &renderer.camera_layout,
            &renderer.camera_buffer,
            &renderer.shadows,
            &capture.color,
        );
        Self { capture, main_group }
    }
}

struct MirrorTarget {
    capture: PlanarTarget,
    uniform: wgpu::Buffer,
    overlay_group: wgpu::BindGroup,
}

impl MirrorTarget {
    fn new(renderer: &Renderer, gpu: &Gpu, layout: &wgpu::BindGroupLayout) -> Self {
        let capture = PlanarTarget::new(renderer, gpu, mirror::MAX_SIDE);
        let uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mirror viewport"),
            size: std::mem::size_of::<MirrorUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let overlay_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mirror overlay"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&capture.color),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        Self {
            capture,
            uniform,
            overlay_group,
        }
    }
}

fn camera_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    camera: &wgpu::Buffer,
    shadows: &shadow::Shadows,
    water_reflection: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("camera"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: camera.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&shadows.sample_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(&shadows.sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&shadows.local_view),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(water_reflection),
            },
        ],
    })
}

fn modulate_placed_lights(
    lights: &mut [PointLightSource],
    params: &[crate::scene::LightFlickerParams],
    state: &mut (Option<f32>, Vec<crate::scene::LightFlicker>),
    time: f32,
) {
    let dt = state.0.map_or(0.0, |last| (time - last).max(0.0));
    state.0 = Some(time);
    for ((point, params), flicker) in lights.iter_mut().zip(params).zip(&mut state.1) {
        point.color *= flicker.update(dt, *params);
    }
}

/// GPU scenes alive, counted up on upload and down on drop (see [`crate::mem`]).
pub static LIVE_GPU_SCENES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl Drop for GpuScene {
    fn drop(&mut self) {
        LIVE_GPU_SCENES.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl GpuScene {
    pub(crate) fn update_terrain_lod(&self, view_proj: &Mat4) {
        let eye = eye_of(view_proj);
        for (bounds, low) in &self.terrain_lod {
            let distance = eye.distance(eye.clamp(bounds.min, bounds.max));
            let next = terrain_low_at_distance(low.get(), distance);
            if next != low.get() {
                low.set(next);
                crate::shadow::STATIC_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
    /// The bytes of each GPU category of the scene, as uploaded (see [`crate::mem`]).
    pub fn mem_rows(&self) -> &[crate::mem::Row] {
        &self.mem
    }
}

fn terrain_low_at_distance(was_low: bool, distance: f32) -> bool {
    if was_low {
        distance > 80.0
    } else {
        distance > 100.0
    }
}

/// What a draw's object uniform holds besides its flags, which change with these.
#[derive(Clone, Copy)]
pub(crate) struct DrawState {
    pub transform: Mat4,
    pub highlight: bool,
    /// The fog of war of the room the draw belongs to, 0 to 1 (see [`Renderer::set_room_fog`]).
    pub fog: f32,
    pub pick_id: u32,
    /// The tag of the object the draw belongs to (0 for none), which the point lights of that
    /// object's effects match (see [`PointLightSource::owner`]).
    pub light_tag: u32,
    /// The point lights the engine's per-object choice gives the draw (see [`pick_lights`]), one more
    /// than their index in the frame's list (0: none); [`ALL_LIGHTS`] until a frame has chosen.
    pub lights: [u32; 4],
    /// The draw's remote material, if an effect has put one on it.
    pub remote: Option<RemoteMaterial>,
    /// Primary probe, one-based (0: area's average); characters also blend nearby probes.
    pub probe: u32,
    pub probe_blend: [[f32; 4]; MAX_PROBES / 4],
    pub probe_blended_sh: [[[f32; 4]; 4]; 3],
}

pub(crate) struct GpuDraw {
    /// Position and mode of the last probe selection; static draws need no repeated search.
    probe_selection: Cell<Option<(Vec3, bool)>>,
    /// The surface, which picks the pass and the pipeline.
    pub(crate) surface: Surface,
    /// The centre of the vertices in model space, for sorting the translucent draws.
    centre: glam::Vec3,
    /// Shared with the draws whose data is the same (see [`shared_buffer`]).
    pub(crate) vertices: Rc<wgpu::Buffer>,
    /// Second vertex buffer, present for a skinned draw, which uses the skinned pipeline.
    pub(crate) influences: Option<Rc<wgpu::Buffer>>,
    pub(crate) indices: Rc<wgpu::Buffer>,
    pub(crate) index_count: u32,
    /// The buffer of all the draws' object uniforms, and this draw's slot in it, rewritten by the
    /// `set_*` methods of [`Renderer`]. A draw binds its slot with a dynamic offset.
    objects: Rc<wgpu::Buffer>,
    pub(crate) uniform_offset: u32,
    /// The uniform's flags as uploaded. The highlight is added to them.
    flags: [f32; 4],
    /// The water constants as uploaded (zero for a draw that is not water).
    water: WaterParams,
    /// The terrain blend constants as uploaded, for a draw blended on the GPU.
    terrain: Option<TerrainParams>,
    /// Whether the draw has a normal map, which the shader reads (`object.ids.z`).
    normal_map: bool,
    /// Whether the draw has a specular mask, which the shader reads (`object.ids.w`).
    specular_map: bool,
    /// Whether the draw has an emissive mask (`object.ids.w` bit 1, second mask slot).
    emissive_map: bool,
    skin: u32,
    /// The aspect of the draw's relief map, 0 for none (`object.tflags.w`).
    relief: f32,
    metal: [f32; 4],
    /// The eye constants as uploaded (see [`Draw::eye`]), zero for other draws.
    eye: [f32; 4],
    /// The character falloff constants as uploaded (see [`Draw::falloff`]).
    falloff: [f32; 4],
    /// The reflection constants as uploaded (see [`Draw::reflection`]).
    reflection: [f32; 2],
    cloth_sheen: [f32; 4],
    plant_wind: [f32; 4],
    /// Whether the draw casts into the sun's shadow maps (see [`Draw::cast_shadow`]).
    pub(crate) cast_shadow: bool,
    /// Whether the draw skips the sun's shadow maps, as uploaded (see [`Draw::receive_shadow`]).
    no_receive_shadow: bool,
    pub(crate) state: Cell<DrawState>,
    /// Shared with the draws of the same diffuse and lightmap textures.
    pub(crate) group: Rc<wgpu::BindGroup>,
    /// The vertices' box in model space, for culling a static draw by its world transform. None
    /// for a skinned draw, whose vertices move with its pose (see `joints`).
    local_bounds: Option<Aabb>,
    /// The box of `local_bounds` under the draw's transform, kept up to date by
    /// [`set_world_bounds`] so a frame's culling does not transform the corners again.
    pub(crate) world: Cell<Aabb>,
    /// For a skinned draw whose weights are normalised: the palette matrices its vertices take a
    /// weight from. Its vertices lie in the boxes those matrices move the joints' bind-pose boxes
    /// to (see [`GpuScene::posed`] and [`skin_box`]). None for a static draw, and for a skinned
    /// draw that cannot be bounded: that is always in view, and its owner culls it.
    joints: Option<Vec<u32>>,
    /// World-space posed bounds, reused by the camera, reflections, and shadow views.
    posed_world: Cell<Option<(u64, Option<Aabb>)>>,
    /// Set by [`Renderer::set_hidden`]: a hidden draw is not drawn.
    hidden: Cell<bool>,
    tree_lod: Option<crate::trees::TreeDrawLod>,
    terrain_lod: Option<(Rc<Cell<bool>>, bool)>,
}

/// What a render pass has bound last, so a draw that uses the same pipeline or buffers does not
/// bind them again. A crowd of draws shares a few pipelines and meshes, and each bind is a call
/// into wgpu.
#[derive(Default)]
pub(crate) struct Bound<'a> {
    pipeline: Option<&'a wgpu::RenderPipeline>,
    vertices: Option<&'a Rc<wgpu::Buffer>>,
    influences: Option<&'a Rc<wgpu::Buffer>>,
    indices: Option<&'a Rc<wgpu::Buffer>>,
}

impl<'a> Bound<'a> {
    /// Draw `draw` with `pipeline` in `pass`, binding only what differs from the last draw.
    pub(crate) fn draw(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &'a wgpu::RenderPipeline,
        draw: &'a GpuDraw,
    ) {
        self.bind(pass, pipeline, draw, &draw.group);
        pass.draw_indexed(0..draw.index_count, 0, 0..1);
    }

    pub(crate) fn shadow(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &'a wgpu::RenderPipeline,
        draw: &'a GpuDraw,
        scene: &GpuScene,
    ) {
        let group = if draw.cutout() {
            &*draw.group
        } else {
            &scene.solid_shadow_group
        };
        self.bind(pass, pipeline, draw, group);
        pass.draw_indexed(0..draw.index_count, 0, 0..1);
    }

    fn bind(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &'a wgpu::RenderPipeline,
        draw: &'a GpuDraw,
        group: &wgpu::BindGroup,
    ) {
        if !self.pipeline.is_some_and(|p| std::ptr::eq(p, pipeline)) {
            pass.set_pipeline(pipeline);
            self.pipeline = Some(pipeline);
        }
        if let Some(influences) = &draw.influences {
            if !self.influences.is_some_and(|b| Rc::ptr_eq(b, influences)) {
                pass.set_vertex_buffer(1, influences.slice(..));
                self.influences = Some(influences);
            }
        }
        pass.set_bind_group(1, group, &[draw.uniform_offset]);
        if !self.vertices.is_some_and(|b| Rc::ptr_eq(b, &draw.vertices)) {
            pass.set_vertex_buffer(0, draw.vertices.slice(..));
            self.vertices = Some(&draw.vertices);
        }
        if !self.indices.is_some_and(|b| Rc::ptr_eq(b, &draw.indices)) {
            pass.set_index_buffer(draw.indices.slice(..), wgpu::IndexFormat::Uint16);
            self.indices = Some(&draw.indices);
        }
    }
}

impl GpuDraw {
    /// Whether the draw is alpha-tested (the uniform's flags z, see [`ObjectUniform`]).
    pub(crate) fn cutout(&self) -> bool {
        self.flags[2] > 0.5
    }

    /// Whether the draw is drawn this frame: not hidden, and possibly in view. `posed` is the
    /// scene's [`GpuScene::posed`], borrowed by the caller for the pass.
    pub(crate) fn drawn(&self, frustum: &Frustum, posed: &PoseBounds) -> bool {
        !self.hidden.get() && self.lod_visible() && self.in_view(frustum, posed)
    }

    pub(crate) fn lod_visible(&self) -> bool {
        self.terrain_lod
            .as_ref()
            .is_none_or(|(low, is_low)| low.get() == *is_low)
    }

    /// Whether the draw may be in view. A static draw's box, moved by its transform, must meet
    /// the frustum. A skinned draw's box is the one its joints' posed boxes make, moved by its
    /// transform. A skinned draw that cannot be bounded is always taken
    /// to be, since its owner culls it.
    pub(crate) fn in_view(&self, frustum: &Frustum, posed: &PoseBounds) -> bool {
        if self.local_bounds.is_none() {
            let Some(joints) = self.joints.as_deref() else {
                return true;
            };
            let world = match self.posed_world.get() {
                Some((revision, world)) if revision == posed.revision => world,
                _ => {
                    let world = skin_box(joints, &posed.boxes)
                        .map(|local| world_bounds(Some(local), self.state.get().transform));
                    self.posed_world.set(Some((posed.revision, world)));
                    world
                }
            };
            return world.is_none_or(|b| frustum.intersects_aabb(b.min, b.max));
        }
        let world = self.world.get();
        if world.min.x > world.max.x {
            return false;
        }
        frustum.intersects_aabb(world.min, world.max)
    }

    /// Write the object uniform of the draw's current state.
    fn write(&self, gpu: &Gpu) {
        let state = self.state.get();
        let mut flags = self.flags;
        flags[3] = 2.0 * f32::from(u8::from(state.highlight)) + state.fog.clamp(0.0, 1.0);
        let uniform = object_uniform(
            state.transform,
            flags,
            state.pick_id,
            self.surface.code(),
            self.water,
            DrawMaps {
                normal: self.normal_map,
                specular: self.specular_map,
                emissive: self.emissive_map,
                skin: self.skin,
                terrain: self.terrain,
                remote: state.remote,
                light_tag: state.light_tag,
                character: self.influences.is_some(),
                lights: state.lights,
                eye: self.eye,
                falloff: self.falloff,
                probe: state.probe,
                probe_blend: state.probe_blend,
                probe_blended_sh: state.probe_blended_sh,
                reflection: self.reflection,
                no_receive_shadow: self.no_receive_shadow,
                relief: self.relief,
                metal: self.metal,
                cloth_sheen: self.cloth_sheen,
                plant_wind: self.plant_wind,
            },
        );
        gpu.queue.write_buffer(
            &self.objects,
            u64::from(self.uniform_offset),
            bytemuck::bytes_of(&uniform),
        );
    }
}

/// The sample count the device allows at or below `samples` for the colour and depth formats (8 falls to 4, then 2; a 2x
/// the device lacks is the 4x it has, as the nearest). 1 (off) is always allowed. WebGPU guarantees 1 and 4 samples; 2 and
/// 8 need the device feature that reads the adapter's own flags (requested with the device).
fn usable_samples(gpu: &Gpu, color_format: wgpu::TextureFormat, samples: u32) -> u32 {
    let adapter_flags = gpu
        .device
        .features()
        .contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES);
    let supported = |format: wgpu::TextureFormat, count: u32| {
        (count == 4 || adapter_flags)
            && gpu
                .adapter
                .get_texture_format_features(format)
                .flags
                .sample_count_supported(count)
    };
    let usable = |count: u32| supported(color_format, count) && supported(DEPTH_FORMAT, count);
    if samples <= 1 {
        1
    } else {
        [8, 4, 2]
            .into_iter()
            .filter(|&count| count <= samples)
            .find(|&count| usable(count))
            .or_else(|| usable(4).then_some(4))
            .unwrap_or(1)
    }
}

impl Renderer {
    /// A renderer that writes to targets of `color_format`.
    pub fn new(gpu: &Gpu, color_format: wgpu::TextureFormat) -> Renderer {
        Renderer::create(gpu, color_format, 1)
    }

    /// A renderer whose main view is drawn with `samples` samples per pixel (4 for 4x MSAA), when
    /// the device supports them for the colour and depth formats; otherwise one sample. The
    /// portraits and the other pictures use [`Renderer::new`], which is never multisampled, since
    /// their targets are not the main view's.
    pub fn new_msaa(gpu: &Gpu, color_format: wgpu::TextureFormat, samples: u32) -> Renderer {
        Renderer::create(
            gpu,
            color_format,
            usable_samples(gpu, color_format, samples),
        )
    }

    /// Draw the main view with `samples` samples per pixel from the next frame (the Options screen's anti-aliasing,
    /// applied at OK): the pipelines of the new count are built, the multisampled targets made again. Returns the count
    /// the device allowed. The scenes already uploaded keep working: their bind groups do not depend on the count.
    pub fn set_samples(&mut self, gpu: &Gpu, samples: u32) -> u32 {
        let samples = usable_samples(gpu, self.scene_format, samples);
        if samples == self.samples() {
            return samples;
        }
        self.multi =
            (samples > 1).then(|| (samples, (self.build_pipelines)(samples, self.scene_format)));
        *self.msaa.borrow_mut() = None;
        samples
    }

    /// The samples per pixel the main view is drawn with: what [`Renderer::new_msaa`] settled on (1 when not multisampled).
    pub fn samples(&self) -> u32 {
        self.multi.as_ref().map_or(1, |(samples, _)| *samples)
    }

    fn create(gpu: &Gpu, color_format: wgpu::TextureFormat, samples: u32) -> Renderer {
        Self::create_with_material_reflections(gpu, color_format, samples, material_reflections())
    }

    fn create_with_material_reflections(
        gpu: &Gpu,
        color_format: wgpu::TextureFormat,
        samples: u32,
        material_reflections: bool,
    ) -> Self {
        let device = &gpu.device;
        let shader_source = if material_reflections {
            std::borrow::Cow::Owned(SHADER.replacen(
                "MATERIAL_REFLECTIONS = false",
                "MATERIAL_REFLECTIONS = true",
                1,
            ))
        } else {
            std::borrow::Cow::Borrowed(SHADER)
        };
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("viewer shader"),
            source: wgpu::ShaderSource::Wgsl(shader_source.as_ref().into()),
        });

        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let shadow_camera_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("shadow camera"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                        ty: uniform,
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 4,
                        visibility: wgpu::ShaderStages::VERTEX,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: true,
                            min_binding_size: wgpu::BufferSize::new(64),
                        },
                        count: None,
                    },
                ],
            });
        // The main camera group: the uniform, then the sun's depth maps and their comparison sampler.
        let camera_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("camera"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: uniform,
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        // The object uniforms of all the draws share one buffer, each draw at its own offset
        let object_uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: None,
        };
        let object_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("object"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: object_uniform,
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture_entry(4),
                texture_entry(5),
                // The terrain blend's masks: tile codes, then the weights of tiles 0 to 3 and 4 to 7.
                texture_entry(6),
                texture_entry(7),
                texture_entry(8),
            ],
        });

        // Group 2 is the scene's own: the skin palette, light-probe cube maps, and rain shelter.
        let palette_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("palette"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::CubeArray,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        // The decal of a draw's remote material is group 3 (an effect texture's group, see
        // `particles::texture_layout`); a static draw has the palette's group 2 bound and ignores it.
        let particle_texture_layout = particles::texture_layout(device);
        let static_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("viewer"),
            bind_group_layouts: &[
                &camera_layout,
                &object_layout,
                &palette_layout,
                &particle_texture_layout,
            ],
            push_constant_ranges: &[],
        });
        let mirror_layout = material_reflections.then(|| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("mirror reflection"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                        ty: uniform,
                        count: None,
                    },
                    texture_entry(1),
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            })
        });
        let mirror_pipeline = mirror_layout.as_ref().map(|capture| {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("mirror"),
                source: wgpu::ShaderSource::Wgsl(MIRROR_SHADER.into()),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("mirror"),
                bind_group_layouts: &[&camera_layout, &object_layout, capture],
                push_constant_ranges: &[],
            });
            (shader, layout)
        });
        let static_buffers = [wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &VERTEX_ATTRIBUTES,
        }];
        let skinned_buffers = [
            wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &VERTEX_ATTRIBUTES,
            },
            wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Influence>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &SKIN_ATTRIBUTES,
            },
        ];
        let skinned_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("viewer skinned"),
            bind_group_layouts: &[
                &camera_layout,
                &object_layout,
                &palette_layout,
                &particle_texture_layout,
            ],
            push_constant_ranges: &[],
        });
        // The depth passes bind a light projection and leave the main camera uniform intact.
        // A solid caster has no fragment stage. Bind only the dynamic uniform
        // instead of revalidating seven unused textures and a sampler per draw.
        let solid_shadow_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("solid shadow object"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: object_uniform,
                count: None,
            }],
        });
        let caster_layouts = |objects: &wgpu::BindGroupLayout| {
            let layout = |groups: &[&wgpu::BindGroupLayout]| {
                device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("viewer shadow"),
                    bind_group_layouts: groups,
                    push_constant_ranges: &[],
                })
            };
            [
                layout(&[&shadow_camera_layout, objects]),
                layout(&[&shadow_camera_layout, objects, &palette_layout]),
            ]
        };
        let solid_layouts = caster_layouts(&solid_shadow_layout);
        let cutout_layouts = caster_layouts(&object_layout);
        let camera_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("camera"),
            size: std::mem::size_of::<CameraUniform>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // Shadow casters use the light matrix and its own depth convention.
        let shadow_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("viewer shadow shader"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    "@group(0) @binding(4) var<uniform> shadow_view_proj: mat4x4<f32>;\n",
                    "fn project_world(world: vec4<f32>) -> vec4<f32> { return shadow_view_proj * world; }\n",
                    include_str!("shader.wgsl")
                )
                .into(),
            ),
        });
        let shadows = shadow::Shadows::new(
            device,
            &shadow_shader,
            &solid_layouts,
            &cutout_layouts,
            &shadow_camera_layout,
            &camera_buffer,
        );

        // The scene's pipelines at one sample count (see `PipelineSet`).
        // The closure owns clones of what it builds from, so the Options screen can ask for another sample count later
        // (`Renderer::set_samples`).
        let build: Box<dyn Fn(u32, wgpu::TextureFormat) -> PipelineSet + Send + Sync> = {
            let device = device.clone();
            let shader = shader.clone();
            let static_layout = static_layout.clone();
            let skinned_layout = skinned_layout.clone();
            let camera_layout = camera_layout.clone();
            let particle_texture_layout = particle_texture_layout.clone();
            let static_buffers = static_buffers.clone();
            let skinned_buffers = skinned_buffers.clone();
            Box::new(move |samples: u32,color_format:wgpu::TextureFormat| -> PipelineSet {
                let device = &device;
                // The opaque draws that are not alpha-tested take a fragment stage with no `discard`: a
                // stage that can discard loses the GPU's early hidden-surface removal, so every hidden
                // fragment of the scene was shaded (GPU main pass 9.9 against 3.3 ms, King's camp night).
                let solid = |label, layout, vertex: &str, alpha_test: bool, baked: u8| {
                    let buffers: &[wgpu::VertexBufferLayout<'_>] = if vertex == "vs_skinned" {
                        &skinned_buffers
                    } else {
                        &static_buffers
                    };
                    make_pipeline_constants(
                        device,
                        &shader,
                        Pipeline {
                            label,
                            layout,
                            vertex,
                            fragment: "fs_main",
                            format: color_format,
                            samples,
                        },
                        buffers,
                        None,
                        true,
                        Some(wgpu::Face::Back),
                        &[
                            ("ALPHA_TEST", f64::from(u8::from(alpha_test))),
                            ("BAKED", f64::from(baked)),
                        ],
                    )
                };
                let opaque = solid("viewer", &static_layout, "vs_main", false, 0);
                let skinned = solid("viewer skinned", &skinned_layout, "vs_skinned", false, 0);
                let cutout = solid("viewer cutout", &static_layout, "vs_main", true, 0);
                let cutout_skinned =
                    solid("viewer cutout skinned", &skinned_layout, "vs_skinned", true, 0);
                let depth_blend = |label, layout, vertex: &str, cull| {
                    let buffers: &[wgpu::VertexBufferLayout<'_>] = if vertex == "vs_skinned" {
                        &skinned_buffers
                    } else {
                        &static_buffers
                    };
                    make_pipeline_constants(
                        device,
                        &shader,
                        Pipeline {
                            label,
                            layout,
                            vertex,
                            fragment: "fs_main",
                            format: color_format,
                            samples,
                        },
                        buffers,
                        Some(ALPHA_BLEND),
                        true,
                        cull,
                        &[("ALPHA_TEST", 1.0)],
                    )
                };
                let eyelash = depth_blend("viewer eyelash", &static_layout, "vs_main", None);
                let eyelash_skinned = depth_blend(
                    "viewer eyelash skinned",
                    &skinned_layout,
                    "vs_skinned",
                    None,
                );
                // The translucent pipelines: the same shader, blended, and without depth writes.
                let translucent = |label, layout, vertex: &str, blend| {
                    let buffers: &[wgpu::VertexBufferLayout<'_>] = if vertex == "vs_skinned" {
                        &skinned_buffers
                    } else {
                        &static_buffers
                    };
                    make_pipeline_with(
                        device,
                        &shader,
                        Pipeline {
                            label,
                            layout,
                            vertex,
                            fragment: "fs_main",
                            format: color_format,
                            samples,
                        },
                        buffers,
                        Some(blend),
                        false,
                    )
                };
                // HairAlpha's four authored passes: depth-only core, color at equal
                // depth, then both sides of the translucent fringe.
                let hair_pipelines = |layout, vertex: &str| {
                    let buffers: &[wgpu::VertexBufferLayout<'_>] = if vertex == "vs_skinned" {
                        &skinned_buffers
                    } else {
                        &static_buffers
                    };
                    std::array::from_fn(|i| {
                        let labels = ["hair depth", "hair core", "hair back", "hair front"];
                        make_pipeline_constants(
                            device,
                            &shader,
                            Pipeline {
                                label: labels[i],
                                layout,
                                vertex,
                                fragment: "fs_main",
                                format: color_format,
                                samples,
                            },
                            buffers,
                            (i >= 2).then_some(ALPHA_BLEND),
                            i == 0 || i == 3,
                            match i {
                                2 => Some(wgpu::Face::Front),
                                3 => Some(wgpu::Face::Back),
                                _ => None,
                            },
                            &[("ALPHA_TEST", f64::from(u8::from(i == 0)))],
                        )
                    })
                };
                let hair = [
                    hair_pipelines(&static_layout, "vs_main"),
                    hair_pipelines(&skinned_layout, "vs_skinned"),
                ];
                let mirror = mirror_pipeline.as_ref().map(|(shader, layout)| {
                    make_pipeline_full(
                        device,
                        shader,
                        Pipeline {
                            label: "mirror",
                            layout,
                            vertex: "vs_mirror",
                            fragment: "fs_mirror",
                            format: color_format,
                            samples,
                        },
                        &static_buffers,
                        Some(ALPHA_BLEND),
                        false,
                        Some(wgpu::Face::Back),
                    )
                });
                PipelineSet {
                    mirror,
                    hair,
                    opaque,
                    room: solid("viewer room", &static_layout, "vs_main", false, 1),
                    terrain: solid("viewer terrain", &static_layout, "vs_main", false, 2),
                    skinned,
                    cutout,
                    cutout_skinned,
                    depth_alpha: depth_blend(
                        "viewer alpha depth",
                        &static_layout,
                        "vs_main",
                        Some(wgpu::Face::Back),
                    ),
                    depth_alpha_skinned: depth_blend(
                        "viewer alpha depth skinned",
                        &skinned_layout,
                        "vs_skinned",
                        Some(wgpu::Face::Back),
                    ),
                    eyelash,
                    eyelash_skinned,
                    alpha: translucent("viewer alpha", &static_layout, "vs_main", ALPHA_BLEND),
                    alpha_skinned: translucent(
                        "viewer alpha skinned",
                        &skinned_layout,
                        "vs_skinned",
                        ALPHA_BLEND,
                    ),
                    sky: make_pipeline_full(
                        device,
                        &shader,
                        Pipeline {
                            label: "viewer sky",
                            layout: &static_layout,
                            vertex: "vs_sky",
                            fragment: "fs_main",
                            format: color_format,
                            samples,
                        },
                        &static_buffers,
                        None,
                        false,
                        None,
                    ),
                    clouds: make_pipeline_full(
                        device,
                        &shader,
                        Pipeline {
                            label: "viewer clouds",
                            layout: &static_layout,
                            vertex: "vs_sky",
                            fragment: "fs_main",
                            format: color_format,
                            samples,
                        },
                        &static_buffers,
                        Some(ALPHA_BLEND),
                        false,
                        None,
                    ),
                    additive: translucent(
                        "viewer additive",
                        &static_layout,
                        "vs_main",
                        ADDITIVE_BLEND,
                    ),
                    additive_skinned: translucent(
                        "viewer additive skinned",
                        &skinned_layout,
                        "vs_skinned",
                        ADDITIVE_BLEND,
                    ),
                    particles: ParticlePipelines::new(
                        device,
                        &camera_layout,
                        &particle_texture_layout,
                        color_format,
                        samples,
                    ),
                }
            })
        };
        let scene_format = if crate::features::HDR_TONE.on() {
            wgpu::TextureFormat::Rgba16Float
        } else {
            color_format
        };
        let samples = usable_samples(gpu, scene_format, samples);
        let single = build(1, scene_format);
        let multi = (samples > 1).then(|| (samples, build(samples, scene_format)));

        let empty_reflection = target_view(gpu, (1, 1), OFFSCREEN_FORMAT, 1, wgpu::TextureUsages::TEXTURE_BINDING);
        let camera_group = camera_bind_group(device, &camera_layout, &camera_buffer, &shadows, &empty_reflection);

        let (anisotropy, mip_filter) = texture_filtering();
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("viewer"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: mip_filter,
            anisotropy_clamp: anisotropy,
            ..Default::default()
        });

        let cube_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("probe cube"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let default_decal = particles::white_texture_group(gpu, &particle_texture_layout, &sampler);
        Renderer {
            single,
            scene_format,
            overlay_set: Default::default(),
            material_reflections,
            mirror_targets: RefCell::new(Vec::new()),
            mirror_layout,
            live_water_reflections: LIVE_WATER_REFLECTIONS.load(std::sync::atomic::Ordering::Relaxed),
            water_target: RefCell::new(None),
            visible: RefCell::new(VisibleDraws::default()),
            empty_reflection,
            multi,
            build_pipelines: build,
            msaa: RefCell::new(None),
            default_decal,
            particle_texture_layout,
            camera_layout,
            object_layout,
            solid_shadow_layout,
            palette_layout,
            camera_buffer,
            camera_group,
            shadows,
            indoor_shadow_enabled: std::env::var("ORIGINS_INTERIOR_SHADOWS").as_deref() == Ok("1"),
            indoor_shadow_focus: Cell::new(None),
            indoor_shadow_light: Cell::new(None),
            local_shadow: Cell::new([None; shadow::LOCAL_LIGHTS]),
            actor_contacts: RefCell::new(Vec::new()),
            sampler,
            cube_sampler,
            started: std::time::Instant::now(),
            animation_time: Cell::new(None),
            srgb: std::env::var("ORIGINS_SRGB").is_ok_and(|v| v == "1"),
            eye_catchlight: std::env::var("ORIGINS_EYE_CATCHLIGHT").is_ok_and(|v| v == "1"),
            interior_exposure: std::env::var("ORIGINS_INTERIOR_EXPOSURE").as_deref() == Ok("1"),
            highlight_shoulder: std::env::var("ORIGINS_HIGHLIGHT_SHOULDER").ok().map(|value| value == "1"),
            foliage_backlight: Cell::new(
                std::env::var("ORIGINS_FOLIAGE_BACKLIGHT").as_deref() == Ok("1"),
            ),
            directional_lightmaps: Cell::new(
                std::env::var("ORIGINS_DIRECTIONAL_LIGHTMAPS").as_deref() == Ok("1"),
            ),
            face_indirect_shadows: Cell::new(
                std::env::var("ORIGINS_FACE_INDIRECT_SHADOWS").is_ok_and(|v| v == "1"),
            ),
            skin_scatter: Cell::new(
                std::env::var("ORIGINS_SKIN_SCATTER")
                    .is_ok_and(|v| v.parse::<f32>().is_ok_and(|v| v > 0.5)),
            ),
            skin_shading: crate::assets::skin_shading_enabled(),
            hair_shading: HAIR_SHADING.load(std::sync::atomic::Ordering::Relaxed),
            dialogue_lighting: Cell::new(false),
            diagnostic_no_dialogue_scatter: Cell::new(
                std::env::var("ORIGINS_DIAGNOSTIC_NO_DIALOGUE_SCATTER").as_deref() == Ok("1"),
            ),
            color_format,
            effect_textures: Default::default(),
            layers: RefCell::new(Layers::default()),
            interactions: Default::default(),
            refraction_enabled: std::env::var("ORIGINS_REFRACTION").as_deref() != Ok("0"),
            refraction: RefCell::new(None),
            contact: (crate::features::GTAO.on()
                || std::env::var("ORIGINS_CONTACT_SHADOWS").as_deref() == Ok("1"))
            .then(|| crate::contact::Contact::new(gpu, scene_format)),
            dof: crate::dof::Dof::new(&gpu.device, scene_format),
            dof_params: Cell::new(None),
            cinematic_lighting: Cell::new(false),
            nearest_character_probe: Cell::new(
                std::env::var("ORIGINS_CHARACTER_PROBE_BLEND").as_deref() == Ok("0"),
            ),
            bloom: crate::bloom::Bloom::new(&gpu.device, color_format, scene_format),
            fade_vision: std::cell::OnceCell::new(),
            bloom_enabled: std::env::var("ORIGINS_BLOOM").map_or(true, |v| v != "0"),
            gamma: crate::gamma::Curve::new(&gpu.device, color_format),
            panel_blur: crate::panel_blur::PanelBlur::new(&gpu.device, color_format),
            panel_blur_amount: Cell::new(0.0),
            point_override: RefCell::new(None),
            fog_override: RefCell::new(None),
            atmosphere: RefCell::new(Vec::new()),
            bloom_override: Cell::new(None),
            colour_matrix: Cell::new(None),
            motion_blur: Cell::new(None),
            timing: GpuTiming::new(gpu),
        }
    }

    /// Light the frames drawn from now on with `points` in place of the scene's point lights, or with
    /// the scene's own (`None`). Used by the cutscenes' light tracks.
    pub fn set_point_override(&self, points: Option<Vec<PointLightSource>>) {
        *self.point_override.borrow_mut() = points;
    }

    /// Draw the frames from now on with a script's `SetAtmosphere` calls applied over the area's atmosphere (empty is the area's
    /// own). A cutscene's fog track (`set_fog_override`) still wins for the fog.
    pub fn set_atmosphere(&self, edits: &[crate::sky::AtmoEdit]) {
        let mut now = self.atmosphere.borrow_mut();
        if now.as_slice() != edits {
            *now = edits.to_vec();
        }
    }

    /// Fog the frames drawn from now on with `fog` = (colour, density, cap), in place of the area's
    /// fog, or the area's own (`None`). The density and the cap take the area's meaning (`Lighting`).
    /// Used by the cutscenes' fog tracks.
    pub fn set_fog_override(&self, fog: Option<(Vec3, f32, f32)>) {
        *self.fog_override.borrow_mut() = fog;
    }

    /// Bloom the frames drawn from now on with `params` in place of the area's bloom, or the area's own (`None`). Used
    /// by the cutscenes' `da_bloom` tracks.
    pub fn set_bloom_override(&self, params: Option<crate::bloom::BloomParams>) {
        self.bloom_override.set(params);
    }

    /// Pass the main view's frames through the colour `matrix` from now on, or none (`None`). Used by the cutscenes'
    /// `da_hsvmatrix` tracks; a picture drawn into a texture is not changed.
    pub fn set_colour_matrix(&self, matrix: Option<crate::gamma::ColourMatrix>) {
        self.colour_matrix.set(matrix);
    }

    /// Blur and desaturate the main view's frames by `amount` (0 to 1) from now on, as `da_blurdesaturate` does behind
    /// an open panel (see `panel_blur.rs`); 0 draws the frame as it is. The caller fades the amount over
    /// [`crate::panel_blur::FADE_SECONDS`].
    pub fn set_panel_blur(&self, amount: f32) {
        self.panel_blur_amount.set(amount.clamp(0.0, 1.0));
    }

    /// Mix `share` (0 to 0.99) of the previous frame into the main view's frames from now on, or none (`None`): the
    /// cutscenes' `da_motionblur` track. A picture drawn into a texture is not changed.
    pub fn set_motion_blur(&self, share: Option<f32>) {
        self.motion_blur
            .set(share.map(crate::gamma::motion_blur_share));
    }

    /// Mark a dialogue or cutscene for opt-in cinematic material lighting.
    /// Select nearest-only character probes for comparisons with the previous renderer.
    pub fn set_nearest_character_probe(&self, enabled: bool) {
        self.nearest_character_probe.set(enabled);
    }

    /// Dialogue skin scattering is independent of cinematic presentation options.
    pub fn set_dialogue_lighting(&self, enabled: bool) {
        self.dialogue_lighting.set(enabled);
    }

    pub fn set_cinematic_lighting(&self, enabled: bool) {
        self.cinematic_lighting.set(enabled);
    }

    /// Let authored normal maps respond to spatial changes in the baked light.
    /// Override shader animation time for reproducible offscreen frames; None uses wall time.
    pub fn set_animation_time(&self, time: Option<f32>) {
        self.animation_time.set(time);
    }

    pub fn set_foliage_backlight(&self, enabled: bool) {
        self.foliage_backlight.set(enabled);
    }

    /// Whether this scene can need posed geometry outside the camera for a shadow pass.
    pub fn needs_offscreen_shadow_poses(&self, scene: &GpuScene) -> bool {
        self.shadows.local_enabled
            || (self.shadows.enabled
                && (self.indoor_shadow_enabled
                    || !self.actor_contacts.borrow().is_empty()
                    || scene.lighting.sun_color.length_squared() > 0.0))
    }

    /// Build conservative shadow-caster regions from this frame's camera and current lights.
    pub fn shadow_pose_regions(&self, scene: &GpuScene, view_proj: Mat4) -> ShadowPoseRegions {
        let camera = Frustum::new(view_proj);
        let mut regions = ShadowPoseRegions {
            sun: Vec::new(),
            indirect: Vec::new(),
            camera,
            lights: Vec::new(),
            all: false,
        };
        if self.shadows.enabled {
            if let Some(fit) = shadow::fit(
                view_proj,
                &scene.lighting,
                &scene.bounds,
                shadow::SPLIT_DISTANCE,
                self.shadows.blend_half_width,
            ) {
                regions.sun.extend(fit.vp.into_iter().map(Frustum::new));
            } else if scene.lighting.sun_color.length_squared() <= 0.0 {
                if let Some(fit) = self.actor_shadow_fit() {
                    regions.indirect.push(Frustum::new(fit.vp[0]));
                } else if self.indoor_shadow_enabled {
                    // The legacy focus direction is selected later in the frame.
                    regions.all = true;
                }
            }
        }
        if self.shadows.local_enabled {
            let anchor = self.indoor_shadow_anchor(scene);
            let override_points = self.point_override.borrow();
            let layers = self.layers.borrow();
            for light in override_points
                .as_deref()
                .unwrap_or(&scene.points)
                .iter()
                .chain(&layers.lights)
            {
                if light.position.is_finite()
                    && light.radius.is_finite()
                    && light.radius > 0.15
                    && light.color.max_element() > 0.0
                    && local_shadow_reaches_view(light, anchor, &regions.camera)
                {
                    regions.lights.push((light.position, light.radius));
                }
            }
        }
        static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if std::env::var_os("ORIGINS_POSE_REGION_LOG").is_some()
            && !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            eprintln!(
                "pose regions: {} sun, {} indirect, all {}, lights {:?}",
                regions.sun.len(),
                regions.indirect.len(),
                regions.all,
                regions.lights
            );
        }
        regions
    }

    fn indoor_shadow_anchor(&self, scene: &GpuScene) -> Option<Vec3> {
        if scene.lighting.sun_color.length_squared() > 0.0 {
            return None;
        }
        self.actor_contacts
            .borrow()
            .first()
            .map(|&(_, [x, y, z, _])| Vec3::new(x, y, z))
    }

    /// Keep the indoor projection vertical in map space. Each actor's vertices are
    /// sheared in the shadow pass using the lights at that actor's position.
    fn actor_shadow_fit(&self) -> Option<shadow::Fit> {
        let contacts = self.actor_contacts.borrow();
        shadow::fit_actor_contacts(contacts.iter().map(|&(_, foot)| foot), Vec3::Z)
    }

    /// Supply grounded positions and their draw picking IDs for the indoor shadow pass.
    pub fn set_actor_contacts(&self, contacts: Vec<(u32, [f32; 4])>) {
        *self.actor_contacts.borrow_mut() = contacts;
    }

    pub fn actor_contacts_enabled(&self) -> bool {
        self.shadows.enabled || self.shadows.local_enabled
    }

    pub fn set_directional_lightmaps(&self, enabled: bool) {
        self.directional_lightmaps.set(enabled);
    }

    /// Toggle the optional close-up skin indirect-shadow approximation.
    pub fn set_face_indirect_shadows(&self, enabled: bool) {
        self.face_indirect_shadows.set(enabled);
    }

    /// Blur the frames drawn from now on with the depth of field `params`, or none (`None`). The
    /// frames must be perspective (the pass reads the view distance through the view-projection).
    pub fn set_dof(&self, params: Option<crate::dof::DofParams>) {
        self.dof_params.set(params);
    }

    /// Upload the textures and meshes of `scene`.
    pub fn upload(&self, gpu: &Gpu, scene: &Scene) -> GpuScene {
        self.indoor_shadow_focus.set(None);
        self.indoor_shadow_light.set(None);
        let started = std::time::Instant::now();
        let device = &gpu.device;
        let mut textures = Vec::with_capacity(scene.textures.len());
        let sources = texture_sources(scene);
        let mut slots = vec![usize::MAX; sources.len()];
        let mut views = Vec::with_capacity(scene.textures.len());
        // The mip chains are made in parallel, a batch of textures at a time, so the chains of
        // a whole scene are never held at once.
        let batch = std::thread::available_parallelism().map_or(4, |n| n.get());
        let bc = gpu.block_compression();
        // Flush large texture batches so staging buffers can retire while later mips
        // are being prepared. No CPU wait, and no extra submit for small uploads.
        const STAGING_BATCH: u64 = 32 * 1024 * 1024;
        let mut submitted = 0;
        let (mut mem_blocks, mut mem_rgba) = (0u64, 0u64);
        let (mut count_blocks, mut count_rgba) = (0u64, 0u64);
        let (mut unused, mut shared) = (0u64, 0u64);
        let mut chains = Vec::new().into_iter();
        for (index, tex) in scene.textures.iter().enumerate() {
            if index % batch == 0 {
                let end = (index + batch).min(scene.textures.len());
                let skip: Vec<bool> = (index..end)
                    .map(|i| sources[i] != Some(i) || scene.texture_mips.contains_key(&i))
                    .collect();
                chains = mip_chains(&scene.textures[index..end], bc, &skip).into_iter();
            }
            // Level 0 is the texture itself, then the levels made for it.
            let levels = chains.next().unwrap_or_default();
            let Some(source) = sources[index] else {
                unused += 1;
                continue;
            };
            if source != index {
                shared += 1;
                slots[index] = slots[source];
                continue;
            }
            slots[index] = views.len();
            let texture = if let Some(authored) = scene.texture_mips.get(&index) {
                mem_rgba += (tex.width as u64 * tex.height as u64 * 4)
                    + authored.iter().map(|m| m.len() as u64).sum::<u64>();
                count_rgba += 1;
                let mut width = tex.width;
                let mut height = tex.height;
                let pixels = tex.pixels();
                let mut mips = vec![(width, height, &*pixels)];
                for level in authored {
                    width = (width / 2).max(1);
                    height = (height / 2).max(1);
                    mips.push((width, height, level.as_slice()));
                }
                upload_rgba(device, &gpu.queue, tex, mips)
            } else {
                match tex.compressed.as_ref().filter(|_| bc) {
                    Some(compressed) => {
                        count_blocks += 1;
                        mem_blocks += compressed.mips.iter().map(|m| m.len() as u64).sum::<u64>();
                        mem_blocks += levels.iter().map(|(_, _, d)| d.len() as u64).sum::<u64>();
                        upload_blocks(device, &gpu.queue, tex, compressed, &levels)
                    }
                    None => {
                        count_rgba += 1;
                        mem_rgba += crate::mem::rgba8_mip_bytes(tex.width, tex.height);
                        let pixels = tex.pixels();
                        let mips: Vec<(u32, u32, &[u8])> =
                            std::iter::once((tex.width, tex.height, &*pixels))
                                .chain(levels.iter().map(|(w, h, d)| (*w, *h, d.as_slice())))
                                .collect();
                        upload_rgba(device, &gpu.queue, tex, mips)
                    }
                }
            };
            views.push(texture.create_view(&wgpu::TextureViewDescriptor::default()));
            textures.push(texture);
            if mem_rgba + mem_blocks - submitted >= STAGING_BATCH {
                gpu.queue.submit([]);
                submitted = mem_rgba + mem_blocks;
            }
        }

        // Tree cutouts get their own RGBA texture, so other users of the same diffuse image
        // retain their original mip chain. BC authored levels are decoded before adjustment.
        let mut foliage_views = HashMap::new();
        if std::env::var("ORIGINS_FOLIAGE_COVERAGE").is_ok_and(|v| v == "1") {
            for draw in scene.draws.iter().filter(|d| d.cutout && d.fade) {
                if foliage_views.contains_key(&draw.diffuse) {
                    continue;
                }
                let tex = &scene.textures[draw.diffuse];
                let pixels = tex.pixels();
                let levels = foliage_levels(tex);
                let mips = std::iter::once((tex.width, tex.height, &*pixels))
                    .chain(levels.iter().map(|(w, h, d)| (*w, *h, d.as_slice())))
                    .collect();
                let texture = upload_rgba(device, &gpu.queue, tex, mips);
                count_rgba += 1;
                mem_rgba += crate::mem::rgba8_mip_bytes(tex.width, tex.height);
                foliage_views.insert(draw.diffuse, views.len());
                views.push(texture.create_view(&wgpu::TextureViewDescriptor::default()));
                textures.push(texture);
            }
        }

        // The palette is written again for each frame of an animation (see `set_palette`).
        let palette_len = scene.palette.len().max(1);
        let palette = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("palette"),
            size: (palette_len * std::mem::size_of::<[[f32; 4]; 4]>()) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (cube_texture, cube_view) = upload_probe_cubes(gpu, &scene.probes);
        let roof_texture = scene.wet_roof.as_ref().map(|roof| roof.upload(gpu));
        let roof_view = roof_texture.as_ref().map(|tex| tex.create_view(&Default::default()));
        let palette_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("palette"),
            layout: &self.palette_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: palette.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&cube_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.cube_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(
                        roof_view.as_ref().unwrap_or(&self.empty_reflection),
                    ),
                },
            ],
        });
        textures.push(cube_texture);
        textures.extend(roof_texture);
        // Unused slots keep the identity, so a short palette never reads garbage.
        let mut initial = vec![Mat4::IDENTITY; palette_len];
        initial[..scene.palette.len()].copy_from_slice(&scene.palette);
        gpu.queue.write_buffer(
            &palette,
            0,
            bytemuck::cast_slice(&palette_columns(&initial)),
        );

        // One buffer holds every draw's object uniform, each in a slot of `stride` bytes (the offset
        // alignment of the device), written after the loop. The draws of one texture pair share a
        // bind group, which binds the buffer's first uniform with a dynamic offset.
        let object_size = std::mem::size_of::<ObjectUniform>();
        let align = device.limits().min_uniform_buffer_offset_alignment as usize;
        let stride = object_size.div_ceil(align) * align;
        let objects = Rc::new(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("object uniforms"),
            size: (scene.draws.len().max(1) * stride) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let solid_shadow_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("solid shadow object"),
            layout: &self.solid_shadow_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &objects,
                    offset: 0,
                    size: std::num::NonZeroU64::new(object_size as u64),
                }),
            }],
        });
        let mut object_bytes = vec![0u8; scene.draws.len().max(1) * stride];
        let mut groups: HashMap<BindKey, Rc<wgpu::BindGroup>> = HashMap::new();
        let mut draws = Vec::with_capacity(scene.draws.len());
        let mut mirrors = Vec::new();
        let mut water_planes = Vec::new();
        let mut terrain_for_draw = vec![None; scene.draws.len()];
        let terrain_lod: Vec<_> = scene
            .terrain_lod
            .iter()
            .map(|(high, low, bounds)| {
                let state = Rc::new(Cell::new(false));
                for i in high.clone() {
                    terrain_for_draw[i] = Some((Rc::clone(&state), false));
                }
                for i in low.clone() {
                    terrain_for_draw[i] = Some((Rc::clone(&state), true));
                }
                (*bounds, state)
            })
            .collect();
        let mut mem_uniforms = 0u64;
        let mut mem_vertices = 0u64;
        let mut mem_indices = 0u64;
        let mut mem_influences = 0u64;
        // Face meshes do not use lightmap UVs. Store bind-pose geometric concavity in uv1.x,
        // leaving the public vertex layout unchanged. Evaluate after morph assembly, once per upload.
        let face_vertices: Vec<Option<Vec<Vertex>>> = scene
            .draws
            .iter()
            .map(|draw| {
                if matches!(draw.surface, Surface::Skin | Surface::SkinWrinkle)
                    && draw.lightmap.is_none()
                {
                    let mut vertices = draw.vertices.clone();
                    face_concavity(&mut vertices, &draw.indices);
                    Some(vertices)
                } else {
                    None
                }
            })
            .collect();
        // Draws of the same mesh (an instanced model) share their buffers, which are made once
        let mut shared_vertices = SharedBuffers::default();
        let mut shared_indices = SharedBuffers::default();
        let mut shared_influences = SharedBuffers::default();
        // The bind-pose box of each joint over every skinned draw that takes weight from it
        let mut joint_bind: HashMap<usize, Aabb> = HashMap::new();
        for (index, draw) in scene.draws.iter().enumerate() {
            if self.live_water_reflections && draw.surface == Surface::Water && draw.influences.is_none() {
                water_planes.push(index);
            }
            mem_uniforms += std::mem::size_of::<ObjectUniform>() as u64;
            let vertices = shared_vertices.get(
                device,
                index,
                |i| {
                    bytemuck::cast_slice(
                        face_vertices[i]
                            .as_deref()
                            .unwrap_or(&scene.draws[i].vertices),
                    )
                },
                "vertices",
                wgpu::BufferUsages::VERTEX,
                &mut mem_vertices,
            );
            let influences = draw.influences.as_ref().map(|_| {
                shared_influences.get(
                    device,
                    index,
                    |i| {
                        let influences = scene.draws[i].influences.as_deref().unwrap_or(&[]);
                        bytemuck::cast_slice(influences)
                    },
                    "influences",
                    wgpu::BufferUsages::VERTEX,
                    &mut mem_influences,
                )
            });
            let indices = shared_indices.get(
                device,
                index,
                |i| bytemuck::cast_slice(&scene.draws[i].indices),
                "indices",
                wgpu::BufferUsages::INDEX,
                &mut mem_indices,
            );

            // z: 1 alpha-tested, 2 camera-faded, 3 swaying vegetation, 4 generated tree foliage.
            let alpha_test = match (draw.cutout, draw.fade, draw.keep_near) {
                (true, true, true) if draw.material == crate::outdoors::COVER_MATERIAL => 5.0,
                (true, true, false) => 2.0,
                (true, true, true)
                    if draw.material.strip_prefix("tree ").is_some_and(|name| {
                        crate::trees::Kind::of(name) == crate::trees::Kind::Tree
                    }) =>
                {
                    4.0
                }
                (true, true, true) => 3.0,
                (true, false, _) => 1.0,
                (false, _, _) => 0.0,
            };
            let flags = [
                f32::from(u8::from(draw.lit)),
                f32::from(u8::from(draw.lightmap.is_some())) * if draw.terrain { 2.0 } else { 1.0 },
                alpha_test,
                0.0,
            ];
            let depth_map = scene.water_depth.get(&index).copied();
            // Water uses the relief map slot and its presence flag, which water never reads as relief.
            let relief = if draw.surface == Surface::Water {
                f32::from(depth_map.is_some())
            } else {
                draw.relief.map_or(0.0, |(_, aspect)| aspect.max(1e-3))
            };
            let metal = crate::metal::settings(scene, draw);
            let fabric = scene
                .cloth_sheen
                .get(&draw.material)
                .filter(|_| !draw.terrain && crate::cloth::compatible(draw.surface));
            let cloth_sheen = fabric.map_or([0.0; 4], |sheen| sheen.uniform());
            let skin_mask = if self.skin_shading && draw.lit && draw.lightmap.is_none() {
                scene.equipment_skin_masks.get(&draw.material).copied()
            } else {
                None
            };
            let skin = if skin_mask.is_some() {
                2
            } else {
                u32::from(self.skin_shading && matches!(draw.surface, Surface::Skin | Surface::SkinWrinkle))
            };
            let uniform = object_uniform(
                draw.transform,
                flags,
                0,
                draw.surface.code(),
                draw.water,
                DrawMaps {
                    normal: draw.normal.is_some(),
                    specular: draw.specular.is_some(),
                    emissive: draw.emissive.is_some(),
                    skin,
                    terrain: draw.terrain_blend.as_ref().map(|t| t.params),
                    remote: None,
                    light_tag: 0,
                    character: draw.influences.is_some(),
                    lights: ALL_LIGHTS,
                    eye: draw.eye,
                    falloff: draw.falloff,
                    probe: 0,
                    probe_blend: [[0.0; 4]; MAX_PROBES / 4],
                    probe_blended_sh: [[[0.0; 4]; 4]; 3],
                    reflection: draw.reflection,
                    no_receive_shadow: !draw.receive_shadow,
                    relief,
                    metal,
                    cloth_sheen,
                    plant_wind: draw.plant_wind,
                },
            );
            let uniform_offset = index * stride;
            object_bytes[uniform_offset..uniform_offset + object_size]
                .copy_from_slice(bytemuck::bytes_of(&uniform));

            let lightmap = slots[draw.lightmap.unwrap_or(WHITE_TEXTURE)];
            // Without a normal map the diffuse is bound in its place (the shader does not read it).
            let diffuse = if draw.cutout && draw.fade {
                foliage_views
                    .get(&draw.diffuse)
                    .copied()
                    .unwrap_or(slots[draw.diffuse])
            } else {
                slots[draw.diffuse]
            };
            let normal = slots[draw.normal.unwrap_or(draw.diffuse)];
            let specular = slots[draw.specular.unwrap_or(draw.diffuse)];
            let masks = draw.terrain_blend.as_ref().map_or(
                // The last slot is the original skin mask, shared by cloth and skin shading.
                [
                    depth_map.or(draw.relief.map(|(map, _)| map)).unwrap_or(WHITE_TEXTURE),
                    draw.emissive.unwrap_or(WHITE_TEXTURE),
                    skin_mask.or_else(|| fabric.and_then(|sheen| sheen.skin_mask)).unwrap_or(WHITE_TEXTURE),
                ],
                |t| [t.mask_v, t.mask_a, t.mask_a2],
            ).map(|i| slots[i]);
            let group = Rc::clone(
                groups
                    .entry((diffuse, lightmap, normal, specular, masks))
                    .or_insert_with(|| {
                        Rc::new(device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some("object"),
                            layout: &self.object_layout,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 0,
                                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                        buffer: &objects,
                                        offset: 0,
                                        size: std::num::NonZeroU64::new(object_size as u64),
                                    }),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 1,
                                    resource: wgpu::BindingResource::TextureView(&views[diffuse]),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 2,
                                    resource: wgpu::BindingResource::TextureView(&views[lightmap]),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 3,
                                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 4,
                                    resource: wgpu::BindingResource::TextureView(&views[normal]),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 5,
                                    resource: wgpu::BindingResource::TextureView(&views[specular]),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 6,
                                    resource: wgpu::BindingResource::TextureView(&views[masks[0]]),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 7,
                                    resource: wgpu::BindingResource::TextureView(&views[masks[1]]),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 8,
                                    resource: wgpu::BindingResource::TextureView(&views[masks[2]]),
                                },
                            ],
                        }))
                    }),
            );

            let local_bounds = draw.influences.is_none().then(|| {
                let mut bounds = Aabb::EMPTY;
                for v in &draw.vertices {
                    bounds.include(Vec3::from(v.position));
                }
                bounds
            });
            let joints = draw
                .influences
                .as_deref()
                .and_then(|influences| skin_bounds(&draw.vertices, influences, palette_len))
                .map(|boxes| {
                    for &(j, b) in &boxes {
                        let bind = joint_bind.entry(j).or_insert(Aabb::EMPTY);
                        bind.include(b.min);
                        bind.include(b.max);
                    }
                    boxes.iter().map(|&(j, _)| j as u32).collect()
                });
            if self.material_reflections {
                if let Some(panel) = mirror::Panel::from_draw(draw) {
                    mirrors.push(MirrorPanel {
                        draw: draws.len(),
                        plane: panel.plane,
                        bounds: panel.bounds,
                        tinted: panel.tinted,
                        index_count: panel.indices.len() as u32,
                        indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("mirror panel"),
                            contents: bytemuck::cast_slice(&panel.indices),
                            usage: wgpu::BufferUsages::INDEX,
                        }),
                    });
                }
            }
            draws.push(GpuDraw {
                joints,
                posed_world: Cell::new(None),
                surface: draw.surface,
                centre: centre_of(&draw.vertices),
                vertices,
                influences,
                indices,
                index_count: draw.indices.len() as u32,
                objects: Rc::clone(&objects),
                uniform_offset: uniform_offset as u32,
                flags,
                water: draw.water,
                terrain: draw.terrain_blend.as_ref().map(|t| t.params),
                normal_map: draw.normal.is_some(),
                specular_map: draw.specular.is_some(),
                emissive_map: draw.emissive.is_some(),
                skin,
                relief,
                metal,
                eye: draw.eye,
                falloff: draw.falloff,
                reflection: draw.reflection,
                cloth_sheen,
                plant_wind: draw.plant_wind,
                cast_shadow: draw.cast_shadow,
                no_receive_shadow: !draw.receive_shadow,
                probe_selection: Cell::new(None),
                state: Cell::new(DrawState {
                    transform: draw.transform,
                    highlight: false,
                    fog: 0.0,
                    pick_id: 0,
                    light_tag: 0,
                    lights: ALL_LIGHTS,
                    remote: None,
                    probe: 0,
                    probe_blend: [[0.0; 4]; MAX_PROBES / 4],
                    probe_blended_sh: [[[0.0; 4]; 4]; 3],
                }),
                group,
                world: Cell::new(plant_world_bounds(local_bounds, draw.transform, draw.plant_wind[2])),
                local_bounds,
                hidden: Cell::new(false),
                tree_lod: scene.tree_lod.get(&index).cloned(),
                terrain_lod: terrain_for_draw[index].clone(),
            });
        }

        // Flush the rest of the texture batch and the scene buffers together.
        gpu.queue.write_buffer(&objects, 0, &object_bytes);
        gpu.queue.submit(std::iter::empty());
        profile::add("upload", started.elapsed());
        let mem = vec![
            ("gpu textures (blocks)", mem_blocks),
            ("gpu textures (rgba8 + mips)", mem_rgba),
            ("# unused texture slots", unused),
            ("# shared texture slots", shared),
            ("# textures as blocks", count_blocks),
            ("# textures as rgba8", count_rgba),
            ("gpu draw vertices", mem_vertices),
            ("gpu draw indices", mem_indices),
            ("gpu draw influences", mem_influences),
            ("gpu draw uniforms", mem_uniforms),
            ("gpu palette", palette_len as u64 * 64),
        ];
        LIVE_GPU_SCENES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // A new scene's static casters are not the cached ones (see `shadow::STATIC_EPOCH`)
        crate::shadow::STATIC_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut bind_boxes: Vec<(usize, Aabb)> = joint_bind.into_iter().collect();
        bind_boxes.sort_by_key(|(j, _)| *j);
        let mut posed = vec![Aabb::EMPTY; palette_len];
        for (j, bind) in &bind_boxes {
            posed[*j] = posed_box(bind, initial[*j]);
        }
        GpuScene {
            mem,
            solid_shadow_group,
            _textures: textures,
            _views: views,
            draws,
            terrain_lod,
            lighting: scene.lighting,
            colour_curve: scene.colour_curve.clone(),
            fade_masks: scene.fade_masks.map(|pair| pair.map(|i| slots[i])),
            points: scene.points.clone(),
            light_picks: RefCell::default(),
            flicker_params: scene.point_flicker.clone(),
            flicker: RefCell::new((
                None,
                (0..scene.point_flicker.len())
                    .map(|i| {
                        crate::scene::LightFlicker::new(
                            (i as u32).wrapping_add(1).wrapping_mul(2_654_435_761),
                        )
                    })
                    .collect(),
            )),
            mirrors,
            water_occlusion: RefCell::new(
                (!water_planes.is_empty()).then(|| WaterOcclusion::new(gpu, water_planes.len())),
            ),
            water_planes,
            wind: scene.wind,
            water_wind: scene.water_wind,
            ground_wetness: scene.wet_roof.as_ref().map(|roof| {
                [roof.origin.x, roof.origin.y, roof.inverse_cell, scene.ambient_rain]
            }),
            probe_positions: scene
                .probes
                .iter()
                .take(MAX_PROBES)
                .map(|p| p.position)
                .collect(),
            probe_rooms: std::array::from_fn(|i| {
                scene
                    .probes
                    .get(i)
                    .and_then(|p| {
                        let room = p.room?;
                        Some([
                            room.min.extend(1.0).to_array(),
                            room.max.extend(0.0).to_array(),
                            p.position.extend(0.0).to_array(),
                        ])
                    })
                    .unwrap_or_default()
            }),
            probe_sh: scene.probes.iter().take(MAX_PROBES).map(|p| p.sh).collect(),
            bounds: scene.bounds,
            palette,
            palette_group,
            palette_len,
            bind_boxes,
            posed: RefCell::new(PoseBounds { boxes: posed, revision: 0 }),
        }
    }

    /// Hide draw `index` of an uploaded scene, or show it again. A hidden draw is not drawn, and
    /// costs nothing else. Used for the models of objects out of view.
    pub fn set_hidden(&self, scene: &GpuScene, index: usize, hidden: bool) {
        scene.draws[index].hidden.set(hidden);
    }

    /// Whether a draw was hidden by the host.
    pub fn is_hidden(&self, scene: &GpuScene, index: usize) -> bool {
        scene.draws[index].hidden.get()
    }

    /// Replace matrices `first..first + matrices.len()` of the palette of an uploaded scene,
    /// leaving the rest as they are. The matrices are column-major, as [`render::anim_dragonage`]
    /// makes them.
    pub fn write_palette(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        first: usize,
        matrices: &[[f32; 16]],
    ) -> Result<()> {
        if first + matrices.len() > scene.palette_len {
            bail!(
                "palette matrices {first}..{} are beyond the {} the scene holds",
                first + matrices.len(),
                scene.palette_len
            );
        }
        let offset = (first * std::mem::size_of::<[f32; 16]>()) as wgpu::BufferAddress;
        gpu.queue
            .write_buffer(&scene.palette, offset, bytemuck::cast_slice(matrices));
        let mut posed = scene.posed.borrow_mut();
        posed.revision += 1;
        let start = scene.bind_boxes.partition_point(|(j, _)| *j < first);
        for (j, bind) in &scene.bind_boxes[start..] {
            if *j >= first + matrices.len() {
                break;
            }
            posed.boxes[*j] = posed_box(bind, Mat4::from_cols_array(&matrices[*j - first]));
        }
        Ok(())
    }

    /// Replace the bone palette of an uploaded scene, for the next draw. Matrices beyond the
    /// palette the scene was uploaded with are an error, since the buffer has no room for them.
    pub fn set_palette(&self, gpu: &Gpu, scene: &GpuScene, palette: &[Mat4]) -> Result<()> {
        if palette.len() > scene.palette_len {
            bail!(
                "palette has {} matrices, the scene holds {}",
                palette.len(),
                scene.palette_len
            );
        }
        gpu.queue.write_buffer(
            &scene.palette,
            0,
            bytemuck::cast_slice(&palette_columns(palette)),
        );
        let mut posed = scene.posed.borrow_mut();
        posed.revision += 1;
        for (j, bind) in &scene.bind_boxes {
            if *j >= palette.len() {
                break;
            }
            posed.boxes[*j] = posed_box(bind, palette[*j]);
        }
        Ok(())
    }

    /// Move draw `index` of an uploaded scene to `transform`, the model-to-world transform the
    /// draw had at upload. Used for things that follow the camera, such as a skydome, and for
    /// objects that move.
    pub fn set_transform(&self, gpu: &Gpu, scene: &GpuScene, index: usize, transform: Mat4) {
        let draw = &scene.draws[index];
        draw.state.set(DrawState {
            transform,
            ..draw.state.get()
        });
        draw.world.set(plant_world_bounds(draw.local_bounds, transform, draw.plant_wind[2]));
        draw.posed_world.set(None);
        // A static caster moved: its shadow in the cached static maps is out of date
        if draw.influences.is_none() && crate::shadow::casts(draw) {
            crate::shadow::STATIC_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        draw.write(gpu);
    }

    /// Tint draw `index` as highlighted, or clear the tint, for a hovered object.
    pub fn set_highlight(&self, gpu: &Gpu, scene: &GpuScene, index: usize, on: bool) {
        let draw = &scene.draws[index];
        if draw.state.get().highlight != on {
            draw.state.set(DrawState {
                highlight: on,
                ..draw.state.get()
            });
            draw.write(gpu);
        }
    }

    /// Set the fog of war of draw `index`, a room's model: 0 for a room the party is in, 0.7 for a room seen before, 1 for
    /// an unseen one. The shader darkens the lit colour by it. Cheap when nothing changes.
    pub fn set_room_fog(&self, gpu: &Gpu, scene: &GpuScene, index: usize, fog: f32) {
        let draw = &scene.draws[index];
        if draw.state.get().fog != fog {
            draw.state.set(DrawState {
                fog,
                ..draw.state.get()
            });
            draw.write(gpu);
        }
    }

    /// Put the remote material `remote` on draw `index` (a creature's mesh, while an effect with a
    /// body decal plays), or take it off (`None`). Cheap when nothing changes.
    pub fn set_remote_material(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        index: usize,
        remote: Option<RemoteMaterial>,
    ) {
        let draw = &scene.draws[index];
        if draw.state.get().remote != remote {
            draw.state.set(DrawState {
                remote,
                ..draw.state.get()
            });
            draw.write(gpu);
        }
    }

    /// The tag of the object draw `index` belongs to. The point lights of that object's effects
    /// light the draws with its tag and no others. 0 is no object.
    pub fn set_light_tag(&self, gpu: &Gpu, scene: &GpuScene, index: usize, tag: u32) {
        let draw = &scene.draws[index];
        if draw.state.get().light_tag != tag {
            draw.state.set(DrawState {
                light_tag: tag,
                ..draw.state.get()
            });
            draw.write(gpu);
        }
    }

    /// The object id the picking pass writes for draw `index`. 0 is no object.
    pub fn set_pick_id(&self, gpu: &Gpu, scene: &GpuScene, index: usize, id: u32) {
        let draw = &scene.draws[index];
        if draw.state.get().pick_id != id {
            draw.state.set(DrawState {
                pick_id: id,
                ..draw.state.get()
            });
            draw.write(gpu);
        }
    }

    /// Upload the camera and light state used by the picking pass.
    pub(crate) fn write_camera(&self, gpu: &Gpu, scene: &GpuScene, view_proj: Mat4) {
        self.prepare_camera(gpu, scene, view_proj, None, None);
    }

    /// Prepare camera, light and shadow state for the main pass and any mirror captures.
    fn prepare_camera(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        view_proj: Mat4,
        water: Option<(f32, &mirror::View)>,
        capture: Option<&mut Option<CameraUniform>>,
    ) -> Option<shadow::Fit> {
        let layers = self.layers.borrow();
        let time = self
            .animation_time
            .get()
            .unwrap_or_else(|| self.started.elapsed().as_secs_f32());
        let eye = layers.eye.unwrap_or_else(|| scene.bounds.center());
        let overridden = self.point_override.borrow();
        let shadow_lights = overridden.as_deref().unwrap_or(&scene.points);
        let mut fit = if self.shadows.enabled {
            shadow::fit(
                view_proj,
                &scene.lighting,
                &scene.bounds,
                shadow::SPLIT_DISTANCE,
                self.shadows.blend_half_width,
            )
        } else {
            None
        };
        // In a sunless room, project the grounded actors into one depth map, with
        // each silhouette directed by the lights that reach its own contact point.
        if self.shadows.enabled && fit.is_none() && scene.lighting.sun_color.length_squared() <= 0.0
        {
            fit = self.actor_shadow_fit();
        }
        // An optional directional approximation of one authored point light. Only use it in
        // sunless areas; the engine-faithful sun path and its static maps stay untouched.
        if self.shadows.enabled
            && fit.is_none()
            && scene.lighting.sun_color.length_squared() <= 0.0
            && self.indoor_shadow_enabled
        {
            let camera_frustum = Frustum::new(view_proj);
            let posed = scene.posed.borrow();
            let eligible = |d: &GpuDraw| {
                d.influences.is_some()
                    && !d.hidden.get()
                    && d.cast_shadow
                    && d.in_view(&camera_frustum, &posed)
            };
            let distance = |d: &GpuDraw| {
                d.state
                    .get()
                    .transform
                    .transform_point3(Vec3::ZERO)
                    .distance(eye)
            };
            let nearest = scene
                .draws
                .iter()
                .enumerate()
                .filter(|(_, d)| eligible(d))
                .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))
                .map(|(i, _)| i);
            // Retain a nearby focus through small camera movements, but follow the camera into
            // another room rather than holding onto a still-visible actor indefinitely.
            let focus_index = self
                .indoor_shadow_focus
                .get()
                .filter(|&i| scene.draws.get(i).is_some_and(eligible))
                .filter(|&i| {
                    nearest.is_none_or(|n| {
                        distance(&scene.draws[i]) <= distance(&scene.draws[n]) + 2.0
                    })
                })
                .or(nearest);
            self.indoor_shadow_focus.set(focus_index);
            if let Some(index) = focus_index {
                let focus = scene.draws[index]
                    .state
                    .get()
                    .transform
                    .transform_point3(Vec3::ZERO);
                let selected =
                    shadow::interior_light(shadow_lights, focus, self.indoor_shadow_light.get());
                self.indoor_shadow_light.set(selected);
                if let Some(light) = selected.map(|i| shadow_lights[i]) {
                    let mut lighting = scene.lighting;
                    let offset = light.position - focus;
                    // A weak, distant local light does not account for the diffuse fill baked into
                    // the room. Blend its direction with the upper hemisphere to ground characters
                    // in that indirect light, while a nearby lamp gives the dominant direction.
                    let direct_weight =
                        (2.0 * (1.0 - offset.length() / light.radius)).clamp(0.0, 1.0);
                    lighting.sun_to = Vec3::Z
                        .lerp(offset.normalize_or_zero(), direct_weight)
                        .normalize_or_zero();
                    lighting.sun_color = light.color;
                    fit = shadow::fit(
                        view_proj,
                        &lighting,
                        &scene.bounds,
                        shadow::SPLIT_DISTANCE,
                        self.shadows.blend_half_width,
                    )
                    .map(|mut f| {
                        f.interior_light = Some(focus.extend(light.radius.min(3.0)));
                        f
                    });
                }
            }
        }
        let mut all: Vec<PointLightSource> = overridden
            .as_deref()
            .unwrap_or(&scene.points)
            .iter()
            .chain(&layers.lights)
            .copied()
            .collect();
        // The cutscene override keeps the scene-light order, so authored flicker modulates those
        // colours after any scripted light tracks and before the dynamic effect lights are added.
        if scene.flicker_params.iter().any(|p| p.amplitude > 0.0) {
            let mut state = scene.flicker.borrow_mut();
            let placed = scene.points.len().min(all.len());
            modulate_placed_lights(&mut all[..placed], &scene.flicker_params, &mut state, time);
        }
        // Cache the placed lights' ranking by draw. Effect lights enter the same ranking
        // after the placed lights, so an exact tie still goes to the first light.
        let placed_count = all.len() - layers.lights.len();
        let mut cache = scene.light_picks.borrow_mut();
        cache.update(&all[..placed_count], scene.draws.len());
        let picks: Vec<_> = scene
            .draws
            .iter()
            .enumerate()
            .map(|(i, draw)| {
                let world = draw.world.get();
                let state = draw.state.get();
                let query = if draw.influences.is_some() {
                    // Characters use the character rig and the sphere at their origin.
                    LightQuery {
                        centre: state.transform.transform_point3(Vec3::ZERO),
                        radius: 1.0,
                        tag: state.light_tag,
                        statics: 3,
                        character: true,
                    }
                } else if world.min.x > world.max.x {
                    return None;
                } else {
                    // Terrain has one static light slot and belongs to the area.
                    let terrain = draw.flags[1] > 1.5;
                    LightQuery {
                        centre: world.center(),
                        radius: world.radius(),
                        tag: if terrain { TERRAIN_OWNER } else { state.light_tag },
                        statics: if terrain { 1 } else { 3 },
                        character: false,
                    }
                };
                Some(cache.pick(i, query, &all, placed_count))
            })
            .collect();
        drop(cache);
        let mut picked = vec![false; all.len()];
        for &i in picks.iter().flatten().flatten().flatten() {
            picked[i] = true;
        }
        let indoor_focus = self.indoor_shadow_anchor(scene);
        let order = frame_lights(&all, &picked, indoor_focus.unwrap_or(eye));
        let mut slot = vec![None; all.len()];
        for (k, &i) in order.iter().enumerate() {
            slot[i] = Some(k);
        }
        let points: Vec<PointLightSource> = order.iter().map(|&i| all[i]).collect();
        let base = scene.lighting.with_atmosphere(&self.atmosphere.borrow());
        let lighting = match *self.fog_override.borrow() {
            Some((colour, density, cap)) => Lighting {
                fog_color: colour,
                fog_density: density,
                fog_cap: cap,
                ..base
            },
            None => base,
        };
        let mut camera = CameraUniform::new(
            view_proj,
            &lighting,
            time,
            self.srgb,
            fit.as_ref(),
            &points,
            &scene.probe_sh,
        );
        // A sunless room can still have a contact footprint in retail. The native
        // projector is not decoded; approximate its grounded actor footprint on baked floors.
        camera.local_shadow_soft[2] =
            if self.shadows.enabled && scene.lighting.sun_color.length_squared() <= 0.0 {
                1.0
            } else if self.shadows.local_enabled
                && std::env::var("ORIGINS_ACTOR_CONTACTS").as_deref() != Ok("0")
            {
                2.0
            } else {
                0.0
            };
        if self.actor_contacts_enabled() {
            let contacts = self.actor_contacts.borrow();
            let directed = fit.as_ref().is_some_and(shadow::Fit::actor_projection)
                && std::env::var("ORIGINS_MULTI_ACTOR_SHADOWS").as_deref() != Ok("0");
            for (i, &(id, foot)) in contacts.iter().take(camera.actor_contacts.len()).enumerate() {
                camera.actor_contacts[i] = foot;
                let [x, y, z, radius] = foot;
                let shear = if directed {
                    shadow::interior_shadow_shear(shadow_lights, Vec3::new(x, y, z), radius)
                } else {
                    glam::Vec2::ZERO
                };
                camera.actor_shadow_projection[i] = [shear.x, shear.y, z, id as f32];
            }
            static LOGGED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if std::env::var_os("ORIGINS_ACTOR_CONTACT_LOG").is_some()
                && camera.actor_contacts[0][3] > 0.0
                && !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                for (i, foot) in camera.actor_contacts.iter().enumerate().filter(|(_, f)| f[3] > 0.0) {
                    eprintln!("contact projection: {foot:?} {:?}", camera.actor_shadow_projection[i]);
                    for draw in &scene.draws {
                        let b = draw.world.get();
                        if draw.influences.is_none()
                            && b.min.x <= foot[0]
                            && b.max.x >= foot[0]
                            && b.min.y <= foot[1]
                            && b.max.y >= foot[1]
                            && b.min.z <= foot[2] + 0.1
                            && b.max.z >= foot[2] - 0.1
                        {
                            eprintln!("contact receiver candidate: {foot:?} bounds {b:?}, surface {:?}, lightmap {}, receive {}", draw.surface, draw.flags[1], !draw.no_receive_shadow);
                        }
                    }
                }
            }
        }
        // Diagnostic: retain the CPU's normal per-draw picks, but suppress one frame-list
        // contribution to identify which surfaces the selected authored light actually reaches.
        if let Ok(indices) = std::env::var("ORIGINS_POINT_SUPPRESS_INDEX") {
            for index in indices
                .split(',')
                .filter_map(|value| value.trim().parse::<usize>().ok())
            {
                if index < points.len() {
                    camera.point_color[index][..3].fill(0.0);
                }
            }
        }
        if std::env::var("ORIGINS_POINT_LOG").as_deref() == Ok("1") {
            for (index, light) in points.iter().enumerate() {
                eprintln!("point light: index {index}, position {:?}, radius {}, owner {}, character {}, static {}",
                    light.position, light.radius, light.owner, light.characters_only, light.is_static);
            }
        }
        let mut local = [None; 2];
        if self.shadows.local_enabled {
            let filter = std::env::var("ORIGINS_LOCAL_SHADOW_SOURCE").unwrap_or_default();
            let forced = std::env::var("ORIGINS_LOCAL_SHADOW_INDEX")
                .ok()
                .and_then(|s| s.parse::<usize>().ok());
            let budget = if forced.is_some()
                || std::env::var("ORIGINS_LOCAL_SHADOW_BUDGET").as_deref() == Ok("1")
            {
                1
            } else {
                2
            };
            let local_focus =
                indoor_focus.unwrap_or_else(|| layers.eye.unwrap_or_else(|| eye_of(&view_proj)));
            let screen = indoor_focus.is_none().then_some(view_proj);
            let camera_frustum = Frustum::new(view_proj);
            let previous = self.local_shadow.get();
            // Preserve per-actor light choices, including actors just out of view inside
            // the room. They can still cast onto the visible floor.
            let posed = scene.posed.borrow();
            let mut character_picked = vec![false; points.len()];
            for (draw, pick) in scene.draws.iter().zip(&picks) {
                if draw.influences.is_none() {
                    continue;
                }
                let relevant = if indoor_focus.is_some() {
                    !draw.hidden.get() && draw.lod_visible()
                } else {
                    draw.drawn(&camera_frustum, &posed)
                };
                if relevant {
                    for original in pick.iter().flatten().flatten() {
                        if let Some(frame) = slot[*original] {
                            character_picked[frame] = true;
                        }
                    }
                }
            }
            drop(posed);
            let mut candidates: Vec<(usize, &PointLightSource, f32)> = points
                .iter()
                .enumerate()
                .filter(|(i, l)| {
                    forced.is_none_or(|index| *i == index)
                        && l.radius.is_finite()
                        && l.radius > 0.15
                        && l.position.is_finite()
                        && l.color.max_element() > 0.0
                        && (!l.characters_only || character_picked[*i])
                        && local_shadow_reaches_view(l, indoor_focus, &camera_frustum)
                        && (filter != "owned" || l.owner != 0)
                        && (filter != "unowned" || l.owner == 0)
                })
                .map(|(i, l)| {
                    let retained = previous.iter().flatten().any(|(old, _)| {
                        old.owner == l.owner
                            && old.characters_only == l.characters_only
                            && old.position.distance(l.position) < 0.25
                    });
                    let score = local_light_score(l, screen, local_focus, retained);
                    (i, l, score)
                })
                .collect();
            candidates.sort_by(|a, b| b.2.total_cmp(&a.2));
            // Reserve one slot for an attached effect when both kinds are relevant.
            let mut chosen = Vec::new();
            if budget == 2 {
                if let Some(c) = candidates
                    .iter()
                    .find(|c| c.1.owner != 0 && !c.1.characters_only)
                    .or_else(|| candidates.iter().find(|c| c.1.owner != 0))
                {
                    chosen.push(*c);
                }
                // The other slot can serve a selected character rig or an unowned
                // room fixture. Rank them by the same score so adding
                // actor receivers does not unconditionally displace nearby fixtures.
                if let Some(c) = candidates.iter().find(|c| {
                    c.1.owner == 0
                        && (!c.1.characters_only || character_picked[c.0])
                        && !chosen.iter().any(|v| v.0 == c.0)
                }) {
                    chosen.push(*c);
                }
            }
            for c in &candidates {
                if chosen.len() >= budget {
                    break;
                }
                if !chosen.iter().any(|v| {
                    v.0 == c.0
                        || (v.1.owner == c.1.owner
                            && v.1.position.distance(c.1.position) < 0.05
                            && (v.1.radius - c.1.radius).abs() < 0.05)
                }) {
                    chosen.push(*c);
                }
            }
            for (slot, (index, l, _)) in chosen.into_iter().enumerate() {
                let projection =
                    Mat4::perspective_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.05, l.radius);
                let directions = [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z];
                let ups = [-Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z, -Vec3::Y, -Vec3::Y];
                let matrices = std::array::from_fn(|i| {
                    projection * Mat4::look_to_rh(l.position, directions[i], ups[i])
                });
                camera.local_shadow_info[slot] = index as f32;
                if let Some((sibling, _)) = points.iter().enumerate().find(|(i, other)| {
                    *i != index
                        && other.owner == l.owner
                        && other.position.distance(l.position) < 0.05
                        && (other.radius - l.radius).abs() < 0.05
                }) {
                    camera.local_shadow_info[slot + 2] = sibling as f32;
                }
                local[slot] = Some((*l, matrices));
            }
        }
        if std::env::var("ORIGINS_LOCAL_SHADOW_LOG").as_deref() == Ok("1")
            && self.local_shadow.get() != local
        {
            for (slot, entry) in local.iter().enumerate() {
                if let Some((light, _)) = entry {
                    eprintln!("local shadow: slot {}, frame index {}, position {:?}, radius {}, owner {}, character {}, static {}",
                            slot, camera.local_shadow_info[slot], light.position, light.radius, light.owner,
                            light.characters_only, light.is_static);
                }
            }
        }
        self.local_shadow.set(local);
        if self.material_reflections {
            camera.probe_rooms = scene.probe_rooms;
        }
        if let Some((air, elapsed)) = layers.wind.or_else(|| {
            scene.wind.map(|wind| (wind.velocity(f64::from(time)), time))
        }) {
            camera.wind = [air.x, air.y, 1.0, elapsed];
        }
        if let Some(wind) = scene.water_wind {
            let (air, elapsed) = layers.wind.unwrap_or_else(|| (wind.velocity(f64::from(time)), time));
            camera.water_wind = [air.x, air.y, f32::from(wind != crate::wind::Wind::CALM), elapsed];
        }
        if let Some(wind) = scene.wind.or(scene.water_wind) {
            camera.wind_space = wind.spatial_params();
        }
        if let Some(mut rain) = scene.ground_wetness {
            rain[3] = crate::wetness::diagnostic_amount().or(layers.ground_wetness).unwrap_or(rain[3]);
            camera.ground_wetness = rain;
        }
        camera.sky_up[3] = f32::from(self.foliage_backlight.get());
        let data = self.interactions.get();
        camera.brushes = data.actors;
        camera.ripples = data.rings;
        camera.activity = [
            data.actors.iter().take_while(|v| v[3] > 0.).count() as f32,
            data.rings.iter().take_while(|v| v[3] > 0.).count() as f32,
            f32::from(crate::features::PLANT_TRANSMISSION.on()),
            // Dialogue only. Keep vegetation at and beyond the subject.
            self.dof_params.get().filter(|_| self.dialogue_lighting.get())
                .map_or(0., |params| params.focus.clamp(0., 6.)),
        ];
        camera.fog_params[3] = f32::from(self.cinematic_lighting.get());
        let exposure = if self.interior_exposure {
            indoor_display_gain(&lighting)
        } else {
            1.0
        };
        camera.lightmap[2] = f32::from(
            self.highlight_shoulder.unwrap_or(scene.lighting.sun_color.length_squared() == 0.0)
                || exposure > 1.0,
        );
        camera.lightmap[3] = exposure;
        camera.finish_flags = [
            f32::from(self.scene_format != self.color_format),
            f32::from(crate::features::SUN_SHAFTS.on()),
            f32::from(crate::features::HEIGHT_BLEND.on()),
            f32::from(crate::features::SURFACE_AGE.on()),
        ];
        camera.lightmap[1] = f32::from(self.directional_lightmaps.get());
        camera.eye[3] = f32::from(u8::from(self.eye_catchlight));
        camera.ambient[3] = f32::from(self.hair_shading);
        camera.point_count[2] = f32::from(u8::from(self.face_indirect_shadows.get()));
        camera.point_count[3] = if self.dialogue_lighting.get() {
            if self.diagnostic_no_dialogue_scatter.get() {
                0.0
            } else {
                2.0
            }
        } else {
            f32::from(u8::from(self.skin_scatter.get()))
        };
        if let Some((height, view)) = water {
            camera.water_reflection_vp = view.view_proj.to_cols_array_2d();
            camera.water_reflection = [
                height,
                view.opacity,
                view.size.0 as f32 / mirror::WATER_MAX_SIDE as f32,
                view.size.1 as f32 / mirror::WATER_MAX_SIDE as f32,
            ];
        }
        gpu.queue
            .write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&camera));
        if let Some(capture) = capture {
            *capture = Some(camera);
        }
        for (draw, pick) in scene.draws.iter().zip(&picks) {
            // Character lighting blends probes at the draw centre (or the skinned model origin).
            // Lightmapped rooms, terrain and water use nearest-probe reflections. The average override uses
            // the area's average and no cube map.
            if (draw.flags[0] > 0.5 || draw.flags[1] > 0.5 || draw.surface == Surface::Water)
                && !scene.probe_positions.is_empty()
                && !probe_average()
            {
                let state = draw.state.get();
                let world = draw.world.get();
                let at = if world.min.x > world.max.x {
                    state.transform.transform_point3(Vec3::ZERO)
                } else {
                    world.center()
                };
                let mode = self.nearest_character_probe.get();
                if draw.probe_selection.get() != Some((at, mode)) {
                    draw.probe_selection.set(Some((at, mode)));
                    let probe = crate::scene::nearest_probe(&scene.probe_positions, at)
                        .map_or(0, |i| i as u32 + 1);
                    let mut probe_blend = [[0.0; 4]; MAX_PROBES / 4];
                    if draw.flags[0] > 0.5 {
                        if self.nearest_character_probe.get() {
                            if probe > 0 {
                                let i = (probe - 1) as usize;
                                probe_blend[i / 4][i % 4] = 1.0;
                            }
                        } else {
                            for (i, weight) in
                                crate::scene::blended_probes(&scene.probe_positions, at)
                                    .into_iter()
                                    .enumerate()
                            {
                                probe_blend[i / 4][i % 4] = weight;
                            }
                        }
                    }
                    if probe != state.probe || probe_blend != state.probe_blend {
                        let mut blended_sh = [Mat4::ZERO; 3];
                        for (i, matrices) in scene.probe_sh.iter().enumerate() {
                            let weight = probe_blend[i / 4][i % 4];
                            if weight != 0.0 {
                                for channel in 0..3 {
                                    blended_sh[channel] += matrices[channel] * weight;
                                }
                            }
                        }
                        draw.state.set(DrawState {
                            probe,
                            probe_blend,
                            probe_blended_sh: blended_sh.map(|m| m.to_cols_array_2d()),
                            ..state
                        });
                        draw.write(gpu);
                    }
                }
            }
            let state = draw.state.get();
            let lights = pick.map_or(ALL_LIGHTS, |pick| {
                pick.map(|i| i.and_then(|i| slot[i]).map_or(0, |k| k as u32 + 1))
            });
            if lights != state.lights {
                draw.state.set(DrawState { lights, ..state });
                draw.write(gpu);
            }
        }
        fit
    }

    /// Draw `scene` into `color` with `depth` as the depth buffer. `view_proj` maps world space
    /// to clip space. The color and depth views must match the size the camera was made for.
    /// Draw `scene` into `color` (with `depth`, both of `size`), from `view_proj`. When the renderer
    /// is multisampled the scene is drawn into multisampled targets of `size` and resolved into
    /// `color`, and `depth` is not used (see [`Renderer::new_msaa`]).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        color: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        view_proj: Mat4,
        size: (u32, u32),
    ) {
        // The main view takes the Options screen's gamma (see `gamma.rs`); a picture drawn into a texture does not.
        self.draw_frame(
            gpu,
            scene,
            color,
            depth,
            view_proj,
            CLEAR_COLOR,
            size,
            Some(crate::gamma::gamma()),
        );
    }

    /// As [`Renderer::draw`], with the target cleared to `clear` first (an alpha of zero leaves a
    /// transparent background, for a model drawn into a texture that a screen composites).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_cleared(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        color: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        view_proj: Mat4,
        clear: wgpu::Color,
        size: (u32, u32),
    ) {
        self.draw_frame(gpu, scene, color, depth, view_proj, clear, size, None);
    }

    /// Draw a separately uploaded model into an existing single-sample scene, retaining its
    /// colour and depth. The two cameras must project both sets of geometry into the same space.
    pub fn draw_over(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        color: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        view_proj: Mat4,
    ) {
        self.draw_scene(
            gpu,
            scene,
            if self.scene_format == self.color_format {
                &self.single
            } else {
                self.overlay_set
                    .get_or_init(|| (self.build_pipelines)(1, self.color_format))
            },
            color,
            None,
            depth,
            view_proj,
            None,
        );
    }

    /// Draw the scene through depth of field, bloom, and the final colour passes when enabled.
    #[allow(clippy::too_many_arguments)]
    fn draw_frame(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        color: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        view_proj: Mat4,
        clear: wgpu::Color,
        size: (u32, u32),
        gamma: Option<f32>,
    ) {
        // `gamma` is Some for the main view only; the Options screen's frame buffer effects switch (off in the
        // original's ini) turns the bloom, the depth of field, the colour matrix and the motion blur off there.
        let effects = gamma.is_none() || crate::gamma::frame_buffer_effects();
        let exponent = gamma.map(crate::gamma::exponent).filter(|&e| e != 1.0);
        let matrix = gamma.and(self.colour_matrix.get()).filter(|_| effects);
        let authored_curve = scene
            .colour_curve
            .as_ref()
            .filter(|_| gamma.is_some() && effects);
        let blur = gamma.and(self.motion_blur.get()).filter(|_| effects);
        let fade = scene.lighting.fade_strength.zip(scene.fade_masks)
            .filter(|_| effects && gamma.is_some());
        // The panel blur belongs to the main view, and is not a frame buffer effect of the area (see `panel_blur.rs`).
        let panel = gamma
            .map(|_| self.panel_blur_amount.get())
            .filter(|&a| a > 0.0);
        let curve = (exponent.is_some()
            || matrix.is_some()
            || authored_curve.is_some()
            || blur.is_some()
            || fade.is_some()
            || panel.is_some())
        .then(|| exponent.unwrap_or(1.0));
        let through = curve.map(|_| self.gamma.scene_view(&gpu.device, size));
        let out = through.as_ref().unwrap_or(color);
        let bloom = self
            .bloom_override
            .get()
            .or(scene.lighting.bloom)
            .filter(|_| self.bloom_enabled && effects)
            .or_else(|| {
                (self.scene_format != self.color_format).then(|| crate::bloom::BloomParams {
                    glow_intensity: 0.,
                    ..Default::default()
                })
            });
        // Bloom reads the image after depth of field, or the scene itself when the shot is sharp.
        let bloom_frame = bloom.map(|_| self.bloom.scene_view(&gpu.device, size));
        let target = bloom_frame.as_ref().unwrap_or(out);
        match self.dof_params.get().filter(|_| effects) {
            Some(params) => {
                // The depth of field reads the scene's depth, so the scene is drawn unsampled.
                let frame = self.dof.scene_view(&gpu.device, params.size);
                self.draw_scene(
                    gpu,
                    scene,
                    &self.single,
                    &frame,
                    None,
                    depth,
                    view_proj,
                    Some(clear),
                );
                if let Some(contact) = self.contact.as_ref().filter(|_| gamma.is_some()) {
                    contact.apply(gpu, &frame, depth, view_proj, size, false);
                }
                self.dof.apply(gpu, target, depth, view_proj, params);
            }
            None => {
                match &self.multi {
                    Some((_, set)) => {
                        self.ensure_msaa(gpu, size);
                        let targets = self.msaa.borrow();
                        let targets = targets.as_ref().expect("multisampled targets");
                        self.draw_scene(
                            gpu,
                            scene,
                            set,
                            &targets.color,
                            Some(target),
                            &targets.depth,
                            view_proj,
                            Some(clear),
                        );
                        if let Some(contact) = self.contact.as_ref().filter(|_| gamma.is_some()) {
                            contact.apply(gpu, target, &targets.depth, view_proj, size, true);
                        }
                    }
                    None => {
                        self.draw_scene(
                            gpu,
                            scene,
                            &self.single,
                            target,
                            None,
                            depth,
                            view_proj,
                            Some(clear),
                        );
                        if let Some(contact) = self.contact.as_ref().filter(|_| gamma.is_some()) {
                            contact.apply(gpu, target, depth, view_proj, size, false);
                        }
                    }
                }
            }
        }
        if let Some(params) = bloom {
            self.bloom.apply(gpu, out, params);
        }
        if blur.is_none() {
            self.gamma.forget_history();
        }
        if let (Some(exponent), Some(frame)) = (curve, through.as_ref()) {
            let blended = blur.map(|share| self.gamma.blend_previous(gpu, frame, size, share));
            let source = blended.as_ref().unwrap_or(frame);
            let distorted = fade.map(|(strength, [saturation, ripple])| {
                let time = self.animation_time.get()
                    .unwrap_or_else(|| self.started.elapsed().as_secs_f32());
                self.fade_vision.get_or_init(|| {
                    crate::fade_vision::FadeVision::new(&gpu.device, self.color_format)
                }).apply(gpu, source, [&scene._views[saturation], &scene._views[ripple]], size, strength, time)
            });
            let source = distorted.as_ref().unwrap_or(source);
            match panel {
                // The curve writes into the second frame, which the blur passes carry to the target
                Some(amount) => {
                    let graded = self.gamma.graded_view(&gpu.device, size);
                    self.gamma.apply(
                        gpu,
                        &graded,
                        source,
                        exponent,
                        matrix.unwrap_or(crate::gamma::IDENTITY),
                        authored_curve,
                    );
                    self.panel_blur.apply(gpu, color, &graded, size, amount);
                }
                None => self.gamma.apply(
                    gpu,
                    color,
                    source,
                    exponent,
                    matrix.unwrap_or(crate::gamma::IDENTITY),
                    authored_curve,
                ),
            }
        }
    }

    /// The multisampled targets of the main view, made again when the size changes.
    fn ensure_msaa(&self, gpu: &Gpu, size: (u32, u32)) {
        let Some((samples, _)) = &self.multi else {
            return;
        };
        let mut msaa = self.msaa.borrow_mut();
        if msaa.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        *msaa = Some(MsaaTargets {
            size,
            color: target_view(gpu, size, self.scene_format, *samples, usage),
            depth: target_view(
                gpu,
                size,
                DEPTH_FORMAT,
                *samples,
                usage
                    | if self.contact.is_some() || crate::features::SOFT_PARTICLES.on() {
                        wgpu::TextureUsages::TEXTURE_BINDING
                    } else {
                        wgpu::TextureUsages::empty()
                    },
            ),
        });
    }

    /// A single-sampled reflection reuses this frame's lighting and shadow maps.
    #[allow(clippy::too_many_arguments)]
    fn draw_planar_capture(
        &self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        scene: &GpuScene,
        view: &mirror::View,
        target: &PlanarTarget,
        mut camera: CameraUniform,
        decals: &[wgpu::BindGroup],
        clear: Option<wgpu::Color>,
        kind: ViewKind<'_>,
    ) {
        let vp = view.view_proj;
        let eye = eye_of(&vp);
        camera.view_proj = vp.to_cols_array_2d();
        camera.eye[..3].copy_from_slice(&eye.to_array());
        camera.view_dir = (-vp.row(3).truncate())
            .normalize_or_zero()
            .extend(0.0)
            .to_array();
        // Mark captures so they never sample themselves or run near-view terrain relief.
        let water = matches!(kind, ViewKind::Water);
        camera.water_reflection = [0.0, if water { -1.0 } else { -2.0 }, 0.0, 0.0];
        gpu.queue
            .write_buffer(&target.camera, 0, bytemuck::bytes_of(&camera));
        let width = view.size.0 as f32;
        let height = view.size.1 as f32;
        let posed = scene.posed.borrow();
        let mut lists = self.visible.borrow_mut();
        visible_draws(&mut lists, scene, &Frustum::new(vp), &vp, &posed, kind);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(if water { "water reflection" } else { "mirror capture" }),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.color,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear.unwrap_or(wgpu::Color::BLACK)),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &target.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: self.timing.as_ref()
                .filter(|_| water && gpu_timing_wanted()).map(GpuTiming::water_reflection),
            occlusion_query_set: None,
        });
        pass.set_viewport(0.0, 0.0, width, height, 0.0, 1.0);
        pass.set_bind_group(0, &target.camera_group, &[]);
        pass.set_bind_group(2, &scene.palette_group, &[]);
        draw_world(
            &mut pass,
            scene,
            &self.single,
            &lists,
            eye,
            decals,
            &self.default_decal,
            &[],
            |_| false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_scene(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        set: &PipelineSet,
        color: &wgpu::TextureView,
        resolve: Option<&wgpu::TextureView>,
        depth: &wgpu::TextureView,
        view_proj: Mat4,
        clear: Option<wgpu::Color>,
    ) {
        profile::time("draw submission", || {
            let timing = self.timing.as_ref().filter(|_| gpu_timing_wanted());
            scene.update_terrain_lod(&view_proj);
            let layers = self.layers.borrow();
            let frustum = Frustum::new(view_proj);
            let final_target = resolve.unwrap_or(color);
            let size = (
                final_target.texture().width(),
                final_target.texture().height(),
            );
            let posed = scene.posed.borrow();
            let eye = eye_of(&view_proj);
            let mut reflected = Vec::new();
            if clear.is_some() && self.mirror_layout.is_some() && !scene.mirrors.is_empty() {
                let mut groups: Vec<(Vec<&MirrorPanel>, mirror::ProjectedPanel)> = Vec::new();
                for panel in &scene.mirrors {
                    let draw = &scene.draws[panel.draw];
                    let visible = if draw.local_bounds.is_some() {
                        draw.drawn(&frustum, &posed)
                    } else {
                        !draw.hidden.get() && draw.lod_visible()
                    };
                    if !visible {
                        continue;
                    }
                    if let Some(projected) = mirror::ProjectedPanel::new(
                        view_proj, draw.state.get().transform, panel.plane, panel.bounds,
                    ) {
                        if let Some(panels) = groups.iter_mut().find_map(|(panels, bounds)| {
                            (panels[0].tinted == panel.tinted && bounds.merge(&projected)).then_some(panels)
                        }) {
                            panels.push(panel);
                        } else {
                            groups.push((vec![panel], projected));
                        }
                    }
                }
                reflected.extend(groups.into_iter().filter_map(|(panels, projected)| {
                    Some((panels, projected.view(view_proj, eye, size)?))
                }));
                reflected.sort_unstable_by(|a, b| b.1.coverage.total_cmp(&a.1.coverage));
                reflected.truncate(mirror::MAX_VIEWS);
            }
            let water_candidates: Vec<_> = if clear.is_some_and(|color| color.a >= 1.0)
                && view_proj.row(3).truncate().length_squared() > 1e-8
            {
                scene.water_planes.iter().filter_map(|&index| {
                    let draw = &scene.draws[index];
                    let bounds = draw.world.get();
                    let extent = bounds.max - bounds.min;
                    if extent.z > 0.09 || extent.x.min(extent.y) < 0.4
                        || !draw.drawn(&frustum, &posed)
                    {
                        return None;
                    }
                    let view = mirror::View::water(view_proj, eye, bounds, size)?;
                    Some((index, bounds.center().z, view))
                }).collect()
            } else {
                Vec::new()
            };
            let mut water_occlusion = scene.water_occlusion.borrow_mut();
            if let Some(occlusion) = water_occlusion.as_mut() {
                occlusion.poll(gpu);
            }
            let water_view = water_candidates.iter().filter(|(index, _, _)| {
                water_occlusion.as_ref().is_none_or(|o| !o.visible.contains(&(*index, false)))
            }).max_by(|a, b| a.2.coverage.total_cmp(&b.2.coverage)).map(|(_, height, view)| (*height, view));
            let query_planes: Vec<_> = if water_occlusion.as_ref().is_some_and(|o| o.pending.is_none()) {
                water_candidates.iter().take(WaterOcclusion::MAX_PLANES).map(|&(index, _, _)| index).collect()
            } else {
                Vec::new()
            };
            let mut capture = None;
            let fit = profile::time("write camera", || {
                self.prepare_camera(
                    gpu,
                    scene,
                    view_proj,
                    water_view,
                    (water_view.is_some() || !reflected.is_empty()).then_some(&mut capture),
                )
            });
            let refraction_view = (self.refraction_enabled
                && clear.is_some()
                && crate::gamma::frame_buffer_effects())
            .then_some(&frustum);
            let particles = profile::time("particles prepare", || {
                self.prepare_particles(gpu, &layers, refraction_view)
            });
            let has_distortion = particles
                .iter()
                .any(|b| matches!(b.blend, particles::ParticleBlend::Distortion(_)));
            let mut refraction = self.refraction.borrow_mut();
            let frame = if has_distortion {
                let size = (color.texture().width(), color.texture().height());
                let samples = color.texture().sample_count();
                if refraction
                    .as_ref()
                    .is_none_or(|r| !r.matches(size, samples))
                {
                    *refraction = Some(crate::refraction::Refraction::new(
                        gpu,
                        self.scene_format,
                        size,
                        samples,
                        &self.camera_layout,
                        &self.particle_texture_layout,
                    ));
                }
                refraction.as_ref()
            } else {
                None
            };
            let (color, resolve) = match (frame, resolve) {
                (Some(r), Some(_)) => (color, Some(&r.scene)),
                (Some(r), None) => (&r.scene, None),
                _ => (color, resolve),
            };
            let locals = self.local_shadow.get();
            let count = locals.iter().flatten().count();
            if fit.is_some() || count != 0 {
                self.shadows.write_views(&gpu.queue, fit.as_ref(), &locals);
                let mut shadow_encoder = gpu
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("shadow maps"),
                    });
                if let Some(fit) = &fit {
                    profile::time("shadow pass", || {
                        self.shadows.record_sun(
                            &gpu.device,
                            &mut shadow_encoder,
                            scene,
                            fit,
                            timing,
                        );
                    });
                }
                for (slot, entry) in locals.iter().enumerate() {
                    if let Some((light, matrices)) = entry {
                        profile::time("local shadow pass", || {
                            self.shadows.record_local(
                                &mut shadow_encoder,
                                scene,
                                *light,
                                matrices,
                                slot,
                                count,
                                timing,
                            );
                        });
                    }
                }
                profile::time("shadow submit", || {
                    gpu.queue.submit(Some(shadow_encoder.finish()));
                });
                if let Some(fit) = &fit {
                    self.shadows.dump_if_requested(gpu, fit);
                }
            }

            let decals = self.effect_textures.groups.borrow();
            let mut targets = self.mirror_targets.borrow_mut();
            if let Some(layout) = &self.mirror_layout {
                while targets.len() < reflected.len() {
                    targets.push(MirrorTarget::new(self, gpu, layout));
                }
            }

            let pass_started = std::time::Instant::now();
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("viewer"),
                });
            let mut water_target = self.water_target.borrow_mut();
            let main_camera_group = if let (Some((_, view)), Some(camera)) = (water_view, capture) {
                let target = water_target.get_or_insert_with(|| WaterTarget::new(self, gpu));
                profile::time("water reflection encode", || {
                    self.draw_planar_capture(
                        gpu, &mut encoder, scene, view, &target.capture, camera, &decals,
                        clear, ViewKind::Water,
                    );
                });
                // Metal may return command-buffer timestamps for multiple passes. Keep the
                // capture and the main pass separate when measuring.
                if timing.is_some() {
                    gpu.queue.submit(Some(encoder.finish()));
                    encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("viewer after timed water reflection"),
                    });
                }
                &target.main_group
            } else {
                &self.camera_group
            };
            profile::count("water reflection captures", u32::from(water_view.is_some()));
            if let Some(camera) = capture {
                profile::time("mirror captures", || {
                    for ((panels, view), target) in reflected.iter().zip(targets.iter()) {
                        let uniform = MirrorUniform {
                            view_proj: view.view_proj.to_cols_array_2d(),
                            viewport: [
                                view.size.0 as f32 / mirror::MAX_SIDE as f32,
                                view.size.1 as f32 / mirror::MAX_SIDE as f32,
                                view.opacity,
                                f32::from(u8::from(panels[0].tinted)),
                            ],
                        };
                        gpu.queue.write_buffer(&target.uniform, 0, bytemuck::bytes_of(&uniform));
                        self.draw_planar_capture(
                            gpu,
                            &mut encoder,
                            scene,
                            view,
                            &target.capture,
                            camera,
                            &decals,
                            clear,
                            ViewKind::Mirror(panels),
                        );
                    }
                });
            }
            profile::count("mirror captures", reflected.len() as u32);
            {
                let mut lists = self.visible.borrow_mut();
                visible_draws(&mut lists, scene, &frustum, &view_proj, &posed, ViewKind::Main);
                let soft = set.particles.soft.as_deref().filter(|_| {
                    depth
                        .texture()
                        .usage()
                        .contains(wgpu::TextureUsages::TEXTURE_BINDING)
                        && particles.iter().any(|p| {
                            matches!(
                                p.blend,
                                particles::ParticleBlend::Alpha
                                    | particles::ParticleBlend::Additive
                            )
                        })
                });
                let final_resolve = resolve;
                let resolve = if soft.is_some() { None } else { resolve };
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("viewer"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: color,
                        depth_slice: None,
                        resolve_target: resolve,
                        ops: wgpu::Operations {
                            load: clear.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
                            // A multisampled colour is only read by the resolve.
                            store: if resolve.is_some() {
                                wgpu::StoreOp::Discard
                            } else {
                                wgpu::StoreOp::Store
                            },
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: depth,
                        depth_ops: Some(wgpu::Operations {
                            load: clear.map_or(wgpu::LoadOp::Load, |_| wgpu::LoadOp::Clear(1.0)),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: timing.map(GpuTiming::main),
                    occlusion_query_set: water_occlusion.as_ref().filter(|_| !query_planes.is_empty()).map(|o| &o.queries),
                });
                pass.set_bind_group(0, main_camera_group, &[]);
                pass.set_bind_group(2, &scene.palette_group, &[]);
                let stats = draw_world(
                    &mut pass,
                    scene,
                    set,
                    &lists,
                    eye,
                    &decals,
                    &self.default_decal,
                    &query_planes,
                    |pass| {
                        if let Some(pipeline) =
                            set.mirror.as_ref().filter(|_| !reflected.is_empty())
                        {
                            pass.set_pipeline(pipeline);
                            for ((panels, _), target) in reflected.iter().zip(targets.iter()) {
                                pass.set_bind_group(2, &target.overlay_group, &[]);
                                for panel in panels {
                                    let draw = &scene.draws[panel.draw];
                                    pass.set_bind_group(1, Some(&*draw.group), &[draw.uniform_offset]);
                                    pass.set_vertex_buffer(0, draw.vertices.slice(..));
                                    pass.set_index_buffer(
                                        panel.indices.slice(..),
                                        wgpu::IndexFormat::Uint16,
                                    );
                                    pass.draw_indexed(0..panel.index_count, 0, 0..1);
                                }
                            }
                            pass.set_bind_group(2, &scene.palette_group, &[]);
                            return true;
                        }
                        false
                    },
                );
                profile::count("main draws", stats.draws);
                profile::count("main tree LOD triangles", stats.tree_triangles);
                profile::count("main skinned draws", stats.skinned);
                profile::count_frame_draws(stats.draws, stats.skinned);
                // Sampling the depth attachment requires ending the writable pass.
                // Defer MSAA resolve until after the last translucent particle.
                let particle_set = soft.unwrap_or(&set.particles);
                let depth_group = particle_set.depth_layout.as_ref().map(|layout| {
                    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("soft particle depth"),
                        layout,
                        entries: &[wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(depth),
                        }],
                    })
                });
                if let Some(group) = &depth_group {
                    drop(pass);
                    pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("soft particles"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: color,
                            depth_slice: None,
                            resolve_target: final_resolve,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: if final_resolve.is_some() {
                                    wgpu::StoreOp::Discard
                                } else {
                                    wgpu::StoreOp::Store
                                },
                            },
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: depth,
                            depth_ops: None,
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                    });
                    pass.set_bind_group(0, main_camera_group, &[]);
                    pass.set_bind_group(2, group, &[]);
                }
                // The particles last: blended over the scene, depth-read but not written.
                for batch in &particles {
                    if matches!(batch.blend, particles::ParticleBlend::Distortion(_)) {
                        continue;
                    }
                    pass.set_bind_group(1, &batch.group, &[]);
                    pass.set_vertex_buffer(0, batch.vertices.slice(batch.range.clone()));
                    if batch.blend == particles::ParticleBlend::ReceiverModulate {
                        pass.set_pipeline(Renderer::stain_base_pipeline(particle_set));
                        pass.draw(0..batch.count, 0..1);
                    }
                    pass.set_pipeline(Renderer::particle_pipeline(particle_set, batch.blend));
                    pass.draw(0..batch.count, 0..1);
                }
            }
            if let Some(occlusion) = water_occlusion.as_ref().filter(|_| !query_planes.is_empty()) {
                occlusion.resolve(&mut encoder, query_planes.len());
            }
            let mut refraction_start = None;
            if let Some(r) = frame {
                if timing.is_some() {
                    // Metal can report a command buffer's time for multiple passes.
                    // Submit the main draw separately when measuring refraction.
                    gpu.queue.submit(Some(encoder.finish()));
                    let _ = gpu.device.poll(wgpu::PollType::wait());
                    refraction_start = Some(std::time::Instant::now());
                    encoder = gpu
                        .device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("timed refraction"),
                        });
                }
                r.apply(
                    &mut encoder,
                    &self.camera_group,
                    depth,
                    final_target,
                    &particles,
                    timing,
                );
            }
            profile::add("main pass encode", pass_started.elapsed());
            profile::time("main pass submit", || {
                gpu.queue.submit(Some(encoder.finish()));
            });
            if let Some(occlusion) = water_occlusion.as_mut().filter(|_| !query_planes.is_empty()) {
                occlusion.request(query_planes);
            }
            if let Some(start) = refraction_start {
                let _ = gpu.device.poll(wgpu::PollType::wait());
                profile::add("refraction synchronized", start.elapsed());
            }
            // The GPU times, when profiling: reading them waits for the GPU (see `GpuTiming::read`)
            if let Some(timing) = timing {
                if let Some([main, shadow, refraction_ms, local_ms, water_ms]) =
                    timing.read_all(gpu, fit.is_some())
                {
                    profile::set_gpu(
                        main,
                        fit.is_some().then_some(shadow),
                        (self.local_shadow.get().iter().any(Option::is_some)).then_some(local_ms),
                    );
                    if self.local_shadow.get().iter().any(Option::is_some) {
                        profile::add(
                            "gpu local shadow",
                            std::time::Duration::from_secs_f64(local_ms / 1000.0),
                        );
                    }
                    profile::add(
                        "gpu main",
                        std::time::Duration::from_secs_f64(main / 1000.0),
                    );
                    if water_view.is_some() {
                        profile::add("gpu water reflection", std::time::Duration::from_secs_f64(water_ms / 1000.0));
                    }
                    if frame.is_some() {
                        profile::add(
                            "gpu refraction",
                            std::time::Duration::from_secs_f64(refraction_ms / 1000.0),
                        );
                    }
                    if fit.is_some() {
                        profile::add(
                            "gpu shadow",
                            std::time::Duration::from_secs_f64(shadow / 1000.0),
                        );
                    }
                }
            }
        });
    }

    /// Render `scene` offscreen at `width` x `height` and read the result back as RGBA8.
    pub fn render_offscreen(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        view_proj: Mat4,
        width: u32,
        height: u32,
    ) -> Result<image::RgbaImage> {
        self.render_offscreen_with(gpu, scene, view_proj, width, height, &mut |_| {})
    }

    /// As [`Renderer::render_offscreen`], with `over` drawn on the image after the scene, as the
    /// window draws its overlay on the frame.
    pub fn render_offscreen_with(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        view_proj: Mat4,
        width: u32,
        height: u32,
        over: &mut dyn FnMut(&wgpu::TextureView),
    ) -> Result<image::RgbaImage> {
        self.render_offscreen_cleared(gpu, scene, view_proj, width, height, CLEAR_COLOR, over)
    }

    /// As [`Renderer::render_offscreen_with`], on a background of `clear`.
    #[allow(clippy::too_many_arguments)]
    pub fn render_offscreen_cleared(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        view_proj: Mat4,
        width: u32,
        height: u32,
        clear: wgpu::Color,
        over: &mut dyn FnMut(&wgpu::TextureView),
    ) -> Result<image::RgbaImage> {
        self.read_frame(gpu, width, height, |color_view| {
            let usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
            // The depth of field belongs to the main view (its frame size), not to an offscreen picture
            // of another size (a portrait drawn during a cutscene): draw the scene without it. A
            // multisampled renderer draws the picture through its multisampled colour, resolved into it.
            // An opaque picture takes the area's bloom as the main view does; a clear one (a portrait) not.
            let bloom = scene
                .lighting
                .bloom
                .filter(|_| self.bloom_enabled && clear.a >= 1.0)
                .or_else(|| {
                    (self.scene_format != self.color_format).then(|| crate::bloom::BloomParams {
                        glow_intensity: 0.,
                        ..Default::default()
                    })
                });
            let frame = bloom.map(|_| self.bloom.scene_view(&gpu.device, (width, height)));
            let target = frame.as_ref().unwrap_or(color_view);
            match &self.multi {
                Some((samples, set)) => {
                    let msaa =
                        target_view(gpu, (width, height), self.scene_format, *samples, usage);
                    let depth = target_view(
                        gpu,
                        (width, height),
                        DEPTH_FORMAT,
                        *samples,
                        usage | wgpu::TextureUsages::TEXTURE_BINDING,
                    );
                    self.draw_scene(
                        gpu,
                        scene,
                        set,
                        &msaa,
                        Some(target),
                        &depth,
                        view_proj,
                        Some(clear),
                    );
                }
                None => {
                    let depth = target_view(
                        gpu,
                        (width, height),
                        DEPTH_FORMAT,
                        1,
                        usage | wgpu::TextureUsages::TEXTURE_BINDING,
                    );
                    self.draw_scene(
                        gpu,
                        scene,
                        &self.single,
                        target,
                        None,
                        &depth,
                        view_proj,
                        Some(clear),
                    );
                }
            }
            if let Some(params) = bloom {
                self.bloom.apply(gpu, color_view, params);
            }
            over(color_view);
        })
    }

    /// Capture the main view after the window's frame effects and before presenting it.
    pub fn render_main_offscreen_with(
        &self,
        gpu: &Gpu,
        scene: &GpuScene,
        view_proj: Mat4,
        width: u32,
        height: u32,
        over: &mut dyn FnMut(&wgpu::TextureView),
    ) -> Result<image::RgbaImage> {
        self.read_frame(gpu, width, height, |color| {
            let depth = target_view(
                gpu,
                (width, height),
                DEPTH_FORMAT,
                1,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            );
            self.draw(gpu, scene, color, &depth, view_proj, (width, height));
            over(color);
        })
    }

    fn read_frame(
        &self,
        gpu: &Gpu,
        width: u32,
        height: u32,
        draw: impl FnOnce(&wgpu::TextureView),
    ) -> Result<image::RgbaImage> {
        if width == 0 || height == 0 {
            bail!("image size must be non-zero");
        }
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let color = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen color"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
        draw(&color_view);
        // Rows in a copy must be padded to the copy alignment.
        let unpadded = 4 * width;
        let padded = unpadded.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(padded) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("readback"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &color,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            size,
        );
        gpu.queue.submit(Some(encoder.finish()));

        let read_started = std::time::Instant::now();
        let slice = readback.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        gpu.device
            .poll(wgpu::PollType::wait())
            .context("waiting for the GPU")?;
        rx.recv()
            .context("readback channel closed")?
            .context("mapping the readback buffer")?;

        let mapped = slice.get_mapped_range();
        let mut pixels = Vec::with_capacity((unpadded * height) as usize);
        for row in mapped.chunks_exact(padded as usize).take(height as usize) {
            pixels.extend_from_slice(&row[..unpadded as usize]);
        }
        drop(mapped);
        readback.unmap();
        profile::add("readback", read_started.elapsed());
        if matches!(
            self.color_format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        ) {
            for px in pixels.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }

        image::RgbaImage::from_raw(width, height, pixels).context("building the image")
    }
}

#[derive(Default)]
struct VisibleDraws {
    opaque: Vec<(f32, usize)>,
    translucent: Vec<(f32, usize)>,
}

#[derive(Clone, Copy)]
enum ViewKind<'a> {
    Main,
    Mirror(&'a [&'a MirrorPanel]),
    Water,
}

fn visible_draws(
    lists: &mut VisibleDraws,
    scene: &GpuScene,
    frustum: &Frustum,
    view_proj: &Mat4,
    posed: &PoseBounds,
    kind: ViewKind<'_>,
) {
    lists.opaque.clear();
    lists.translucent.clear();
    let mut cover_eye = None;
    for (index, draw) in scene.draws.iter().enumerate() {
        match kind {
            ViewKind::Mirror(panels) if panels.iter().any(|panel| index == panel.draw) => continue,
            // Water stays out of its own capture. Small effects and grass cards would
            // mostly disappear in the ripple filter, so leave them out of this pass.
            ViewKind::Water if draw.surface == Surface::Water || draw.surface.is_additive()
                || draw.flags[2] == 5.0 => continue,
            _ => {}
        }
        if draw.flags[2] == 5.0 {
            let eye = *cover_eye.get_or_insert_with(|| eye_of(view_proj));
            let bounds = draw.world.get();
            let closest = eye.clamp(bounds.min, bounds.max);
            if closest.distance_squared(eye) >= crate::outdoors::COVER_DISTANCE.powi(2) {
                continue;
            }
        }
        if !draw.drawn(frustum, posed) {
            continue;
        }
        let centre = draw.state.get().transform.transform_point3(draw.centre);
        let depth = (*view_proj * centre.extend(1.0)).w;
        if draw.surface.is_translucent() {
            let depth = if draw.surface == Surface::Clouds {
                f32::INFINITY
            } else {
                depth
            };
            lists.translucent.push((depth, index));
        } else {
            let depth = if matches!(draw.surface, Surface::Sky | Surface::SkyShader) {
                f32::INFINITY
            } else {
                depth
            };
            lists.opaque.push((depth, index));
        }
    }
    // Front-to-back opaque draws let the depth test reject shaded fragments.
    // The index preserves the previous stable order for equal depths.
    lists.opaque.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    lists.translucent.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
}

#[derive(Default)]
struct DrawStats {
    draws: u32,
    skinned: u32,
    tree_triangles: u32,
}

/// Submit the same materials and posed geometry from either the player's or a mirror's camera.
#[allow(clippy::too_many_arguments)]
fn draw_world(
    pass: &mut wgpu::RenderPass<'_>,
    scene: &GpuScene,
    set: &PipelineSet,
    lists: &VisibleDraws,
    eye: Vec3,
    decals: &[wgpu::BindGroup],
    default_decal: &wgpu::BindGroup,
    query_planes: &[usize],
    overlays: impl FnOnce(&mut wgpu::RenderPass<'_>) -> bool,
) -> DrawStats {
    let bind_decal = |pass: &mut wgpu::RenderPass<'_>, last: &mut Option<usize>, draw: &GpuDraw| {
        let index = draw
            .state
            .get()
            .remote
            .and_then(|r| decals.get(r.decal).map(|_| r.decal));
        let id = index.unwrap_or(usize::MAX);
        if *last != Some(id) {
            pass.set_bind_group(3, index.map_or(default_decal, |i| &decals[i]), &[]);
            *last = Some(id);
        }
    };
    let mut stats = DrawStats::default();
    let mut bound = Bound::default();
    let mut decal = None;
    for draw in lists
        .translucent
        .iter()
        .map(|&(_, i)| &scene.draws[i])
        .filter(|d| d.surface == Surface::Hair)
    {
        bind_decal(pass, &mut decal, draw);
        let hair = &set.hair[usize::from(draw.influences.is_some())];
        bound.draw(pass, &hair[0], draw);
        bound.draw(pass, &hair[1], draw);
    }
    let mut overlays = Some(overlays);
    for list in [&lists.opaque, &lists.translucent] {
        for &(_, i) in list {
            let draw = &scene.draws[i];
            bind_decal(pass, &mut decal, draw);
            if draw.surface == Surface::Hair {
                let hair = &set.hair[usize::from(draw.influences.is_some())];
                bound.draw(pass, &hair[2], draw);
                bound.draw(pass, &hair[3], draw);
                stats.draws += 2;
            } else {
                let pipeline = pipeline_for(set, draw);
                if let Some(lod) = &draw.tree_lod {
                    let mut runs = lod.runs(eye);
                    let Some(first) = runs.next() else { continue };
                    bound.bind(pass, pipeline, draw, &draw.group);
                    for range in std::iter::once(first).chain(runs) {
                        stats.tree_triangles += (range.end - range.start) / 3;
                        pass.draw_indexed(range, 0, 0..1);
                        stats.draws += 1;
                    }
                } else {
                    let query = query_planes.iter().position(|&index| index == i);
                    if let Some(slot) = query {
                        pass.begin_occlusion_query(slot as u32);
                    }
                    bound.draw(pass, pipeline, draw);
                    if query.is_some() {
                        pass.end_occlusion_query();
                    }
                    stats.draws += 1;
                }
            }
            stats.skinned += u32::from(draw.influences.is_some());
        }
        if overlays.take().is_some_and(|overlay| overlay(pass)) {
            bound = Bound::default();
            decal = None;
        }
    }
    stats
}

/// The pipeline of a draw, by its surface and whether it is skinned, from `set`.
fn pipeline_for<'a>(set: &'a PipelineSet, draw: &GpuDraw) -> &'a wgpu::RenderPipeline {
    let skinned = draw.influences.is_some();
    use crate::scene::AlphaMode;
    match (draw.surface, skinned) {
        (
            Surface::AuthoredAlpha {
                mode: AlphaMode::DepthBlend,
                two_sided: true,
                ..
            },
            false,
        ) => &set.eyelash,
        (
            Surface::AuthoredAlpha {
                mode: AlphaMode::DepthBlend,
                two_sided: true,
                ..
            },
            true,
        ) => &set.eyelash_skinned,
        (
            Surface::AuthoredAlpha {
                mode: AlphaMode::DepthBlend,
                ..
            },
            false,
        ) => &set.depth_alpha,
        (
            Surface::AuthoredAlpha {
                mode: AlphaMode::DepthBlend,
                ..
            },
            true,
        ) => &set.depth_alpha_skinned,
        (Surface::VialGlass, false) => &set.depth_alpha,
        (Surface::VialGlass, true) => &set.depth_alpha_skinned,
        (s, false) if s.is_additive() => &set.additive,
        (s, true) if s.is_additive() => &set.additive_skinned,
        (Surface::Sky | Surface::SkyShader, false) => &set.sky,
        (Surface::Clouds, false) => &set.clouds,
        (Surface::Eyelash, false) => &set.eyelash,
        (Surface::Eyelash, true) => &set.eyelash_skinned,
        (Surface::Additive, false) => &set.additive,
        (Surface::Additive, true) => &set.additive_skinned,
        (s, false) if s.is_translucent() => &set.alpha,
        (s, true) if s.is_translucent() => &set.alpha_skinned,
        (_, false) if draw.cutout() => &set.cutout,
        (_, true) if draw.cutout() => &set.cutout_skinned,
        // Only specialize when the lightmap and palette flags agree. Some
        // terrain pieces are plain materials and still need the general path.
        (Surface::Opaque, false) if draw.flags[1] == 1.0 && draw.terrain.is_none() => &set.room,
        (Surface::Opaque, false) if draw.flags[1] == 2.0 && draw.terrain.is_some() => &set.terrain,
        (_, false) => &set.opaque,
        (_, true) => &set.skinned,
    }
}

/// A render target of `size` with `samples` samples per pixel, as a view.
pub(crate) fn target_view(
    gpu: &Gpu,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    samples: u32,
    usage: wgpu::TextureUsages,
) -> wgpu::TextureView {
    gpu.device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("viewer target"),
            size: wgpu::Extent3d {
                width: size.0.max(1),
                height: size.1.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

/// The object uniform of a draw with `transform`, the given flags, object id, surface code and
/// water constants.
/// The box of `local` (a model-space box) under `transform`: the box of its eight corners. An empty
/// `local` (or none) gives an empty box, which culls nothing it is tested for.
fn world_bounds(local: Option<Aabb>, transform: Mat4) -> Aabb {
    let Some(local) = local.filter(|l| l.min.x <= l.max.x) else {
        return Aabb::EMPTY;
    };
    let mut world = Aabb::EMPTY;
    for corner in 0..8u32 {
        let pick = |bit: u32, lo: f32, hi: f32| if corner & bit == 0 { lo } else { hi };
        let p = Vec3::new(
            pick(1, local.min.x, local.max.x),
            pick(2, local.min.y, local.max.y),
            pick(4, local.min.z, local.max.z),
        );
        world.include(transform.transform_point3(p));
    }
    world
}

fn plant_world_bounds(local: Option<Aabb>, transform: Mat4, sway: f32) -> Aabb {
    let mut bounds = world_bounds(local, transform);
    // Bound the same horizontal displacement as the shader, including peak gusts.
    let pad = Vec3::new(3.6 * sway, 3.6 * sway, 0.0);
    bounds.min -= pad;
    bounds.max += pad;
    bounds
}

/// How far a skinned draw's weights may be from summing to one, before the draw is not bounded.
const SKIN_WEIGHT_TOLERANCE: f32 = 1e-4;

/// Added to each side of a skinned draw's box, relative to its size: covers the rounding of the
/// weights (within `SKIN_WEIGHT_TOLERANCE`) and of the box's own arithmetic.
const SKIN_PAD: f32 = 1e-3;

/// The box of a bind-pose box `bind` under the palette matrix `m`, exactly: the centre moves with
/// `m`, and the half-extent by the absolute values of `m`'s linear part (the box of an affine image
/// of a box is that, for the axis-aligned box).
fn posed_box(bind: &Aabb, m: Mat4) -> Aabb {
    let centre = bind.center();
    let half = bind.max - centre;
    let abs = Mat3::from_cols(
        m.x_axis.truncate().abs(),
        m.y_axis.truncate().abs(),
        m.z_axis.truncate().abs(),
    );
    let c = m.transform_point3(centre);
    let e = abs * half;
    Aabb {
        min: c - e,
        max: c + e,
    }
}

/// The model-space box of a skinned draw with `joints`: the union of their posed boxes, padded.
/// Every vertex of the draw is in it, whatever the pose (the skin is a weighted sum of the joints'
/// matrices, so a vertex lies in the convex hull of the joints' posed boxes). None when no joint
/// has a box.
fn skin_box(joints: &[u32], posed: &[Aabb]) -> Option<Aabb> {
    let mut union = Aabb::EMPTY;
    for b in joints.iter().filter_map(|&j| posed.get(j as usize)) {
        if b.min.x <= b.max.x {
            union.include(b.min);
            union.include(b.max);
        }
    }
    if union.min.x > union.max.x {
        return None;
    }
    let pad = SKIN_PAD * (1.0 + union.min.abs().max(union.max.abs()).max_element());
    Some(Aabb {
        min: union.min - Vec3::splat(pad),
        max: union.max + Vec3::splat(pad),
    })
}

/// Whether a skinned draw may be in view: its skin box under the draw's `transform` meets the
/// frustum. A draw without joints (it cannot be bounded) is taken to be.
#[cfg(test)]
fn skinned_in_view(
    joints: Option<&[u32]>,
    posed: &[Aabb],
    transform: Mat4,
    frustum: &Frustum,
) -> bool {
    let Some(local) = joints.and_then(|joints| skin_box(joints, posed)) else {
        return true;
    };
    let world = world_bounds(Some(local), transform);
    frustum.intersects_aabb(world.min, world.max)
}

/// Estimate signed concavity from one-ring normal and position differences, then smooth it
/// over the same edges. Positions are in model metres, so the result is inverse metres.
/// Each face vertex carries this scalar in the otherwise unused first lightmap coordinate.
fn face_concavity(vertices: &mut [Vertex], indices: &[u16]) {
    let mut numerator = vec![0.0f32; vertices.len()];
    let mut denominator = vec![0.0f32; vertices.len()];
    let mut edges = Vec::with_capacity(indices.len());
    for tri in indices.chunks_exact(3) {
        for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
            let (a, b) = (a as usize, b as usize);
            if a >= vertices.len() || b >= vertices.len() || a == b {
                continue;
            }
            let dp = Vec3::from(vertices[b].position) - Vec3::from(vertices[a].position);
            let dn = Vec3::from(vertices[b].normal).normalize_or_zero()
                - Vec3::from(vertices[a].normal).normalize_or_zero();
            let length2 = dp.length_squared();
            if !length2.is_finite() || length2 < 1e-12 {
                continue;
            }
            let value = -dp.dot(dn);
            if !value.is_finite() {
                continue;
            }
            for i in [a, b] {
                numerator[i] += value;
                denominator[i] += length2;
            }
            edges.push((a, b));
        }
    }
    let curvature: Vec<f32> = numerator
        .iter()
        .zip(&denominator)
        .map(|(&n, &d)| if d > 0.0 { (n / d).max(0.0) } else { 0.0 })
        .collect();
    let mut sum = curvature.clone();
    let mut count = vec![1u32; vertices.len()];
    for (a, b) in edges {
        sum[a] += curvature[b];
        sum[b] += curvature[a];
        count[a] += 1;
        count[b] += 1;
    }
    for (i, vertex) in vertices.iter_mut().enumerate() {
        vertex.uv1[0] = sum[i] / count[i] as f32;
    }
}

/// The joints a skinned draw takes weight from, each with the box of the draw's vertices that
/// weight is on (sorted by joint). None when the skin cannot be bounded: a vertex whose influences
/// are not one per vertex, a negative weight, weights that do not sum to one, or a joint beyond
/// the `palette_len` matrices.
fn skin_bounds(
    vertices: &[Vertex],
    influences: &[Influence],
    palette_len: usize,
) -> Option<Vec<(usize, Aabb)>> {
    if vertices.len() != influences.len() {
        return None;
    }
    let mut boxes: HashMap<usize, Aabb> = HashMap::new();
    for (v, s) in vertices.iter().zip(influences) {
        let sum: f32 = s.weights.iter().sum();
        let negative = s.weights.iter().any(|&w| w < 0.0 || w.is_nan());
        if negative || sum.is_nan() || (sum - 1.0).abs() > SKIN_WEIGHT_TOLERANCE {
            return None;
        }
        for (&j, &w) in s.joints.iter().zip(&s.weights) {
            if w <= 0.0 {
                continue;
            }
            let j = j as usize;
            if j >= palette_len {
                return None;
            }
            boxes
                .entry(j)
                .or_insert(Aabb::EMPTY)
                .include(Vec3::from(v.position));
        }
    }
    let mut out: Vec<(usize, Aabb)> = boxes.into_iter().collect();
    out.sort_by_key(|(j, _)| *j);
    Some(out)
}

/// The textures of an object bind group: diffuse, lightmap, normal, specular and the terrain masks.
type BindKey = (usize, usize, usize, usize, [usize; 3]);

/// What a draw's shader reads besides its diffuse: a normal map, a specular mask, the terrain blend.
#[derive(Clone, Copy, Default)]
struct DrawMaps {
    normal: bool,
    specular: bool,
    emissive: bool,
    /// 1 for a face, 2 for the skin pixels of an equipment atlas.
    skin: u32,
    terrain: Option<TerrainParams>,
    remote: Option<RemoteMaterial>,
    /// The draw's object tag, and whether it is of the "character" category (a skinned draw): both
    /// pick which point lights light it (`shader.wgsl`, `light_applies`).
    light_tag: u32,
    character: bool,
    /// The point lights the draw takes (see [`DrawState::lights`]).
    lights: [u32; 4],
    /// The eye constants of the draw (see [`Draw::eye`]).
    eye: [f32; 4],
    /// The falloff constants of the draw (see [`Draw::falloff`]).
    falloff: [f32; 4],
    /// The probe the draw reads (one more than its index, 0 for none) and its reflection constants.
    probe: u32,
    probe_blend: [[f32; 4]; MAX_PROBES / 4],
    probe_blended_sh: [[[f32; 4]; 4]; 3],
    reflection: [f32; 2],
    /// The draw does not sample the sun's shadow maps (its mesh's ReceiveRuntimeShadow is 0).
    no_receive_shadow: bool,
    /// The relief map's aspect (`mml_fReliefAspect`), 0 for a draw with no relief map.
    relief: f32,
    metal: [f32; 4],
    cloth_sheen: [f32; 4],
    plant_wind: [f32; 4],
}

fn object_uniform(
    transform: Mat4,
    flags: [f32; 4],
    id: u32,
    surface: u32,
    water: WaterParams,
    maps: DrawMaps,
) -> ObjectUniform {
    ObjectUniform {
        model: transform.to_cols_array_2d(),
        normal: normal_matrix(transform).to_cols_array_2d(),
        flags,
        ids: [
            id,
            surface,
            u32::from(maps.normal),
            u32::from(maps.specular) | u32::from(maps.emissive) << 1 | maps.skin << 2,
        ],
        water,
        tflags: [
            f32::from(u8::from(maps.terrain.is_some())),
            maps.light_tag as f32,
            f32::from(u8::from(maps.character)),
            maps.relief,
        ],
        terrain: maps.terrain.unwrap_or_default(),
        eye: maps.eye,
        falloff: maps.falloff,
        probe: [
            maps.probe as f32,
            maps.reflection[0],
            maps.reflection[1],
            f32::from(u8::from(maps.no_receive_shadow)),
        ],
        lights: maps.lights,
        probe_blend: maps.probe_blend,
        probe_blended_sh: maps.probe_blended_sh,
        metal: maps.metal,
        cloth_sheen: maps.cloth_sheen,
        plant_wind: maps.plant_wind,
        remote: maps.remote.map_or([[0.0; 4]; 2], |r| {
            [
                r.tint,
                [r.alpha, r.falloff, f32::from(u8::from(r.invert)), if r.gore { 2.0 } else { 1.0 }],
            ]
        }),
    }
}

/// The centre of the bounding box of `vertices`, in the same space as the positions.
fn centre_of(vertices: &[Vertex]) -> glam::Vec3 {
    let mut bounds = crate::scene::Aabb::EMPTY;
    for v in vertices {
        bounds.include(glam::Vec3::from(v.position));
    }
    if bounds.min.x > bounds.max.x {
        return glam::Vec3::ZERO;
    }
    bounds.center()
}

/// A render pipeline's label, layout, entry points and colour target format.
pub(crate) struct Pipeline<'a> {
    pub label: &'a str,
    pub layout: &'a wgpu::PipelineLayout,
    pub vertex: &'a str,
    pub fragment: &'a str,
    pub format: wgpu::TextureFormat,
    /// The sample count of the targets (1, or 4 for the multisampled main pass).
    pub samples: u32,
}

/// A pipeline of the viewer's shader: depth-tested, back faces culled, one colour target. The
/// static and skinned pipelines differ in their layout and vertex stage only.
pub(crate) fn make_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    pipeline: Pipeline<'_>,
    buffers: &[wgpu::VertexBufferLayout<'_>],
) -> wgpu::RenderPipeline {
    make_pipeline_with(device, shader, pipeline, buffers, None, true)
}

/// [`make_pipeline`] with a blend state, and whether the draws write depth.
pub(crate) fn make_pipeline_with(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    pipeline: Pipeline<'_>,
    buffers: &[wgpu::VertexBufferLayout<'_>],
    blend: Option<wgpu::BlendState>,
    depth_write: bool,
) -> wgpu::RenderPipeline {
    make_pipeline_full(
        device,
        shader,
        pipeline,
        buffers,
        blend,
        depth_write,
        Some(wgpu::Face::Back),
    )
}

/// [`make_pipeline_with`] with the face that is culled (`None` draws both sides).
pub(crate) fn make_pipeline_full(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    pipeline: Pipeline<'_>,
    buffers: &[wgpu::VertexBufferLayout<'_>],
    blend: Option<wgpu::BlendState>,
    depth_write: bool,
    cull_mode: Option<wgpu::Face>,
) -> wgpu::RenderPipeline {
    make_pipeline_constants(
        device,
        shader,
        pipeline,
        buffers,
        blend,
        depth_write,
        cull_mode,
        &[],
    )
}

/// [`make_pipeline_full`] with the fragment stage's override constants (`ALPHA_TEST` of `shader.wgsl`).
#[allow(clippy::too_many_arguments)]
fn make_pipeline_constants(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    pipeline: Pipeline<'_>,
    buffers: &[wgpu::VertexBufferLayout<'_>],
    blend: Option<wgpu::BlendState>,
    depth_write: bool,
    cull_mode: Option<wgpu::Face>,
    constants: &[(&str, f64)],
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(pipeline.label),
        layout: Some(pipeline.layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(pipeline.vertex),
            compilation_options: Default::default(),
            buffers,
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: depth_write,
            depth_compare: if pipeline.label == "hair core" || pipeline.fragment == "fs_mirror" {
                wgpu::CompareFunction::Equal
            } else if pipeline.vertex == "vs_sky" || pipeline.label.starts_with("viewer eyelash") {
                wgpu::CompareFunction::LessEqual
            } else {
                wgpu::CompareFunction::Less
            },
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: pipeline.samples,
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(pipeline.fragment),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants,
                ..Default::default()
            },
            targets: &[Some(wgpu::ColorTargetState {
                format: pipeline.format,
                blend,
                write_mask: if pipeline.label == "hair depth" {
                    wgpu::ColorWrites::empty()
                } else {
                    wgpu::ColorWrites::ALL
                },
            })],
        }),
        multiview: None,
        cache: None,
    })
}

/// Every point light of the frame's list (see [`DrawState::lights`]).
pub(crate) const ALL_LIGHTS: [u32; 4] = [u32::MAX; 4];

/// The object tag a terrain piece is lit as. The engine's owner rule (`FUN_0053d210`) lights a draw whose
/// id (vcall `+0x6c` of its object, `FUN_0086b4d0`: the node's `+0x168`, the owner's id that `SetOwner`
/// stores) is -1, or equals the light's owner id, or is in the owner's list; an effect's light is owned by
/// the creature it is on. The original lights no ground with the hero's flame (Slot_1, `pass315` and
/// `pass324` crops), so the terrain draw is one with an owner of its own: a tag no creature has.
pub(crate) const TERRAIN_OWNER: u32 = 0x00FF_FFFF;

/// The point lights the engine gives one object that is not a character: a mask over `points`. The
/// object is a sphere of `radius` at `centre`. Of the lights that reach it (distance below the sum of
/// the radii, `FUN_0053d280`) and that apply to it (not the character rig; an owned light only for the
/// owner's tag, or any tag for an object of no tag), the three static ones and the one non-static one
/// with the larger priority byte and then the larger `light radius + object radius - distance`
/// (`FUN_00461eb0`, `FUN_00463e40`, the counts of `FUN_0046a4e0`).
#[cfg(test)]
pub(crate) fn select_lights(
    points: &[PointLightSource],
    centre: Vec3,
    radius: f32,
    tag: u32,
) -> u32 {
    select_lights_n(points, centre, radius, tag, 3)
}

/// [`select_lights`] with `statics` static lights kept: a terrain piece (`Terrain2.vsh`) has one static
/// light slot, the first of the ranking (the one that reaches the piece furthest), not the strongest
/// at each vertex.
#[cfg(test)]
pub(crate) fn select_lights_n(
    points: &[PointLightSource],
    centre: Vec3,
    radius: f32,
    tag: u32,
    statics: usize,
) -> u32 {
    select_lights_for(points, centre, radius, tag, statics, false)
}

/// [`select_lights_n`] over the lights of one category: the character rig's (domain 1) for a
/// character, every other light for anything else (`FUN_004654e0`).
#[cfg(test)]
pub(crate) fn select_lights_for(
    points: &[PointLightSource],
    centre: Vec3,
    radius: f32,
    tag: u32,
    statics: usize,
    character: bool,
) -> u32 {
    pick_lights(points, centre, radius, tag, statics, character)
        .into_iter()
        .flatten()
        .fold(0, |mask, i| mask | 1 << i)
}

/// The lights one object takes, as indices into `points` (any number of them): the `statics`
/// static ones and the one non-static one that rank first (see [`select_lights`]), ties to the
/// earlier light.
#[cfg(test)]
pub(crate) fn pick_lights(
    points: &[PointLightSource],
    centre: Vec3,
    radius: f32,
    tag: u32,
    statics: usize,
    character: bool,
) -> [Option<usize>; 4] {
    let mut best = [None; 4];
    let query = LightQuery { centre, radius, tag, statics, character };
    rank_lights(points.iter().enumerate(), query, &mut best);
    best.map(|b| b.map(|(_, _, i)| i))
}

#[derive(Clone, Copy, PartialEq)]
struct LightQuery {
    centre: Vec3,
    radius: f32,
    tag: u32,
    statics: usize,
    character: bool,
}

// Best first: (priority, reach - distance, index). Slot 0 is the non-static light.
type LightRanks = [Option<(u8, f32, usize)>; 4];

#[derive(Default)]
struct PlacedLightPicks {
    lights: Vec<PointLightSource>,
    draws: Vec<Option<(LightQuery, LightRanks)>>,
}

fn light_rank_key(light: &PointLightSource) -> PointLightSource {
    PointLightSource { color: Vec3::ZERO, ..*light }
}

impl PlacedLightPicks {
    fn update(&mut self, placed: &[PointLightSource], draws: usize) {
        if !self.lights.iter().copied().eq(placed.iter().map(light_rank_key)) {
            self.lights.clear();
            self.lights.extend(placed.iter().map(light_rank_key));
            self.draws.fill(None);
        }
        self.draws.resize(draws, None);
    }

    fn pick(
        &mut self,
        draw: usize,
        query: LightQuery,
        all: &[PointLightSource],
        placed_count: usize,
    ) -> [Option<usize>; 4] {
        let mut best = match self.draws[draw] {
            Some((previous, best)) if previous == query => best,
            _ => {
                let mut best = [None; 4];
                rank_lights(all[..placed_count].iter().enumerate(), query, &mut best);
                self.draws[draw] = Some((query, best));
                best
            }
        };
        rank_lights(all.iter().enumerate().skip(placed_count), query, &mut best);
        best.map(|b| b.map(|(_, _, i)| i))
    }
}

fn rank_lights<'a>(
    points: impl Iterator<Item = (usize, &'a PointLightSource)>,
    query: LightQuery,
    best: &mut LightRanks,
) {
    let LightQuery { centre, radius, tag, statics, character } = query;
    for (i, light) in points {
        if light.characters_only != character
            || (light.owner != 0 && tag != 0 && light.owner != tag)
        {
            continue;
        }
        let reach = light.radius + radius;
        let d2 = (light.position - centre).length_squared();
        if d2 > reach * reach {
            continue;
        }
        let entry = (light.priority, reach - d2.sqrt(), i);
        let beats = |old: &Option<(u8, f32, usize)>| {
            old.is_none_or(|o| entry.0 > o.0 || (entry.0 == o.0 && entry.1 > o.1))
        };
        let slots = if light.is_static {
            &mut best[1..=statics.min(3)]
        } else {
            &mut best[..1]
        };
        if let Some(at) = slots.iter().position(beats) {
            slots[at..].rotate_right(1);
            slots[at] = Some(entry);
        }
    }
}

/// The frame's lights for the shader, as indices into `all`: every light when they fit, else the
/// `MAX_POINT_LIGHTS` that the draws picked (`picked`, [`pick_lights`]) and then the character
/// rig's, each nearest to `eye` first. A draw of no bounds takes them all.
pub(crate) fn frame_lights(all: &[PointLightSource], picked: &[bool], eye: Vec3) -> Vec<usize> {
    let mut order: Vec<usize> = (0..all.len()).collect();
    if all.len() > MAX_POINT_LIGHTS {
        order.sort_by(|&a, &b| {
            picked[b].cmp(&picked[a]).then(
                all[b].characters_only.cmp(&all[a].characters_only).then(
                    (all[a].position - eye)
                        .length_squared()
                        .total_cmp(&(all[b].position - eye).length_squared()),
                ),
            )
        });
        order.truncate(MAX_POINT_LIGHTS);
    }
    order
}

/// Matrices in the column-major layout that `mat4x4<f32>` reads from a buffer.
fn palette_columns(matrices: &[Mat4]) -> Vec<[[f32; 4]; 4]> {
    matrices.iter().map(Mat4::to_cols_array_2d).collect()
}

/// The matrix that transforms normals: the inverse transpose of the model's upper 3x3.
/// Falls back to identity for a degenerate transform.
fn normal_matrix(model: Mat4) -> Mat4 {
    let m3 = Mat3::from_mat4(model);
    if m3.determinant().abs() < 1e-12 {
        return Mat4::IDENTITY;
    }
    Mat4::from_mat3(m3.inverse().transpose())
}

#[cfg(test)]
mod tests {
    #[test]
    fn shadow_pose_regions_keep_off_camera_casters_near_visible_lights() {
        let camera = crate::camera::Frustum::new(glam::Mat4::IDENTITY);
        let regions = super::ShadowPoseRegions {
            sun: Vec::new(),
            indirect: Vec::new(),
            camera,
            lights: vec![(glam::Vec3::new(3.0, 0.0, 0.5), 2.5)],
            all: false,
        };
        let off_camera = glam::Vec3::new(2.2, 0.0, 0.5);
        assert!(!regions.camera.intersects_sphere(off_camera, 0.1));
        assert!(regions.intersects(off_camera, 0.1));
        assert!(!regions.intersects(glam::Vec3::new(20.0, 0.0, 0.5), 0.1));
    }
    #[test]
    fn terrain_lod_has_hysteresis() {
        assert!(!super::terrain_low_at_distance(false, 100.0));
        assert!(super::terrain_low_at_distance(false, 101.0));
        assert!(super::terrain_low_at_distance(true, 90.0));
        assert!(!super::terrain_low_at_distance(true, 80.0));
    }
    /// Pass 796: the filtering options choose the sampler's anisotropy and mip filter.
    #[test]
    fn the_filtering_options_choose_the_sampler() {
        super::set_texture_filtering(0, false);
        assert_eq!(super::texture_filtering(), (1, wgpu::FilterMode::Nearest));
        super::set_texture_filtering(0, true);
        assert_eq!(super::texture_filtering(), (1, wgpu::FilterMode::Linear));
        super::set_texture_filtering(8, false);
        assert_eq!(super::texture_filtering(), (8, wgpu::FilterMode::Linear));
        super::set_texture_filtering(64, false);
        assert_eq!(super::texture_filtering().0, 16);
        super::set_texture_filtering(16, true);
    }

    use super::*;
    use crate::camera::Camera;
    use crate::scene::{Draw, Lighting, Texture, Vertex, WHITE_TEXTURE};
    use glam::{Mat4, Vec3, Vec4};

    #[test]
    fn terrain_pair_selects_one_draw_as_the_camera_moves() {
        let gpu = match headless() {
            Ok(gpu) => gpu,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        scene.draws.push(scene.draws[0].clone());
        scene.terrain_lod.push((
            0..1,
            1..2,
            Aabb {
                min: Vec3::splat(-1.0),
                max: Vec3::splat(1.0),
            },
        ));
        let uploaded = renderer.upload(&gpu, &scene);
        let at = |distance| Camera::orbit(Vec3::ZERO, 0.0, 0.0, distance, 1.0).view_proj(1.0);
        uploaded.update_terrain_lod(&at(3.0));
        assert!(uploaded.draws[0].lod_visible());
        assert!(!uploaded.draws[1].lod_visible());
        uploaded.update_terrain_lod(&at(120.0));
        assert!(!uploaded.draws[0].lod_visible());
        assert!(uploaded.draws[1].lod_visible());
        uploaded.update_terrain_lod(&at(90.0));
        assert!(uploaded.draws[1].lod_visible());
        uploaded.update_terrain_lod(&at(3.0));
        assert!(uploaded.draws[0].lod_visible());
        assert!(!uploaded.draws[1].lod_visible());
    }

    const BACKGROUND: [u8; 4] = [23, 26, 31, 255];

    /// The same fallback layout as the loader: magenta, then white.
    fn fallback_textures() -> Vec<Texture> {
        let texel = |name: &str, rgba: [u8; 4]| Texture {
            name: name.into(),
            width: 1,
            height: 1,
            rgba: rgba.to_vec(),
            compressed: None,
        };
        vec![
            texel("missing", [255, 0, 255, 255]),
            texel("white", [255, 255, 255, 255]),
        ]
    }

    /// A triangle in the plane x = 0, seen from the camera at -X looking along +X.
    /// Its screen-space winding is counter-clockwise when `front` is true, clockwise otherwise.
    fn triangle_scene(front: bool) -> Scene {
        let p = |y: f32, z: f32| Vertex {
            position: [0.0, y, z],
            tangent: [0.0; 4],
            ..Vertex::default()
        };
        // Screen right is -Y and screen up is +Z for this camera.
        let vertices = vec![p(1.0, -1.0), p(-1.0, -1.0), p(0.0, 1.0)];
        let indices = if front { vec![0, 1, 2] } else { vec![0, 2, 1] };
        let draw = Draw {
            transform: Mat4::IDENTITY,
            vertices,
            indices,
            diffuse: WHITE_TEXTURE,
            lightmap: None,
            lit: false,
            material: "test".into(),
            influences: None,
            cutout: false,
            fade: false,
            keep_near: false,
            plant_wind: [0.0; 4],
            terrain: false,
            terrain_blend: None,
            surface: Surface::Opaque,
            water: WaterParams::default(),
            eye: [0.0; 4],
            falloff: crate::scene::DEFAULT_FALLOFF,
            reflection: crate::scene::DEFAULT_REFLECTION,
            cast_shadow: true,
            receive_shadow: true,
            normal: None,
            specular: None,
            relief: None,
            emissive: None,
        };
        Scene::new(fallback_textures(), vec![draw])
    }

    #[test]
    fn baked_pipelines_match_the_general_shader() {
        let Ok(gpu) = headless() else { return };
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        for terrain in [false, true] {
            let mut scene = triangle_scene(true);
            scene.lighting.ambient = Vec3::splat(0.2);
            let draw = &mut scene.draws[0];
            draw.lightmap = Some(WHITE_TEXTURE);
            draw.terrain = terrain;
            if terrain {
                draw.terrain_blend = Some(crate::scene::TerrainBlend {
                    mask_v: 0,
                    mask_a: WHITE_TEXTURE,
                    mask_a2: WHITE_TEXTURE,
                    params: [[1.0; 4]; 10],
                });
            }
            for v in &mut draw.vertices {
                v.normal = [-1.0, 0.0, 0.0];
            }
            let uploaded = renderer.upload(&gpu, &scene);
            let capture = |r: &Renderer| {
                r.render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                    .unwrap()
            };
            let specialized = capture(&renderer);
            assert_ne!(specialized.get_pixel(32, 32).0, BACKGROUND);
            let set = &renderer.single;
            let target = if terrain { &set.terrain } else { &set.room };
            assert!(std::ptr::eq(pipeline_for(set, &uploaded.draws[0]), target));
            if terrain {
                renderer.single.terrain = set.opaque.clone();
            } else {
                renderer.single.room = set.opaque.clone();
            }
            assert_eq!(specialized, capture(&renderer));
        }
    }

    #[test]
    fn only_referenced_and_byte_identical_images_share_storage() {
        let mut scene = triangle_scene(true);
        let texture = Texture {
            name: "base".into(),
            width: 8,
            height: 8,
            rgba: vec![127; 256],
            compressed: None,
        };
        scene.textures.extend(vec![texture; 5]);
        scene.textures[3].name = "alias".into();
        scene.draws[0].lightmap = Some(2);
        scene.draws[0].normal = Some(3);
        scene.fade_masks = Some([4, 5]);
        assert_eq!(
            texture_sources(&scene),
            [None, Some(1), Some(2), Some(2), Some(2), Some(2), None]
        );
        scene.texture_mips.insert(3, vec![vec![10; 64]]);
        scene.texture_mips.insert(4, vec![vec![11; 64]]);
        scene.texture_mips.insert(5, vec![vec![10; 64]]);
        assert_eq!(
            &texture_sources(&scene)[2..],
            &[Some(2), Some(3), Some(4), Some(3), None]
        );
        scene.water_depth.insert(0, 6);
        assert_eq!(texture_sources(&scene)[6], Some(2));
        scene.textures[6].rgba[99] += 1;
        assert_eq!(texture_sources(&scene)[6], Some(6));
    }

    #[test]
    fn compressed_aliases_must_match_every_block_and_level() {
        let file = render::dds_encode::encode_dxt1(8, 8, &[64; 256]);
        let mut texture = crate::assets::decode_dds_bytes("test", &file).unwrap();
        texture.compressed.as_mut().unwrap().mips.push(vec![0; 8]);
        let mut scene = Scene::new(vec![texture; 2], Vec::new());
        assert_eq!(texture_sources(&scene), [Some(0), Some(0)]);
        scene.textures[1].compressed.as_mut().unwrap().mips[1][0] = 1;
        assert_eq!(texture_sources(&scene), [Some(0), Some(1)]);
    }

    #[test]
    fn authored_material_relief_renders_without_mesh_tangents() {
        let Ok(gpu) = headless() else { return };
        let mut scene = triangle_scene(true);
        let draw = &mut scene.draws[0];
        for (vertex, uv) in draw
            .vertices
            .iter_mut()
            .zip([[0.0, 1.0], [1.0, 1.0], [0.5, 0.0]])
        {
            vertex.uv0 = uv;
            vertex.normal = [-1.0, 0.0, 0.0];
        }
        let map = scene.textures.len();
        scene.textures.push(Texture {
            name: "steps".into(),
            width: 8,
            height: 8,
            rgba: [0, 0, 0, 255]
                .repeat(4)
                .into_iter()
                .chain([255, 255, 255, 255].repeat(4))
                .collect::<Vec<_>>()
                .repeat(8),
            compressed: None,
        });
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 20.0, 0.0, 3.0, 1.0);
        let capture = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 96, 96)
                .unwrap()
        };
        let baseline = capture(&scene);
        let draw = &mut scene.draws[0];
        draw.relief = Some((map, 1.0));
        draw.water[6] = [0.0, 0.0, 1.0, 1.0]; // The inactive row from the asset loader.
        assert_eq!(baseline, capture(&scene));
        let draw = &mut scene.draws[0];
        draw.water[6] = [0.0, 1.0, -1.0, 0.0];
        draw.water[7] = [0.0, 0.0, 1.0, 1.0];
        let relieved = capture(&scene);
        assert_eq!(baseline.get_pixel(0, 0), relieved.get_pixel(0, 0));
        let darker = baseline
            .pixels()
            .zip(relieved.pixels())
            .filter(|(a, b)| a[0].saturating_sub(b[0]) > 4)
            .count();
        assert!(darker > 100, "only {darker} pixels with recess shading");
    }

    #[test]
    fn cloth_sheen_respects_authored_skin_and_occludes_direct_sun() {
        let Ok(gpu) = headless() else { return };
        let mut scene = triangle_scene(true);
        let texel = |rgba: [u8; 4]| Texture {
            name: "test-fabric".into(),
            width: 1,
            height: 1,
            rgba: rgba.to_vec(),
            compressed: None,
        };
        let diffuse = scene.textures.len();
        scene.textures.extend([
            texel([100, 100, 100, 255]),
            texel([0, 0, 0, 255]),
            texel([0, 0, 0, 0]),
        ]);
        let quad = |centre: Vec3, extent: f32| {
            [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]]
                .into_iter()
                .map(|[x, y]| Vertex {
                    position: [centre.x + extent * x, centre.y + extent * y, centre.z],
                    normal: [0.0, 0.0, 1.0],
                    ..Vertex::default()
                })
                .collect::<Vec<_>>()
        };
        let draw = &mut scene.draws[0];
        draw.vertices = quad(Vec3::ZERO, 4.0);
        draw.indices = vec![0, 1, 2, 0, 2, 3];
        draw.diffuse = diffuse;
        draw.lightmap = Some(diffuse + 1);
        draw.cast_shadow = false;
        // The new lobe must be shadowed even if the retail receiver is exempt.
        draw.receive_shadow = false;
        let sun = Vec3::new(-0.8, 0.0, 0.6);
        let mut blocker = draw.clone();
        blocker.material = "blocker".into();
        blocker.vertices = quad(sun / sun.z, 0.8);
        blocker.cast_shadow = false;
        scene.draws.push(blocker);
        scene.bounds = crate::scene::bounds_of(scene.draws.iter());
        scene.lighting = Lighting {
            sun_to: sun,
            sun_color: Vec3::ONE,
            ..Lighting::default()
        };
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 12.0, 5.0, 4.0);
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let capture = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };

        let plain = capture(&scene);
        let fabric = crate::cloth::Textile::Brocade.sheen(Some(diffuse + 2)).unwrap();
        scene.cloth_sheen.insert("test".into(), fabric);
        let direct_sheen = capture(&scene);
        assert!(
            direct_sheen[0] > plain[0],
            "visible sun must produce sheen: {direct_sheen:?} vs {plain:?}"
        );

        scene.textures[diffuse + 2].rgba[3] = 255;
        assert_eq!(
            plain, capture(&scene),
            "skin pixels should keep their original response"
        );

        scene.textures[diffuse + 2].rgba[3] = 0;
        scene.draws[1].cast_shadow = true;
        assert_eq!(
            plain, capture(&scene),
            "an unlit region should receive no direct sheen"
        );
    }

    #[test]
    fn wetness_darkens_exposed_ground_and_leaves_roofed_ground_unchanged() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        let draw = &mut scene.draws[0];
        draw.transform = Mat4::from_rotation_y(std::f32::consts::FRAC_PI_2);
        draw.lightmap = Some(WHITE_TEXTURE);
        for vertex in &mut draw.vertices {
            vertex.normal = [-1.0, 0.0, 0.0];
        }
        scene.lighting.sun_color = Vec3::ZERO;
        crate::wetness::prepare(&mut scene, Some(([-2.0, -2.0], [2.0, 2.0])));
        let camera = Camera::orbit(Vec3::ZERO, 20.0, 60.0, 2.5, 1.0);
        let capture = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer.render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 96, 96).unwrap()
        };
        let dry = capture(&scene);
        scene.ambient_rain = 1.0;
        let rained = capture(&scene);
        let darker = dry.pixels().zip(rained.pixels())
            .filter(|(a, b)| a[0].saturating_sub(b[0]) > 8)
            .count();
        assert!(darker > 100, "only {darker} wet pixels");
        let roof = std::sync::Arc::get_mut(scene.wet_roof.as_mut().unwrap()).unwrap();
        roof.cells.fill([2.0, 0.0, 0.0, 1.0]);
        assert_eq!(capture(&scene), dry, "the entire floor is now sheltered");
    }

    #[test]
    #[ignore = "run alone with a GPU, changes process-wide renderer options"]
    fn quality_stack_softens_particles_and_preserves_portrait_alpha() {
        use crate::particles::{ParticleBatch, ParticleVertex};
        let gpu = headless().expect("GPU required");
        crate::features::configure(false, |_| true);
        let camera = Camera::orbit(Vec3::ZERO, 0., 0., 3., 1.);
        let mut scene = triangle_scene(true);
        let projection = camera.view_proj(1.);
        for samples in [1, 4] {
            let renderer = Renderer::new_msaa(&gpu, OFFSCREEN_FORMAT, samples);
            assert_eq!(renderer.scene_format, wgpu::TextureFormat::Rgba16Float);
            scene.lighting.bloom = None;
            let clear = renderer.upload(&gpu, &scene);
            let portrait = renderer
                .render_offscreen_cleared(
                    &gpu,
                    &clear,
                    projection,
                    64,
                    64,
                    wgpu::Color::TRANSPARENT,
                    &mut |_| {},
                )
                .unwrap();
            assert_eq!(portrait.get_pixel(0, 0)[3], 0);
            scene.lighting.bloom = Some(crate::bloom::BloomParams::default());
            let uploaded = renderer.upload(&gpu, &scene);
            let texture = renderer.effect_texture(
                &gpu,
                &Texture {
                    name: "particle".into(),
                    width: 2,
                    height: 2,
                    rgba: vec![255; 16],
                    compressed: None,
                },
            );
            let sample = |x| {
                let mut layer = Layers::default();
                layer.batches.push(ParticleBatch {
                    texture,
                    vertices: scene.draws[0]
                        .vertices
                        .iter()
                        .map(|v| ParticleVertex {
                            position: [x, v.position[1], v.position[2]],
                            uv: v.uv0,
                            color: [1., 0., 0., 1.],
                        })
                        .collect(),
                    ..Default::default()
                });
                renderer.set_layers(layer);
                let img = renderer
                    .render_main_offscreen_with(&gpu, &uploaded, projection, 127, 127, &mut |_| {})
                    .unwrap();
                img.get_pixel(63, 63)[1]
            };
            let far = sample(-0.24);
            let close = sample(-0.008);
            assert!(
                close > far.saturating_add(45),
                "MSAA {samples}, green {close} vs {far}"
            );
        }
        crate::features::configure(false, |_| false);
    }

    #[test]
    fn close_surfaces_keep_depth_order_far_from_world_origin() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let center = Vec3::new(261.6, 238.7, 2.7);
        let mut scene = triangle_scene(true);
        // Two layers a quarter millimetre apart. At dialogue distances the
        // projected separation is easily resolvable by the depth buffer.
        scene.draws[0].transform = Mat4::from_translation(center);
        let mut behind = scene.draws[0].clone();
        behind.transform = Mat4::from_translation(center + Vec3::X * 0.00025);
        behind.diffuse = scene.textures.len();
        let mut black = scene.textures[WHITE_TEXTURE].clone();
        black.rgba = vec![0, 0, 0, 255];
        scene.textures.push(black);
        scene.draws.push(behind);
        let uploaded = renderer.upload(&gpu, &scene);
        for yaw in [8.0, 9.0, 22.0, 37.0, 46.0] {
            let mut camera = Camera::orbit(center, yaw, 8.0, 1.37, 1.0);
            camera.far = 250.0;
            camera.fov_y = 0.35;
            let frame = renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap();
            for y in 16..48 {
                for x in 16..48 {
                    assert!(
                        frame.get_pixel(x, y)[0] > 128,
                        "depth inversion at {x},{y} yaw {yaw}"
                    );
                }
            }
        }
    }

    #[test]
    fn contact_occlusion_uses_visible_geometry_with_and_without_msaa() {
        let Ok(gpu) = headless() else { return };
        let mut scene = triangle_scene(true);
        let mut raised = scene.draws[0].clone();
        for vertex in &mut raised.vertices {
            vertex.position[0] = -0.12;
            vertex.position[1] *= 0.3;
            vertex.position[2] *= 0.3;
        }
        scene.draws.push(raised);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        for samples in [1, 4] {
            let mut renderer = Renderer::new_msaa(&gpu, OFFSCREEN_FORMAT, samples);
            renderer.contact = None;
            let uploaded = renderer.upload(&gpu, &scene);
            let capture = |renderer: &Renderer, uploaded: &GpuScene| {
                renderer
                    .render_main_offscreen_with(
                        &gpu,
                        uploaded,
                        camera.view_proj(1.0),
                        128,
                        128,
                        &mut |_| {},
                    )
                    .unwrap()
            };
            let before = capture(&renderer, &uploaded);
            let mut enabled = Renderer::new_msaa(&gpu, OFFSCREEN_FORMAT, samples);
            enabled.contact = Some(crate::contact::Contact::new(&gpu, OFFSCREEN_FORMAT));
            let enabled_scene = enabled.upload(&gpu, &scene);
            let after = capture(&enabled, &enabled_scene);
            let darker = before
                .pixels()
                .zip(after.pixels())
                .filter(|(a, b)| u16::from(b[0]) + 2 < u16::from(a[0]))
                .count();
            assert!(
                darker > 5,
                "{samples} samples: only {darker} darkened pixels"
            );
            assert_eq!(before.get_pixel(0, 0), after.get_pixel(0, 0));
        }
    }

    #[test]
    fn refraction_displaces_scene_colour_and_respects_depth() {
        use crate::particles::{DistortionParams, ParticleBatch, ParticleBlend, ParticleVertex};
        let Ok(gpu) = headless() else { return };
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        for samples in [1, 4] {
            let renderer = Renderer::new_msaa(&gpu, OFFSCREEN_FORMAT, samples);
            let tex = Texture {
                name: "warp right".into(),
                width: 1,
                height: 1,
                rgba: vec![255, 128, 0, 255],
                compressed: None,
            };
            let texture = renderer.effect_texture(&gpu, &tex);
            let capture = |scene| {
                renderer
                    .render_main_offscreen_with(
                        &gpu,
                        scene,
                        camera.view_proj(1.0),
                        64,
                        64,
                        &mut |_| {},
                    )
                    .unwrap()
            };
            let mask = |x: f32, extent: f32| {
                let vertices = [[0., 0.], [1., 0.], [1., 1.], [0., 0.], [1., 1.], [0., 1.]]
                    .map(|uv| ParticleVertex {
                        position: [x, (0.5 - uv[0]) * extent, (0.5 - uv[1]) * extent],
                        uv,
                        color: [1.; 4],
                    })
                    .to_vec();
                renderer.set_layers(Layers {
                    batches: vec![ParticleBatch {
                        texture,
                        blend: ParticleBlend::Distortion(DistortionParams {
                            magnitude: 10.,
                            fade_distance: 100.,
                            fade_multiplier: 1.,
                        }),
                        vertices,
                    }],
                    ..Default::default()
                });
            };
            let scene = renderer.upload(&gpu, &triangle_scene(true));
            let baseline = capture(&scene);
            mask(-4.0, 1.0);
            assert_eq!(baseline, capture(&scene));
            assert!(renderer.refraction.borrow().is_none());
            // A small quad behind the centre of the opaque triangle.
            mask(0.25, 0.35);
            assert_eq!(baseline, capture(&scene));
            // A foreground quad crossing the edges of the white triangle.
            mask(-0.15, 1.7);
            let refracted = capture(&scene);
            assert!(
                baseline
                    .pixels()
                    .zip(refracted.pixels())
                    .filter(|(a, b)| a != b)
                    .count()
                    > 8
            );
            assert_eq!(baseline.get_pixel(0, 0), refracted.get_pixel(0, 0));
            let blank = renderer.upload(&gpu, &Scene::new(Vec::new(), Vec::new()));
            let flat = capture(&blank);
            renderer.set_layers(Layers::default());
            assert_eq!(flat, capture(&blank));
        }
    }

    fn render(scene: &Scene) -> Option<image::RgbaImage> {
        let gpu = match headless() {
            Ok(gpu) => gpu,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return None;
            }
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let uploaded = renderer.upload(&gpu, scene);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        Some(
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .expect("render"),
        )
    }

    #[test]
    fn indoor_exposure_preserves_daylight_and_bounds_the_lift_in_dim_rooms() {
        let mut light = Lighting::default();
        assert_eq!(indoor_display_gain(&light), 1.0);
        light.probe = Some(
            [Mat4::from_cols(
                glam::Vec4::ZERO,
                glam::Vec4::ZERO,
                glam::Vec4::ZERO,
                glam::Vec4::W * 0.09,
            ); 3],
        );
        assert!((indoor_display_gain(&light) - 1.15).abs() < 1e-5);
        light.sun_color = Vec3::ONE;
        assert_eq!(indoor_display_gain(&light), 1.0);
    }

    #[test]
    fn baked_detail_responds_to_light_direction_and_preserves_uniform_light() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        scene.lighting.sun_color = Vec3::ZERO;
        scene.lighting.ambient = Vec3::ZERO;
        let texture = |pixels: Vec<u8>| Texture {
            name: "detail".into(),
            width: (pixels.len() / 4) as u32,
            height: 1,
            rgba: pixels,
            compressed: None,
        };
        scene
            .textures
            .push(texture(vec![50, 50, 50, 0, 180, 180, 180, 0]));
        scene.textures.push(texture(vec![0, 128, 0, 230]));
        scene.draws[0].lightmap = Some(2);
        scene.draws[0].normal = Some(3);
        for v in &mut scene.draws[0].vertices {
            v.normal = [-1.0, 0.0, 0.0];
            v.tangent = [0.0, -1.0, 0.0, 1.0];
            v.uv1 = [0.5 - 0.25 * v.position[1], 0.5];
        }
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let response = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            let pixel = |enabled| {
                renderer.set_directional_lightmaps(enabled);
                renderer
                    .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                    .unwrap()
                    .get_pixel(32, 32)[0] as i16
            };
            pixel(true) - pixel(false)
        };
        assert!(response(&scene) > 0);
        scene.textures[2].rgba.rotate_left(4);
        assert!(response(&scene) < 0);
        scene.textures[2].rgba = vec![128; 8];
        assert_eq!(response(&scene), 0);
    }

    #[test]
    fn cinematic_catchlight_is_limited_to_lit_eyes_in_close_views() {
        let Ok(gpu) = headless() else {
            return;
        };
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        scene.textures[WHITE_TEXTURE].rgba = vec![80, 80, 80, 255];
        scene.draws[0].lit = true;
        scene.draws[0].eye = [500.0, 0.0, 1.0, 0.0];
        for vertex in &mut scene.draws[0].vertices {
            vertex.normal = [-1.0, 0.0, 0.0];
        }
        scene.lighting.sun_to = -Vec3::X;
        scene.lighting.sun_color = Vec3::splat(0.5);
        scene.lighting.char_sun_color = Vec3::splat(0.5);
        let sample = |renderer: &Renderer, scene: &Scene, distance| {
            let uploaded = renderer.upload(&gpu, scene);
            let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, distance, 1.0);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .expect("render")
                .get_pixel(32, 32)
                .0
        };
        renderer.eye_catchlight = false;
        renderer.set_cinematic_lighting(true);
        let off = sample(&renderer, &scene, 1.0);
        renderer.eye_catchlight = true;
        let on = sample(&renderer, &scene, 1.0);
        assert!(on[0] > off[0], "eye gets a catchlight: {off:?} -> {on:?}");
        renderer.set_cinematic_lighting(false);
        assert_eq!(sample(&renderer, &scene, 1.0), off);
        renderer.set_cinematic_lighting(true);
        scene.draws[0].eye = [0.0; 4];
        let non_eye = sample(&renderer, &scene, 1.0);
        renderer.eye_catchlight = false;
        assert_eq!(sample(&renderer, &scene, 1.0), non_eye);
        renderer.eye_catchlight = true;
        scene.draws[0].eye = [500.0, 0.0, 1.0, 0.0];
        scene.lighting.char_sun_color = Vec3::ZERO;
        let no_light = sample(&renderer, &scene, 1.0);
        renderer.eye_catchlight = false;
        assert_eq!(sample(&renderer, &scene, 1.0), no_light);
        scene.lighting.char_sun_color = Vec3::splat(0.5);
        let far = sample(&renderer, &scene, 3.1);
        renderer.eye_catchlight = true;
        assert_eq!(sample(&renderer, &scene, 3.1), far);
    }

    /// A clear texel cuts an alpha-tested draw out (its pipeline keeps the test) and not a solid one
    /// (whose fragment stage has none: `ALPHA_TEST` is false in the opaque pipelines).
    #[test]
    fn only_the_alpha_tested_draws_cut_out_clear_texels() {
        let centre = |cutout: bool| {
            let mut scene = triangle_scene(true);
            scene.textures.push(Texture {
                name: "clear".into(),
                width: 1,
                height: 1,
                rgba: vec![255, 255, 255, 0],
                compressed: None,
            });
            scene.draws[0].diffuse = scene.textures.len() - 1;
            scene.draws[0].cutout = cutout;
            render(&scene).map(|img| img.get_pixel(32, 32).0)
        };
        let (Some(solid), Some(cut)) = (centre(false), centre(true)) else {
            return;
        };
        assert_ne!(solid, BACKGROUND, "the solid draw is drawn");
        assert_eq!(cut, BACKGROUND, "the alpha-tested draw is cut out");
    }

    #[test]
    fn hair_draws_a_solid_core_and_blends_both_sides_of_the_fringe() {
        let sample = |alpha, front, opacity| {
            let mut scene = triangle_scene(front);
            scene.textures.push(Texture {
                name: "hair coverage".into(),
                width: 1,
                height: 1,
                rgba: vec![255, 255, 255, alpha],
                compressed: None,
            });
            scene.draws[0].diffuse = scene.textures.len() - 1;
            scene.draws[0].cutout = true;
            scene.draws[0].surface = Surface::Hair;
            scene.draws[0].water[7][3] = opacity;
            render(&scene).map(|img| img.get_pixel(32, 32).0)
        };
        let Some(front_partial) = sample(128, true, 1.0) else {
            return;
        };
        let solid = sample(255, true, 1.0).unwrap();
        assert_ne!(solid, BACKGROUND);
        assert_ne!(front_partial, BACKGROUND);
        assert_ne!(front_partial, solid);
        assert_ne!(sample(128, false, 1.0).unwrap(), BACKGROUND);
        assert_eq!(sample(0, true, 1.0).unwrap(), BACKGROUND);
        assert_eq!(sample(255, true, 0.0).unwrap(), BACKGROUND);
        let scaled = sample(255, true, 0.5).unwrap();
        assert!(scaled
            .iter()
            .zip(front_partial)
            .all(|(a, b)| a.abs_diff(b) <= 1));
    }

    #[test]
    #[ignore = "requires DAO_PATH"]
    fn installed_hair_authored_mips_against_generated_blue_coverage() {
        let root = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&root).unwrap();
        for name in ["uh_har_0d", "um_brd_0d", "uh_har_h01_0d"] {
            let texture = crate::assets::decode_texture(&rm, name).unwrap();
            let bytes = rm.get(name, crate::assets::DDS).unwrap();
            let image = render::dds::parse(&bytes).unwrap();
            let made = mip_levels(texture.width, texture.height, &texture.pixels());
            println!(
                "{name}: {}x{}, {} stored levels",
                texture.width, texture.height, image.mip_count
            );
            for level in 1..image.mip_count.min(6) {
                let (w, h, generated) = &made[level - 1];
                let authored = image.to_rgba8(level);
                let (mut absolute, mut different, mut max) = (0u64, 0usize, 0u8);
                for (a, b) in authored.chunks_exact(4).zip(generated.chunks_exact(4)) {
                    let d = a[2].abs_diff(b[2]);
                    absolute += u64::from(d);
                    different += usize::from(d >= 16);
                    max = max.max(d);
                }
                let n = authored.len() / 4;
                println!("  mip {level}: {w}x{h}, mean abs blue {:.2}/255, >=16 diff {different}/{n}, max {max}", absolute as f64/n as f64);
            }
        }
    }

    #[test]
    fn hair_uses_wrapped_static_lights_but_ignores_dynamic_for_diffuse_and_specular() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        scene.lighting.probe = Some([Mat4::ZERO; 3]);
        scene.draws[0].lit = true;
        scene.draws[0].water[0] = [1.0, 1.0, 4.0, 1.0];
        scene.draws[0].water[6] = [0.3, 0.3, 0.3, 1.0];
        scene.draws[0].water[7][3] = 1.0;
        scene.textures.push(Texture {
            name: "hair packed".into(),
            width: 1,
            height: 1,
            rgba: vec![128, 0, 255, 0],
            compressed: None,
        });
        scene.draws[0].diffuse = 2;
        scene.draws[0].specular = Some(2);
        scene.draws[0].cutout = true;
        for v in &mut scene.draws[0].vertices {
            v.normal = [-1.0, 0.0, 0.0];
            v.tangent = [0.0, 1.0, 0.0, 1.0];
        }
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let sample = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        let light = |position, is_static| PointLightSource {
            position,
            color: Vec3::new(0.8, 0.0, 0.0),
            radius: 10.0,
            characters_only: false,
            is_static,
            owner: 0,
            priority: 0,
        };
        for surface in [Surface::Hair, Surface::HairLod] {
            scene.draws[0].surface = surface;
            scene.draws[0].cutout = surface == Surface::Hair;
            scene.points.clear();
            let baseline = sample(&scene);
            scene.points = vec![light(Vec3::new(-1.0, 0.0, 0.0), false)];
            assert_eq!(
                sample(&scene),
                baseline,
                "dynamic diffuse ignored for {surface:?}"
            );
            scene.points[0].is_static = true;
            let facing = sample(&scene);
            assert!(
                facing[0] > baseline[0] + 20,
                "static diffuse for {surface:?}: {baseline:?} {facing:?}"
            );
            scene.points[0].position = Vec3::new(0.0, 1.0, 0.0);
            let tangent = sample(&scene);
            assert!(
                tangent[0] > baseline[0] + 2,
                "wrapped static light for {surface:?}: {baseline:?} {tangent:?}"
            );
        }
        scene.draws[0].surface = Surface::Hair;
        scene.draws[0].cutout = true;
        scene.draws[0].water[6] = [0.0; 4];
        scene.textures[2].rgba[3] = 255;
        scene.points.clear();
        let baseline = sample(&scene);
        scene.points = vec![light(Vec3::new(-1.0, 0.0, 0.0), false)];
        assert_eq!(sample(&scene), baseline, "dynamic specular is ignored");
        scene.points[0].is_static = true;
        let static_spec = sample(&scene);
        assert!(
            static_spec[0] > baseline[0] + 20,
            "static strand highlight: {baseline:?} {static_spec:?}"
        );
        scene.draws[0].surface = Surface::Opaque;
        scene.draws[0].cutout = false;
        scene.draws[0].specular = None;
        scene.draws[0].diffuse = WHITE_TEXTURE;
        scene.points[0].is_static = false;
        let opaque_lit = sample(&scene);
        scene.points.clear();
        let opaque_unlit = sample(&scene);
        assert!(
            opaque_lit[0] > opaque_unlit[0] + 20,
            "ordinary materials retain dynamic light"
        );
    }

    #[test]
    fn hair_lod_draws_opaque_even_when_packed_blue_is_zero() {
        let mut scene = triangle_scene(true);
        scene.draws[0].surface = Surface::HairLod;
        scene.draws[0].water[6] = [0.5, 0.3, 0.2, 1.0];
        scene.draws[0].water[7][3] = 1.0;
        scene.textures.push(Texture {
            name: "hair lod packed".into(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 0],
            compressed: None,
        });
        scene.draws[0].diffuse = 2;
        scene.draws[0].specular = Some(2);
        let Some(image) = render(&scene) else { return };
        assert_ne!(image.get_pixel(32, 32).0[..3], BACKGROUND[..3]);
    }

    #[test]
    fn enhanced_water_lets_the_shallow_bed_show_through() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 65.0, 3.0, 1.0);
        let mut scene = triangle_scene(true);
        for vertex in &mut scene.draws[0].vertices {
            let [_, y, z] = vertex.position;
            vertex.position = [z, y, -0.01];
        }
        let mut water = scene.draws[0].clone();
        water.surface = Surface::Water;
        water.water[4] = [5.0, 1.0, 50.0, 1.0];
        for vertex in &mut water.vertices {
            vertex.position[2] = 0.0;
            vertex.tangent = [1.0; 4];
        }
        scene.draws.push(water);
        scene.lighting.sun_to = Vec3::Z;
        scene.lighting.sun_color = Vec3::ONE;
        let render_depth = |depth: f32| {
            let mut scene = scene.clone();
            crate::outdoors::prepare_water(
                &mut scene, crate::wind::Wind::CALM, None, &mut |p| Some(p.z - depth), &mut |_| false,
            );
            assert_eq!(scene.water_depth.len(), 1);
            assert!(scene.wind.is_none(), "enhanced water leaves ambient wind alone");
            let uploaded = renderer.upload(&gpu, &scene);
            let image = renderer.render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64).unwrap();
            image.get_pixel(32, 32).0
        };
        let shallow = render_depth(0.09);
        let deep = render_depth(3.2);
        assert!(shallow[0] > deep[0] + 70, "shallow {shallow:?}, deep {deep:?}");
    }

    #[test]
    fn dialogue_clears_only_plant_cutouts_in_front_of_the_subject() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let mut scene = triangle_scene(true);
        scene.draws[0].cutout = true;
        scene.draws[0].fade = true;
        scene.draws[0].keep_near = true;
        let capture = |scene: &Scene, dialogue, focus| {
            renderer.set_dialogue_lighting(dialogue);
            renderer.set_dof(Some(crate::dof::DofParams {
                focus, focal_radius: 2., near_fade: 1., far_fade: 1.,
                max_blur: 0., size: (64, 64),
            }));
            let uploaded = renderer.upload(&gpu, scene);
            let image = renderer.render_offscreen(&gpu, &uploaded, camera.view_proj(1.), 64, 64).unwrap();
            image.get_pixel(32, 32).0[0]
        };
        let visible = capture(&scene, false, 5.);
        assert!(visible > 128);
        assert_eq!(capture(&scene, true, 3.), visible);
        assert!(capture(&scene, true, 5.) < visible);
        scene.draws[0].fade = false;
        assert_eq!(capture(&scene, true, 5.), visible);
    }

    #[test]
    fn shared_wind_bends_exposed_cover_and_leaves_sheltered_cover_still() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let mut scene = triangle_scene(true);
        scene.wind = Some(crate::wind::Wind::for_area("test_outdoor").with_traveling_gusts());
        scene.lighting.ambient = Vec3::ONE;
        let draw = &mut scene.draws[0];
        draw.material = crate::outdoors::COVER_MATERIAL.into();
        draw.cutout = true;
        draw.fade = true;
        draw.keep_near = true;
        draw.lit = true;
        draw.cast_shadow = false;
        draw.vertices[2].uv1[0] = 0.60;
        let changed_pixels = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            let capture = |time| {
                renderer.set_animation_time(Some(time));
                renderer
                    .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 96, 96)
                    .unwrap()
            };
            capture(0.0)
                .pixels()
                .zip(capture(2.0).pixels())
                .filter(|(a, b)| a != b)
                .count()
        };
        assert!(changed_pixels(&scene) > 30);
        let wind = scene.wind.take();
        assert_eq!(changed_pixels(&scene), 0, "procedural cover has no legacy sway");
        scene.wind = wind;
        scene.draws[0].vertices[2].uv1[0] = 0.0;
        assert_eq!(changed_pixels(&scene), 0, "sheltered cover stays still");

        let draw = &mut scene.draws[0];
        draw.material = "flowerwild_01".into();
        draw.fade = false;
        draw.cutout = false;
        crate::wind::prepare_authored_plants(&mut scene.draws, &mut |_| true);
        assert_eq!(changed_pixels(&scene), 0, "sheltered authored plants stay still");
        crate::wind::prepare_authored_plants(&mut scene.draws, &mut |_| false);
        assert!(changed_pixels(&scene) > 30, "authored plants bend in exposed air");
        scene.wind = None;
        assert_eq!(changed_pixels(&scene), 0, "authored plant motion needs shared wind");
    }

    #[test]
    fn live_water_reflects_the_scene_and_clips_underwater_geometry() {
        let Ok(gpu) = headless() else { return };
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 18.0, 5.0, 1.0);
        let mut scene = triangle_scene(true);
        let object = scene.draws[0].clone();
        let water = &mut scene.draws[0];
        water.surface = Surface::Water;
        water.cast_shadow = false;
        water.water[4] = [1.0, 1.0, 50.0, 1.0];
        for v in &mut water.vertices {
            let [_, y, z] = v.position;
            v.position = [z * 4.0, y * 4.0, 0.0];
            v.tangent = [0.0, 0.0, 0.0, 1.0];
        }
        scene.lighting.sun_to = Vec3::Z;
        for (height, color) in [(1.2, [255, 0, 0, 255]), (-1.3, [0, 255, 0, 255])] {
            let mut draw = object.clone();
            draw.transform = Mat4::from_translation(Vec3::Z * height);
            draw.diffuse = scene.textures.len();
            scene.textures.push(Texture {
                name: format!("reflection test {height}"),
                width: 1,
                height: 1,
                rgba: color.to_vec(),
                compressed: None,
            });
            scene.draws.push(draw);
        }
        let render = |renderer: &Renderer| {
            let uploaded = renderer.upload(&gpu, &scene);
            renderer.render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 128, 128).unwrap()
        };
        renderer.live_water_reflections = false;
        let baked = render(&renderer);
        renderer.live_water_reflections = true;
        let live = render(&renderer);
        assert!(renderer.water_target.borrow().is_some(), "the water received a live capture");
        let mut reflected = 0;
        for (_, y, pixel) in live.enumerate_pixels() {
            if y < 70 {
                continue;
            }
            reflected += usize::from(pixel[0] > 45 && u16::from(pixel[0]) > 2 * u16::from(pixel[1]));
            assert!(pixel[1].saturating_sub(pixel[0]) < 100, "submerged geometry leaked");
        }
        assert!(reflected > 40, "only {reflected} pixels reflect the red prop");
        assert!(baked.enumerate_pixels().all(|(_, y, p)| y < 70 || p[0] <= 45));
    }

    #[test]
    fn water_reflections_ignore_room_projection_boxes() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::create_with_material_reflections(&gpu, OFFSCREEN_FORMAT, 1, true);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 20.0, 3.0, 1.0);
        let mut scene = probe_scene(&[(Vec3::Y * 2.0, [0, 0, 0, 255])], [255; 4]);
        scene.lighting.sun_to = Vec3::Z;
        let water = &mut scene.draws[0];
        water.surface = Surface::Water;
        water.water[4] = [1.0, 1.0, 50.0, 1.0];
        for vertex in &mut water.vertices {
            let [_, y, z] = vertex.position;
            vertex.position = [z, y, 0.0];
            vertex.tangent = [0.0, 0.0, 0.0, 1.0];
        }
        let faces = &mut scene.probes[0].cube.as_mut().unwrap().faces;
        for (face, channel) in [(0, 0), (3, 1)] {
            for mip in &mut faces[face] {
                for texel in mip.chunks_exact_mut(4) {
                    texel[channel] = 255;
                }
            }
        }
        let pixel = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        let angular = pixel(&scene);
        scene.probes[0].room = Some(Aabb {
            min: Vec3::new(-2.0, -0.5, -1.0),
            max: Vec3::new(0.6, 3.0, 2.0),
        });
        assert!(angular[0] > 30 && angular[1] < 5, "{angular:?}");
        assert_eq!(pixel(&scene), angular);
    }

    #[test]
    fn water_uses_the_carried_vertex_colour() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 25.0, 3.0, 1.0);
        let mut scene = triangle_scene(true);
        scene.draws[0].surface = Surface::Water;
        scene.lighting.sun_to = Vec3::Z;
        scene.lighting.sun_color = Vec3::ONE;
        scene.draws[0].water[4] = [5.0, 1.0, 50.0, 1.0];
        let draw = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
        };
        for vertex in &mut scene.draws[0].vertices {
            vertex.tangent = [1.0; 4];
        }
        let neutral = draw(&scene);
        for vertex in &mut scene.draws[0].vertices {
            vertex.tangent = [2.0, 0.5, 1.0, 1.0];
        }
        let tinted = draw(&scene);
        assert_ne!(neutral.get_pixel(32, 32), tinted.get_pixel(32, 32));
    }

    #[test]
    fn hair_coverage_uses_authored_packed_blue_mip() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        scene.draws[0].surface = Surface::Hair;
        scene.draws[0].cutout = true;
        scene.draws[0].water[6] = [1.0; 4];
        scene.draws[0].water[7][3] = 1.0;
        scene.textures.push(Texture {
            name: "packed mips".into(),
            width: 4,
            height: 4,
            rgba: [0, 0, 0, 255].repeat(16),
            compressed: None,
        });
        scene.draws[0].diffuse = 2;
        scene.draws[0].specular = Some(2);
        for v in &mut scene.draws[0].vertices {
            v.uv0 = [v.position[1] * 64.0, v.position[2] * 64.0];
        }
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let sample = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        let generated = sample(&scene);
        scene
            .texture_mips
            .insert(2, vec![[0, 0, 255, 255].repeat(4), vec![0, 0, 255, 255]]);
        let authored = sample(&scene);
        assert_eq!(
            generated, BACKGROUND,
            "base and generated mips have zero coverage"
        );
        assert_ne!(
            authored, BACKGROUND,
            "authored blue coverage must reach hair passes"
        );
    }

    #[test]
    fn hair_diffuse_uses_packed_green_and_tiled_noise_tints() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        scene.draws[0].surface = Surface::Hair;
        scene.draws[0].cutout = true;
        scene.draws[0].water[0] = [0.0, 1.0, 1.0, 1.0];
        scene.draws[0].water[4] = [0.0, 0.5, 0.0, 1.0];
        scene.draws[0].water[5] = [0.0, 0.0, 0.25, 1.0];
        scene.draws[0].water[6] = [0.5, 0.0, 0.0, 1.0];
        scene.draws[0].water[7][3] = 1.0;
        scene.textures.push(Texture {
            name: "packed".into(),
            width: 1,
            height: 1,
            rgba: vec![128, 0, 255, 255],
            compressed: None,
        });
        scene.textures.push(Texture {
            name: "noise".into(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
            compressed: None,
        });
        scene.draws[0].specular = Some(2);
        scene.draws[0].normal = Some(3);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let sample = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        let red = sample(&scene);
        scene.textures[2].rgba[1] = 255;
        let green = sample(&scene);
        assert!(
            red[0] > green[0] + 50 && green[1] > red[1] + 50,
            "packed green: {red:?} {green:?}"
        );
        scene.textures[3].rgba[0] = 255;
        let noisy = sample(&scene);
        assert!(noisy[2] > green[2] + 25, "noise tint: {green:?} {noisy:?}");
    }

    #[test]
    fn hair_strand_highlight_follows_tangent_packed_mask_and_noise_tint() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        scene.draws[0].lit = true;
        scene.draws[0].surface = Surface::Hair;
        scene.draws[0].cutout = true;
        scene.draws[0].water[0] = [0.0, 20.0, 8.0, 1.0];
        scene.draws[0].water[1] = [0.0, 0.3, 0.0, 1.0];
        scene.draws[0].water[2] = [0.0, 0.0, 0.3, 1.0];
        scene.draws[0].water[3] = [0.3, 0.0, 0.0, 1.0];
        scene.draws[0].water[7][3] = 1.0;
        scene.textures[WHITE_TEXTURE].rgba = vec![20, 20, 20, 255];
        scene.textures.push(Texture {
            name: "packed".into(),
            width: 1,
            height: 1,
            rgba: vec![128, 0, 255, 255],
            compressed: None,
        });
        scene.textures.push(Texture {
            name: "noise".into(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
            compressed: None,
        });
        scene.draws[0].specular = Some(2);
        scene.draws[0].normal = Some(3);
        for v in &mut scene.draws[0].vertices {
            v.normal = [-1.0, 0.0, 0.0];
            v.tangent = [0.0, 1.0, 0.0, 1.0];
        }
        scene.lighting.probe = Some([Mat4::ZERO; 3]);
        scene.lighting.sun_to = -Vec3::X;
        scene.lighting.char_sun_color = Vec3::splat(0.6);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let sample = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        let red = sample(&scene);
        scene.textures[2].rgba[0] = 0;
        let shifted = sample(&scene);
        assert!(
            shifted[0] + 1 < red[0],
            "packed red shifts tangent: {red:?} {shifted:?}"
        );
        scene.textures[2].rgba[0] = 128;
        scene.textures[2].rgba[3] = 0;
        let masked = sample(&scene);
        assert!(red[0] > masked[0] + 10, "packed alpha: {red:?} {masked:?}");
        scene.textures[2].rgba[3] = 255;
        scene.textures[2].rgba[1] = 255;
        let green = sample(&scene);
        assert!(
            green[1] > red[1] + 10 && green[0] + 10 < red[0],
            "green tint: {red:?} {green:?}"
        );
        scene.textures[3].rgba[0] = 255;
        let noise = sample(&scene);
        assert!(noise[2] > green[2] + 10, "noise tint: {green:?} {noise:?}");
        for v in &mut scene.draws[0].vertices {
            v.tangent = [1.0, 0.0, 0.0, 1.0];
        }
        let parallel = sample(&scene);
        assert!(
            parallel[1] + 10 < noise[1],
            "strand direction: {noise:?} {parallel:?}"
        );
    }

    #[test]
    fn close_up_hair_transmits_backlight_without_changing_coverage() {
        let Ok(gpu) = headless() else { return };
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        let hair = &mut scene.draws[0];
        hair.lit = true;
        hair.surface = Surface::Hair;
        hair.cutout = true;
        hair.specular = Some(2);
        hair.water[0] = [0.01, 60.0, 62.0, 1.0];
        hair.water[4] = [0.44, 0.22, 0.08, 1.0];
        hair.water[6] = hair.water[4];
        hair.water[7][3] = 1.0;
        for v in &mut hair.vertices {
            v.normal = [-1.0, 0.0, 0.0];
            v.tangent = [0.0, 1.0, 0.0, 1.0];
        }
        scene.textures.push(Texture {
            name: "packed hair".into(),
            width: 1,
            height: 1,
            rgba: vec![128, 128, 192, 0],
            compressed: None,
        });
        scene.lighting.probe = Some([Mat4::ZERO; 3]);
        scene.lighting.sun_to = Vec3::X;
        scene.lighting.char_sun_color = Vec3::splat(1.0);
        let sample = |renderer: &mut Renderer, scene: &Scene, enabled, distance| {
            renderer.hair_shading = enabled;
            let uploaded = renderer.upload(&gpu, scene);
            let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, distance, 1.0);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 65, 65)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        let back_off = sample(&mut renderer, &scene, false, 3.0);
        let back_on = sample(&mut renderer, &scene, true, 3.0);
        assert!(
            back_on[0] > back_off[0] + 8,
            "thin strands transmit backlight: {back_off:?} {back_on:?}"
        );
        assert!(
            back_on[0] - back_off[0] > back_on[2] - back_off[2] + 3,
            "transmission is hair-colored: {back_off:?} {back_on:?}"
        );
        let distant_off = sample(&mut renderer, &scene, false, 9.0);
        assert_eq!(sample(&mut renderer, &scene, true, 9.0), distant_off);

        scene.lighting.sun_to = -Vec3::X;
        let front_off = sample(&mut renderer, &scene, false, 3.0);
        assert_eq!(
            sample(&mut renderer, &scene, true, 3.0),
            front_off,
            "front light cannot transmit and the specular mask is zero"
        );
        scene.lighting.sun_to = Vec3::X;
        scene.textures[2].rgba[2] = 0;
        let transparent = sample(&mut renderer, &scene, false, 3.0);
        assert_eq!(sample(&mut renderer, &scene, true, 3.0), transparent);
        scene.textures[2].rgba[2] = 192;
        scene.draws[0].surface = Surface::HairLod;
        let lod = sample(&mut renderer, &scene, false, 3.0);
        assert_eq!(sample(&mut renderer, &scene, true, 3.0), lod);
    }

    #[test]
    fn authored_depth_blend_keeps_partial_texels_and_respects_its_reference() {
        use crate::scene::AlphaMode;
        let sample = |alpha, reference| {
            let mut scene = triangle_scene(true);
            scene.textures.push(Texture {
                name: "opacity".into(),
                width: 1,
                height: 1,
                rgba: vec![255, 255, 255, alpha],
                compressed: None,
            });
            scene.draws[0].diffuse = scene.textures.len() - 1;
            scene.draws[0].cutout = true;
            scene.draws[0].surface = Surface::AuthoredAlpha {
                mode: AlphaMode::DepthBlend,
                reference,
                strict: true,
                two_sided: false,
                glass: false,
            };
            render(&scene).map(|img| img.get_pixel(32, 32).0)
        };
        let Some(partial) = sample(64, 20) else {
            return;
        };
        let solid = sample(255, 20).unwrap();
        assert_ne!(partial, BACKGROUND);
        assert_ne!(partial, solid);
        assert_eq!(sample(20, 20).unwrap(), BACKGROUND);
    }

    /// The centre pixel of a lit plane under the sun, with an optional caster 2 m above it. The sun
    /// (`sun_to`) is 53 degrees high, so the caster, a square of 1.2 m over the sun's ray through the
    /// plane's centre, shadows the centre, which the camera looks at. `caster` is its alpha test and
    /// its diffuse texel. None without an adapter.
    fn shadow_centre(
        caster: Option<(bool, [u8; 4])>,
        distance: f32,
        blend: f32,
    ) -> Option<[u8; 4]> {
        let gpu = headless().ok()?;
        let sun_to = Vec3::new(0.6, 0.0, 0.8);
        let square = |centre: Vec3, half: f32| -> Vec<Vertex> {
            [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]]
                .into_iter()
                .map(|[x, y]| Vertex {
                    position: [centre.x + x * half, centre.y + y * half, centre.z],
                    normal: [0.0, 0.0, 1.0],
                    ..Vertex::default()
                })
                .collect()
        };
        let draw = |vertices: Vec<Vertex>, diffuse: usize, lit: bool, cutout: bool| Draw {
            transform: Mat4::IDENTITY,
            vertices,
            indices: vec![0, 1, 2, 0, 2, 3],
            diffuse,
            lightmap: None,
            lit,
            material: "test".into(),
            influences: None,
            cutout,
            fade: false,
            keep_near: false,
            plant_wind: [0.0; 4],
            terrain: false,
            terrain_blend: None,
            surface: Surface::Opaque,
            water: WaterParams::default(),
            eye: [0.0; 4],
            falloff: crate::scene::DEFAULT_FALLOFF,
            reflection: crate::scene::DEFAULT_REFLECTION,
            cast_shadow: true,
            receive_shadow: true,
            normal: None,
            specular: None,
            relief: None,
            emissive: None,
        };
        let mut textures = fallback_textures();
        // Lit, not lightmapped: its shade is 0.4 + 0.6 N.L times the sun's visibility.
        let mut draws = vec![draw(square(Vec3::ZERO, 5.0), WHITE_TEXTURE, true, false)];
        if let Some((cutout, texel)) = caster {
            textures.push(Texture {
                name: "caster".into(),
                width: 1,
                height: 1,
                rgba: texel.to_vec(),
                compressed: None,
            });
            // Where the sun's ray through the centre leaves the caster's plane at 2 m
            let centre = sun_to * (2.0 / sun_to.z);
            draws.push(draw(square(centre, 0.6), textures.len() - 1, false, cutout));
        }
        let mut scene = Scene::new(textures, draws);
        scene.lighting = Lighting {
            sun_to,
            sun_color: Vec3::ONE,
            ..Lighting::default()
        };
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        renderer.shadows.blend_half_width = blend;
        let uploaded = renderer.upload(&gpu, &scene);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 35.0, distance, 1.0);
        let img = renderer
            .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
            .expect("render");
        Some(img.get_pixel(32, 32).0)
    }

    #[test]
    fn crossing_the_split_blends_the_shadow_on_the_receiver() {
        let caster = Some((false, [255; 4]));
        let Some(before) = shadow_centre(caster, 24.75, 0.0) else {
            return;
        };
        let after = shadow_centre(caster, 25.25, 0.0).unwrap();
        let smooth_before = shadow_centre(caster, 24.75, 2.0).unwrap();
        let smooth_after = shadow_centre(caster, 25.25, 2.0).unwrap();
        let hard = before[0].abs_diff(after[0]);
        let smooth = smooth_before[0].abs_diff(smooth_after[0]);
        eprintln!("receiver red-channel change across split: {hard} hard, {smooth} blended");
        assert!(smooth <= hard);
    }

    /// The solid caster's pipeline has no fragment stage, and the shadow map holds it: the plane under
    /// it is in shadow. The alpha-tested caster with a clear texel is cut out of the map, so it casts
    /// nothing and the plane is as it is with no caster.
    #[test]
    fn a_solid_caster_shadows_and_a_clear_alpha_tested_one_does_not() {
        let (Some(lit), Some(solid), Some(cut)) = (
            shadow_centre(None, 6.0, 0.0),
            shadow_centre(Some((false, [255, 255, 255, 255])), 6.0, 0.0),
            shadow_centre(Some((true, [255, 255, 255, 0])), 6.0, 0.0),
        ) else {
            return;
        };
        assert!(
            solid[0] + 50 < lit[0],
            "the solid caster shadows the plane: {solid:?} against {lit:?}"
        );
        assert_eq!(cut, lit, "the clear alpha-tested caster casts no shadow");
    }

    /// A posed caster moves its indoor shadow across a lightmapped receiver, and the old
    /// position clears. Compare each pose to the same pose with the enhancement disabled so
    /// that visible geometry cannot masquerade as a shadow.
    #[test]
    fn indoor_shadow_follows_a_posed_caster_and_clears_its_previous_position() {
        use crate::scene::Influence;
        let Ok(gpu) = headless() else { return };
        let square = |z: f32, half: f32| {
            [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]]
                .into_iter()
                .map(|[x, y]| Vertex {
                    position: [x * half, y * half, z],
                    normal: [0.0, 0.0, 1.0],
                    ..Vertex::default()
                })
                .collect::<Vec<_>>()
        };
        let template = triangle_scene(true);
        let mut floor = template.draws[0].clone();
        floor.vertices = square(0.0, 5.0);
        floor.indices = vec![0, 1, 2, 0, 2, 3];
        floor.lightmap = Some(2);
        floor.lit = true;
        floor.cast_shadow = false;
        let mut caster = template.draws[0].clone();
        caster.vertices = square(1.0, 0.6);
        caster.indices = vec![0, 1, 2, 0, 2, 3];
        caster.influences = Some(vec![
            Influence {
                joints: [0; 4],
                weights: [1.0, 0.0, 0.0, 0.0]
            };
            4
        ]);
        let mut textures = fallback_textures();
        textures.push(Texture {
            name: "grey bake".into(),
            width: 1,
            height: 1,
            rgba: vec![128, 128, 128, 255],
            compressed: None,
        });
        let mut scene = Scene::new(textures, vec![floor, caster]);
        scene.palette = vec![Mat4::IDENTITY];
        scene.points.push(PointLightSource {
            position: Vec3::new(0.0, 0.0, 5.0),
            color: Vec3::splat(0.01),
            radius: 10.0,
            characters_only: false,
            is_static: true,
            owner: 0,
            priority: 0,
        });
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 35.0, 8.0, 1.0);
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let uploaded = renderer.upload(&gpu, &scene);
        let mut images = Vec::new();
        for x in [-1.3, 1.3] {
            renderer
                .set_palette(
                    &gpu,
                    &uploaded,
                    &[Mat4::from_translation(Vec3::new(x, 0.0, 0.0))],
                )
                .unwrap();
            renderer.indoor_shadow_enabled = false;
            let off = renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 128, 128)
                .unwrap();
            renderer.indoor_shadow_enabled = true;
            let on = renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 128, 128)
                .unwrap();
            images.push((off, on));
        }
        let (mut first_only, mut second_only) = (0, 0);
        for (((a, b), c), d) in images[0]
            .0
            .pixels()
            .zip(images[0].1.pixels())
            .zip(images[1].0.pixels())
            .zip(images[1].1.pixels())
        {
            let first = i16::from(a[0]) - i16::from(b[0]);
            let second = i16::from(c[0]) - i16::from(d[0]);
            if first > 5 && second.abs() <= 2 {
                first_only += 1;
            }
            if second > 5 && first.abs() <= 2 {
                second_only += 1;
            }
        }
        assert!(
            first_only > 5 && second_only > 5,
            "moving shadow must darken and clear both locations: {first_only}, {second_only}"
        );

        scene.points.clear();
        let unlit = renderer.upload(&gpu, &scene);
        renderer.indoor_shadow_enabled = false;
        let off = renderer
            .render_offscreen(&gpu, &unlit, camera.view_proj(1.0), 128, 128)
            .unwrap();
        renderer.indoor_shadow_enabled = true;
        let on = renderer
            .render_offscreen(&gpu, &unlit, camera.view_proj(1.0), 128, 128)
            .unwrap();
        assert_eq!(
            off, on,
            "no local light must leave a sunless scene unchanged"
        );
    }

    #[test]
    fn multisampled_main_view_has_intermediate_edge_colours() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let scene = triangle_scene(true);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        // The pixels that are neither the triangle's colour nor the background's: the edges.
        let edge_pixels = |renderer: &Renderer| {
            let uploaded = renderer.upload(&gpu, &scene);
            let img = renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .expect("render");
            let fg = img.get_pixel(32, 32).0;
            let bg = img.get_pixel(0, 0).0;
            img.pixels().filter(|p| p.0 != fg && p.0 != bg).count()
        };
        let plain = edge_pixels(&Renderer::new(&gpu, OFFSCREEN_FORMAT));
        let sampled = edge_pixels(&Renderer::new_msaa(&gpu, OFFSCREEN_FORMAT, MAIN_SAMPLES));
        assert!(
            sampled > plain,
            "4x MSAA blends the edges: {sampled} intermediate pixels, {plain} without"
        );
        // The Options screen's choice at OK: the same renderer takes the count from now on, and the uploaded scene still draws
        let mut switched = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let before = edge_pixels(&switched);
        assert_eq!(switched.set_samples(&gpu, MAIN_SAMPLES), switched.samples());
        let after = edge_pixels(&switched);
        assert_eq!(before, plain);
        assert!(
            after > before,
            "{after} edge pixels after the switch, {before} before"
        );
        assert_eq!(switched.set_samples(&gpu, 1), 1);
        assert_eq!(edge_pixels(&switched), plain);
    }

    /// Pass 292: `ch1.psh` ends its decal block with `lrp_pp r2.xyz, r0.x, r3, r1`: a mix of the lit colour
    /// towards the decal by the weight, not an addition. A full weight replaces the lit colour, a zero weight
    /// leaves it, and a dark lit colour with a bright decal is NOT brightened beyond the decal.
    #[test]
    fn the_decal_is_a_mix_towards_its_colour_not_an_addition() {
        let m = RemoteMaterial {
            decal: 0,
            tint: [1.0, 0.5, 0.0, 1.0],
            alpha: 1.0,
            falloff: 1.0,
            invert: false,
            gore: false,
        };
        // N.V = 0 (silhouette) with a rim decal: weight 1, the lit colour is replaced by decal * tint
        assert_eq!(m.mix([0.9, 0.9, 0.9], [1.0; 4], 0.0), [1.0, 0.5, 0.0]);
        // N.V = 1 (facing) with falloff 1: weight 0, the lit colour stays
        assert_eq!(m.mix([0.2, 0.3, 0.4], [1.0; 4], 1.0), [0.2, 0.3, 0.4]);
        // Half way: half the lit colour and half the decal's (an addition would give 1.2)
        let half = m.mix([0.4, 0.4, 0.4], [1.0; 4], 0.5);
        assert!(
            (half[0] - 0.7).abs() < 1e-6
                && (half[1] - 0.45).abs() < 1e-6
                && (half[2] - 0.2).abs() < 1e-6
        );
    }

    /// Pass 292: what scales the decal: the texture's alpha, the effect's opacity (`RemoteMaterialAlpha`, the
    /// record's `+0x34`) and the tint's alpha (`c22.w`), times the fresnel term; the invert flag turns the term
    /// from a rim (zero where N.V reaches the falloff) to a facing patch (zero where it is under it).
    #[test]
    fn the_decal_weight_is_the_fresnel_term_times_alpha_opacity_and_tint_alpha() {
        let mut m = RemoteMaterial {
            decal: 0,
            tint: [1.0, 1.0, 1.0, 0.5],
            alpha: 0.8,
            falloff: 0.65,
            invert: true,
            gore: false,
        };
        // Inverted: facing (N.V 1): x = sat(1/0.65 - 1) = 0.538 -> |0 - x| = 0.538
        let w = m.weight(1.0, 0.5);
        assert!((w - 0.5385 * 0.5 * 0.8 * 0.5).abs() < 1e-3, "{w}");
        // Inverted, N.V under falloff * invert (0.0): x = 0, weight 0
        assert_eq!(m.weight(0.0, 1.0), 0.0);
        // N.V is taken in absolute value
        assert_eq!(m.weight(-1.0, 0.5), m.weight(1.0, 0.5));
        m.invert = false;
        m.falloff = 1.25;
        // Rim: facing x = 0.8 -> 0.2; silhouette -> 1
        assert!((m.weight(1.0, 1.0) - 0.2 * 0.8 * 0.5).abs() < 1e-6);
        assert!((m.weight(0.0, 1.0) - 1.0 * 0.8 * 0.5).abs() < 1e-6);
    }

    /// Pass 240: a draw with a remote material mixes its lit colour towards the decal by the
    /// fresnel weight of `ch1.psh`. A dynamically lit triangle faces the camera (N.V = 1): with a
    /// falloff of 0.5 the inverted decal (strongest where the surface faces the eye) takes the
    /// whole pixel, the rim decal (strongest at the silhouette) leaves it, and taking the material
    /// off restores the pixel.
    #[test]
    fn a_remote_material_mixes_the_lit_colour_towards_its_decal_by_the_fresnel_weight() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let mut scene = triangle_scene(true);
        for v in &mut scene.draws[0].vertices {
            v.normal = [-1.0, 0.0, 0.0];
        }
        scene.draws[0].lit = true;
        // Assert raw material values before the indoor highlight curve.
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        renderer.highlight_shoulder = Some(false);
        let uploaded = renderer.upload(&gpu, &scene);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let centre = |renderer: &Renderer| {
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .expect("render")
                .get_pixel(32, 32)
                .0
        };
        let plain = centre(&renderer);
        let white = Texture {
            name: "<white>".into(),
            width: 1,
            height: 1,
            rgba: vec![255; 4],
            compressed: None,
        };
        let decal = renderer.effect_texture(&gpu, &white);
        let material = |invert| RemoteMaterial {
            decal,
            tint: [1.0, 0.0, 0.0, 1.0],
            alpha: 1.0,
            falloff: 0.5,
            invert,
            gore: false,
        };
        renderer.set_remote_material(&gpu, &uploaded, 0, Some(material(true)));
        let inverted = centre(&renderer);
        assert!(
            inverted[0] > 240 && inverted[1] < 8 && inverted[2] < 8,
            "the inverted decal covers a facing surface: {inverted:?} (plain {plain:?})"
        );
        renderer.set_remote_material(&gpu, &uploaded, 0, Some(material(false)));
        assert_eq!(
            centre(&renderer),
            plain,
            "the rim decal leaves a facing surface"
        );
        // Half the opacity mixes half way
        let half = RemoteMaterial {
            alpha: 0.5,
            ..material(true)
        };
        renderer.set_remote_material(&gpu, &uploaded, 0, Some(half));
        let mixed = centre(&renderer);
        // The shader is the CPU mirror (`RemoteMaterial::mix`): a mix towards the tinted decal, here half way
        // from the plain pixel to red, not the plain pixel plus red
        let expect = half.mix(
            [0, 1, 2].map(|i| f32::from(plain[i]) / 255.0),
            [1.0; 4],
            1.0,
        );
        for i in 0..3 {
            let got = f32::from(mixed[i]) / 255.0;
            assert!(
                (got - expect[i]).abs() < 0.02,
                "channel {i}: the shader gives {got}, the mirror {} (plain {plain:?}, mixed {mixed:?})",
                expect[i]
            );
        }
        assert!(
            mixed[0] > plain[0] && mixed[0] < inverted[0],
            "half way: {mixed:?} between {plain:?} and {inverted:?}"
        );
        renderer.set_remote_material(&gpu, &uploaded, 0, None);
        assert_eq!(centre(&renderer), plain, "the material comes off");
    }

    /// Pass 295: the specular of a character is scaled by `w * smoothstep(sat(1 - N.V / z))`
    /// (`char1.vsh`, z and w the third and fourth `mml_vFalloffParams`), which for the armour of the
    /// install (1.5, 1.5) is 0.39 where the surface faces the eye. The port had taken the first
    /// component (0.6) for z, so a surface facing the eye (the back of a hero seen from behind)
    /// shone not at all. A black lit triangle with a white specular mask faces the camera under a
    /// dim character sun: it shows the specular by the falloff, and nothing for z = 0.
    #[test]
    fn a_character_facing_the_eye_shines_by_the_falloffs_third_and_fourth_constants() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let mut scene = triangle_scene(true);
        scene.lighting = crate::scene::Lighting {
            char_sun_color: Vec3::splat(0.1),
            sun_to: Vec3::new(-1.0, 0.0, 0.0),
            probe: Some([Mat4::ZERO; 3]),
            ..Default::default()
        };
        let texel = |name: &str, rgba: [u8; 4]| Texture {
            name: name.into(),
            width: 1,
            height: 1,
            rgba: rgba.to_vec(),
            compressed: None,
        };
        scene.textures.push(texel("black", [0, 0, 0, 255]));
        // The mask's alpha is the exponent, 1 + 255 A: 0 gives 1
        scene.textures.push(texel("mask", [255, 255, 255, 0]));
        let n = scene.textures.len();
        for v in &mut scene.draws[0].vertices {
            v.normal = [-1.0, 0.0, 0.0];
        }
        let draw = &mut scene.draws[0];
        draw.lit = true;
        draw.diffuse = n - 2;
        draw.specular = Some(n - 1);
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let centre = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .expect("render")
                .get_pixel(32, 32)
                .0
        };
        // The armour's constants: the falloff at N.V = 1 is 1.5 * smoothstep(1 / 3) = 0.39, so
        // the specular is 3 * 0.1 * 0.39 = 0.117 of the white mask
        let shiny = centre(&scene);
        let expect = 3.0 * 0.1 * crate::scene::character_falloff(1.0, [0.6, 11.0, 1.5, 1.5]);
        let got = f32::from(shiny[0]) / 255.0;
        assert!(
            shiny[0] > 20 && got > expect * 0.5 && got < expect * 2.5,
            "a surface facing the eye shines: {shiny:?} (the mirror gives {expect})"
        );
        // z = 0 (a cloth that does not shine): no specular
        scene.draws[0].falloff = [0.8, 10.0, 0.0, 1.5];
        let dull = centre(&scene);
        assert!(dull[0] < 5, "no falloff, no shine: {dull:?}");
    }

    /// A scene of the pass 295 test with no sun at all: what a facing character shows is the probes'
    /// cube maps (each a position and a constant colour, six faces of every level) times the specular
    /// mask `mask` and the falloff.
    fn probe_scene(probes: &[(Vec3, [u8; 4])], mask: [u8; 4]) -> Scene {
        let mut scene = triangle_scene(true);
        scene.lighting = crate::scene::Lighting {
            probe: Some([Mat4::ZERO; 3]),
            ..Default::default()
        };
        let texel = |name: &str, rgba: [u8; 4]| Texture {
            name: name.into(),
            width: 1,
            height: 1,
            rgba: rgba.to_vec(),
            compressed: None,
        };
        scene.textures.push(texel("black", [0, 0, 0, 255]));
        scene.textures.push(texel("mask", mask));
        let n = scene.textures.len();
        for v in &mut scene.draws[0].vertices {
            v.normal = [-1.0, 0.0, 0.0];
        }
        let draw = &mut scene.draws[0];
        draw.lit = true;
        draw.diffuse = n - 2;
        draw.specular = Some(n - 1);
        for &(position, colour) in probes {
            let size = 4u32;
            let faces = (0..6)
                .map(|_| {
                    (0..3)
                        .map(|mip| {
                            let side = (size >> mip).max(1);
                            colour.repeat((side * side) as usize)
                        })
                        .collect()
                })
                .collect();
            scene.probes.push(crate::scene::LightProbeSource {
                position,
                room: None,
                sh: [Mat4::ZERO; 3],
                cube: Some(crate::scene::ProbeCube {
                    name: "cube".into(),
                    size,
                    faces,
                }),
            });
        }
        scene
    }

    fn probe_centre(scene: &Scene) -> Option<[u8; 4]> {
        let gpu = headless().ok()?;
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let uploaded = renderer.upload(&gpu, scene);
        Some(
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .expect("render")
                .get_pixel(32, 32)
                .0,
        )
    }

    #[test]
    fn brushed_metal_follows_the_grain_and_removes_shadowed_glints() {
        let Ok(gpu) = headless() else {
            eprintln!("brushed metal test skipped: no headless GPU");
            return;
        };
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        renderer.shadows.enabled = true;
        let mut scene = probe_scene(&[], [255, 255, 255, 72]);
        let atlas = scene.draws[0].diffuse;
        let mask = scene.draws[0].specular.unwrap();
        scene.textures[atlas].name = "w_lsw_ls01a_0d".into();
        scene.textures[mask].name = "w_lsw_ls01a_0s".into();
        let sun = Vec3::new(-1.0, -0.35, 0.10).normalize();
        scene.lighting.sun_to = sun;
        scene.lighting.sun_color = Vec3::splat(0.45);
        scene.lighting.char_sun_color = scene.lighting.sun_color;

        // Rotate only the tangent; the reflected light must move even though the
        // silhouette, camera, normal and position of the light all stay fixed.
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 4.0, 1.0);
        let capture = |scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 65, 65)
                .unwrap()
                .get_pixel(32, 32)[0]
        };
        let set_tangent = |scene: &mut Scene, tangent| {
            for v in &mut scene.draws[0].vertices {
                v.tangent = tangent;
            }
        };
        crate::metal::set_enabled(true);
        set_tangent(&mut scene, [0.0, -1.0, 0.0, 1.0]);
        let wide = capture(&scene);
        set_tangent(&mut scene, [0.0, 0.0, 1.0, 1.0]);
        let narrow = capture(&scene);
        for (vertex, uv) in scene.draws[0]
            .vertices
            .iter_mut()
            .zip([[0.0, 1.0], [1.0, 1.0], [0.5, 0.0]])
        {
            vertex.uv0 = uv;
            vertex.tangent = [0.0; 4];
        }
        let reconstructed = capture(&scene);

        // Put the caster on the light's ray without covering the view's centre.
        let mut caster = scene.draws[0].clone();
        caster.transform = Mat4::from_translation(sun) * Mat4::from_scale(Vec3::splat(0.14));
        caster.lit = false;
        scene.draws.push(caster);
        set_tangent(&mut scene, [0.0, -1.0, 0.0, 1.0]);
        let blocked = capture(&scene);
        crate::metal::set_enabled(false);
        assert!(
            wide > narrow.saturating_add(8),
            "{wide} on the broad axis, {narrow} on the narrow axis"
        );
        assert!(
            reconstructed.abs_diff(wide) < 5,
            "{reconstructed} with a reconstructed tangent, {wide} with an authored tangent"
        );
        assert!(blocked < wide / 3, "{blocked} behind blocker, {wide} in sun");
    }

    #[test]
    fn a_local_probe_projects_its_cube_from_the_original_capture_position() {
        let Ok(gpu) = headless() else {
            eprintln!("probe projection test skipped: no headless GPU");
            return;
        };
        let mut scene = probe_scene(&[(Vec3::new(-0.2, 2.0, 0.0), [0, 0, 0, 255])], [255; 4]);
        let probe = &mut scene.probes[0];
        probe.room = Some(Aabb {
            min: Vec3::new(-0.8, -0.5, -2.0),
            max: Vec3::new(2.0, 3.0, 2.0),
        });
        let faces = &mut probe.cube.as_mut().unwrap().faces;
        for texel in &mut faces[1] {
            for pixel in texel.chunks_exact_mut(4) {
                pixel[0] = 255; // -X, the direct reflection
            }
        }
        for texel in &mut faces[3] {
            for pixel in texel.chunks_exact_mut(4) {
                pixel[1] = 255; // -Y, towards the room's virtual wall from the probe
            }
        }
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let pixel = |renderer: &Renderer, scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        let stock = Renderer::create_with_material_reflections(&gpu, OFFSCREEN_FORMAT, 1, false);
        let enhanced = Renderer::create_with_material_reflections(&gpu, OFFSCREEN_FORMAT, 1, true);
        let direct = pixel(&stock, &scene);
        let projected = pixel(&enhanced, &scene);
        scene.probes[0].room = None;
        assert_eq!(pixel(&enhanced, &scene), direct);
        assert!(direct[0] > 40 && direct[1] < 4, "{direct:?}");
        assert!(projected[1] > 40 && projected[0] < 4, "{projected:?}");
    }

    #[test]
    fn a_physical_mirror_reflects_geometry_behind_the_eye_and_clips_the_back_of_the_mirror() {
        let Ok(gpu) = headless() else {
            eprintln!("mirror test skipped: no headless GPU");
            return;
        };
        let mut scene = triangle_scene(true);
        let panel = &mut scene.draws[0];
        panel.material = "prp_mirror01".into();
        panel.vertices[2].position[1] = -1.0;
        panel.vertices.push(Vertex {
            position: [0.0, 1.0, 1.0],
            ..Vertex::default()
        });
        panel.indices.extend([0, 2, 3]);
        for vertex in &mut panel.vertices {
            vertex.uv0 = [0.5, 0.5];
        }

        let add = |scene: &mut Scene, x: f32, color: [u8; 4]| {
            let mut draw = scene.draws[0].clone();
            draw.material = "test".into();
            draw.transform = Mat4::from_translation(Vec3::X * x);
            draw.diffuse = scene.textures.len();
            draw.vertices.iter_mut().for_each(|v| {
                v.position[1] *= 3.0;
                v.position[2] *= 3.0;
            });
            for face in draw.indices.chunks_exact_mut(3) {
                face.swap(1, 2);
            }
            scene.draws.push(draw);
            scene.textures.push(Texture {
                name: format!("color at {x}"),
                width: 1,
                height: 1,
                rgba: color.to_vec(),
                compressed: None,
            });
        };
        add(&mut scene, -4.0, [220, 0, 0, 255]);
        add(&mut scene, 1.0, [0, 200, 0, 255]);

        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let pixel = |enabled| {
            let renderer =
                Renderer::create_with_material_reflections(&gpu, OFFSCREEN_FORMAT, 1, enabled);
            let uploaded = renderer.upload(&gpu, &scene);
            assert_eq!(uploaded.mirrors.len(), usize::from(enabled));
            let image = renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 96, 96)
                .unwrap();
            assert_eq!(renderer.mirror_targets.borrow().len(), usize::from(enabled));
            image.get_pixel(48, 48).0
        };
        let off = pixel(false);
        let on = pixel(true);
        assert!(off[0] > 200 && off[1] > 200, "{off:?}");
        assert!(on[0] > 160 && on[1] < 50, "{on:?}");
    }

    /// static1.psh applies the room mask and vertex falloff to both the cube and
    /// the lights; a zero-alpha lightmap scales static, but not dynamic, highlights.
    #[test]
    fn a_room_specular_mask_controls_reflection_and_static_light_attenuation() {
        let probes = [(Vec3::new(-1.0, 0.0, 0.0), [128, 0, 0, 255])];
        let mut scene = probe_scene(&probes, [255, 255, 255, 0]);
        scene.textures.push(Texture {
            name: "black lightmap".into(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 0],
            compressed: None,
        });
        scene.draws[0].lightmap = Some(scene.textures.len() - 1);
        let Some(reflected) = probe_centre(&scene) else {
            eprintln!("room specular test skipped: no headless GPU");
            return;
        };
        assert!(reflected[0] > 15 && reflected[1] < 4, "cube: {reflected:?}");
        scene.draws[0].reflection[1] = 0.0;
        let no_cube = probe_centre(&scene).unwrap();
        assert!(no_cube[0] < 4, "zero reflection multiplier: {no_cube:?}");
        scene.points = vec![dim_light(false, false, 0)];
        let dynamic = probe_centre(&scene).unwrap();
        scene.points[0].is_static = true;
        let static_light = probe_centre(&scene).unwrap();
        assert!(dynamic[0] > 10, "dynamic highlight: {dynamic:?}");
        assert!(
            (f32::from(static_light[0]) - f32::from(dynamic[0]) * 0.2).abs() < 4.0,
            "static highlight uses the 0.2 floor: {static_light:?}, dynamic {dynamic:?}"
        );
        scene.draws[0].specular = None;
        scene.draws[0].reflection[1] = 1.0;
        let no_mask = probe_centre(&scene).unwrap();
        assert!(no_mask[0] < 4, "no mask, no highlight or cube: {no_mask:?}");
    }

    /// Pass 296: `smpCubemap0` of the character shaders. The probe's cube map is read along the view's
    /// reflection and added to the lights' specular before the mask's colour and the falloff
    /// (`ch1.psh`: `specular colour * falloff * (3 lights + cube * mml_fSpecularReflectionMult)`). A
    /// facing surface under a cube of one colour shows that colour times the mask, the falloff
    /// (0.39 for the armour's constants) and the multiplier; with no probe, or a multiplier of 0,
    /// nothing. Before pass 296 the cube was not read at all.
    #[test]
    fn a_character_reflects_the_probes_cube_map_by_the_mask_and_the_falloff() {
        let probes = [(Vec3::new(-1.0, 0.0, 0.0), [128, 0, 0, 255])];
        let scene = probe_scene(&probes, [255, 255, 255, 255]);
        let Some(shown) = probe_centre(&scene) else {
            return;
        };
        let falloff = crate::scene::character_falloff(1.0, [0.6, 11.0, 1.5, 1.5]);
        let expect = 128.0 / 255.0 * falloff;
        let got = f32::from(shown[0]) / 255.0;
        assert!(
            (got - expect).abs() < 0.04 && shown[1] < 4 && shown[2] < 4,
            "the cube's red shows by the falloff: {shown:?}, wanted {expect}"
        );
        // mml_fSpecularReflectionMult scales it
        let mut half = probe_scene(&probes, [255, 255, 255, 255]);
        half.draws[0].reflection = [1.0, 0.5];
        let halved = probe_centre(&half).unwrap();
        assert!(
            (f32::from(halved[0]) / 255.0 - expect * 0.5).abs() < 0.04,
            "the multiplier halves it: {halved:?}"
        );
        // no probe: a black cube
        let none = probe_centre(&probe_scene(&[], [255, 255, 255, 255])).unwrap();
        assert!(none[0] < 4, "no probe, no reflection: {none:?}");
        // a dull mask (rgb 0) reflects nothing
        let dull = probe_centre(&probe_scene(&probes, [0, 0, 0, 255])).unwrap();
        assert!(dull[0] < 4, "no specular colour, no reflection: {dull:?}");
    }

    /// Pass 296: the draw reads the nearest of the area's probes (`scene::nearest_probe`), for its cube
    /// map as for its ambient. A red probe beside the draw and a green one far off: the draw shows red;
    /// with the probes' places swapped, green.
    #[test]
    fn a_character_reads_the_nearest_probe() {
        let red = [128, 0, 0, 255];
        let green = [0, 128, 0, 255];
        let near_red = probe_scene(
            &[
                (Vec3::new(-1.0, 0.0, 0.0), red),
                (Vec3::new(40.0, 0.0, 0.0), green),
            ],
            [255, 255, 255, 255],
        );
        let Some(a) = probe_centre(&near_red) else {
            return;
        };
        assert!(a[0] > 30 && a[1] < 4, "the near probe is red: {a:?}");
        let near_green = probe_scene(
            &[
                (Vec3::new(-1.0, 0.0, 0.0), green),
                (Vec3::new(40.0, 0.0, 0.0), red),
            ],
            [255, 255, 255, 255],
        );
        let b = probe_centre(&near_green).unwrap();
        assert!(b[1] > 30 && b[0] < 4, "the near probe is green: {b:?}");
    }

    #[test]
    fn a_character_blends_probe_reflections_at_the_midpoint() {
        let scene = probe_scene(
            &[(Vec3::NEG_X, [128, 0, 0, 255]), (Vec3::X, [0, 128, 0, 255])],
            [255; 4],
        );
        if let Some(pixel) = probe_centre(&scene) {
            assert!(
                pixel[0] > 15
                    && pixel[1] > 15
                    && (i16::from(pixel[0]) - i16::from(pixel[1])).abs() < 4,
                "midpoint: {pixel:?}"
            );
        }
    }

    #[test]
    fn moving_an_uploaded_draw_refreshes_its_probe_blend() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let scene = probe_scene(
            &[(Vec3::NEG_X, [255, 0, 0, 255]), (Vec3::X, [0, 255, 0, 255])],
            [255; 4],
        );
        let uploaded = renderer.upload(&gpu, &scene);
        let render = || {
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        renderer.set_transform(&gpu, &uploaded, 0, Mat4::from_translation(Vec3::X * -0.3));
        let left = render();
        renderer.set_transform(&gpu, &uploaded, 0, Mat4::from_translation(Vec3::X * 0.3));
        let right = render();
        assert!(
            left[0] > right[0] && left[1] < right[1],
            "{left:?} -> {right:?}"
        );
        renderer.set_nearest_character_probe(true);
        let nearest = render();
        assert!(
            nearest[0] < right[0] && nearest[1] > right[1],
            "{right:?} -> {nearest:?}"
        );
    }

    #[test]
    #[ignore = "manual controlled GPU timing"]
    fn measure_probe_transition_gpu_cost() {
        let gpu = headless().expect("GPU required");
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let timing = renderer
            .timing
            .as_ref()
            .expect("timestamp queries required");
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let scene = probe_scene(
            &[(Vec3::NEG_X, [255, 0, 0, 255]), (Vec3::X, [0, 255, 0, 255])],
            [255; 4],
        );
        let uploaded = renderer.upload(&gpu, &scene);
        let mut samples = [Vec::new(), Vec::new()];
        for i in 0..24 {
            let blend = matches!((i / 6) % 4, 1 | 2);
            renderer.set_nearest_character_probe(!blend);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 2048, 2048)
                .unwrap();
            let ms = timing.read(&gpu, false).unwrap().0;
            if i % 6 > 0 {
                samples[usize::from(blend)].push(ms);
            }
        }
        for (name, times) in [("nearest", &samples[0]), ("blend", &samples[1])] {
            eprintln!(
                "{name}: n={} mean_ms={:.4} samples={times:?}",
                times.len(),
                times.iter().sum::<f64>() / times.len() as f64
            );
        }
    }

    #[test]
    #[ignore = "manual controlled probe capture"]
    fn capture_probe_transition() {
        let gpu = headless().expect("Metal GPU required");
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let path = std::path::Path::new("target/facial-lighting/probe-transition");
        std::fs::create_dir_all(path).unwrap();
        for (name, x) in [("left", -0.25), ("middle", 0.0), ("right", 0.25)] {
            let mut scene = probe_scene(
                &[
                    (Vec3::new(-1.0 - x, 0.0, 0.0), [255, 0, 0, 255]),
                    (Vec3::new(1.0 - x, 0.0, 0.0), [0, 255, 0, 255]),
                ],
                [255; 4],
            );
            scene.draws[0].reflection = [1.0, 4.0];
            let uploaded = renderer.upload(&gpu, &scene);
            for (mode, nearest) in [("nearest", true), ("blended", false)] {
                renderer.set_nearest_character_probe(nearest);
                renderer
                    .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 2048, 2048)
                    .unwrap()
                    .save(path.join(format!("{name}-{mode}.png")))
                    .unwrap();
            }
        }
    }

    #[test]
    fn a_nearby_smaller_probe_still_reflects_on_the_character() {
        let mut scene = probe_scene(
            &[
                (Vec3::X * 40.0, [128, 0, 0, 255]),
                (Vec3::ZERO, [0, 128, 0, 255]),
            ],
            [255; 4],
        );
        let cube = scene.probes[1].cube.as_mut().unwrap();
        cube.size = 2;
        for face in &mut cube.faces {
            face.remove(0);
        }
        if let Some(pixel) = probe_centre(&scene) {
            assert!(
                pixel[1] > 30 && pixel[0] < 4,
                "near probe reflection: {pixel:?}"
            );
        }
    }

    #[test]
    fn probe_faces_retain_authored_levels_and_extend_incomplete_chains() {
        let levels = vec![[255, 0, 0, 255].repeat(16), [0, 255, 0, 255].repeat(4)];
        let exact = probe_face_level(4, &levels, 2).unwrap();
        assert!(matches!(exact, std::borrow::Cow::Borrowed(_)));
        assert_eq!(&*exact, levels[1]);
        assert_eq!(&*probe_face_level(4, &levels, 1).unwrap(), [0, 255, 0, 255]);
        assert!(probe_face_level(4, &[], 4).is_none());
    }

    /// Pass 296: specular colours above 1 (steel's `SpecularR` is 3 to 5). The baked mask holds
    /// `colour / gain` and the draw's gain (`Draw::reflection`) multiplies it back: a mask of 0.25 at
    /// gain 4 shines as a white mask at gain 1, where the clamped byte could not.
    #[test]
    fn a_specular_gain_restores_a_colour_above_one() {
        let probes = [(Vec3::new(-1.0, 0.0, 0.0), [64, 0, 0, 255])];
        let mut scene = probe_scene(&probes, [64, 64, 64, 255]);
        let Some(plain) = probe_centre(&scene) else {
            return;
        };
        scene.draws[0].reflection = [4.0, 1.0];
        let boosted = probe_centre(&scene).unwrap();
        let ratio = f32::from(boosted[0]) / f32::from(plain[0].max(1));
        assert!(
            (3.2..4.8).contains(&ratio),
            "a gain of 4 scales the specular by about 4: {plain:?} -> {boosted:?}"
        );
    }

    #[test]
    fn front_facing_triangle_is_drawn_and_back_facing_is_culled() {
        let Ok(gpu) = headless() else { return };
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let capture = |renderer: &Renderer, front| {
            let uploaded = renderer.upload(&gpu, &triangle_scene(front));
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
        };
        renderer.highlight_shoulder = Some(false);
        let front = capture(&renderer, true);
        assert_eq!(front.get_pixel(32, 32).0, [255; 4]);
        assert_eq!(front.get_pixel(2, 62).0, BACKGROUND);
        // White is mapped to 0.83 when the indoor shoulder is active.
        renderer.highlight_shoulder = Some(true);
        assert_eq!(
            capture(&renderer, true).get_pixel(32, 32).0,
            [212, 212, 212, 255]
        );
        let back = capture(&renderer, false);
        assert_eq!(
            back.get_pixel(32, 32).0,
            BACKGROUND,
            "back face was not culled"
        );
    }

    /// A block texture whose file has one level is uploaded with the levels made for it, as blocks,
    /// and the scene keeps no pixels once released.
    #[test]
    fn a_block_texture_uploads_its_blocks_and_made_levels() {
        let rgba = [30u8, 120, 210, 255].repeat(64);
        let file = render::dds_encode::encode_dxt1(8, 8, &rgba);
        let texture = crate::assets::decode_dds_bytes("flat", &file).unwrap();
        assert!(texture.rgba.is_empty(), "kept as blocks");
        let Ok(gpu) = headless() else {
            return;
        };
        if !gpu.block_compression() {
            return;
        }
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = Scene::new(vec![texture], Vec::new());
        let uploaded = renderer.upload(&gpu, &scene);
        let rows = uploaded.mem_rows();
        let count = |name: &str| rows.iter().find(|r| r.0 == name).map(|r| r.1);
        assert_eq!(count("# textures as blocks"), Some(1));
        // 8x8 has four levels: the file's 32 bytes (four 8-byte blocks), then 4x4, 2x2 and 1x1 as
        // one block each
        assert_eq!(count("gpu textures (blocks)"), Some(32 + 3 * 8));
        scene.release_cpu_copies();
        assert!(scene.textures[0].compressed.is_none());
    }

    #[test]
    fn odd_mips_cover_every_source_texel() {
        // Only the last texel is bright; 3 -> 1 and 5 -> 2 must retain it.
        let line = |values: &[u8]| values.iter().flat_map(|&v| [v, v, v, v]).collect::<Vec<_>>();
        assert_eq!(halve(3, 1, &line(&[0, 0, 255])).2, line(&[85]));
        assert_eq!(halve(1, 3, &line(&[0, 0, 255])).2, line(&[85]));
        assert_eq!(halve(5, 1, &line(&[0, 0, 0, 0, 250])).2, line(&[0, 100]));
        let mut image = vec![0; 3 * 3 * 4];
        image[32..36].fill(255);
        assert_eq!(halve(3, 3, &image).2, vec![28; 4]);
    }

    #[test]
    fn generated_levels_continue_the_last_authored_image_on_both_backends() {
        let format = render::dds::PixelFormat::Bc1;
        let block = |size, color: [u8; 4]| {
            let pixels = color.repeat((size * size) as usize);
            render::dds_encode::encode_blocks(format, size, size, &pixels)
        };
        let texture = Texture {
            name: "authored mip".into(),
            width: 8,
            height: 8,
            rgba: Vec::new(),
            compressed: Some(crate::scene::Compressed {
                format,
                mips: vec![block(8, [255, 0, 0, 255]), block(4, [0, 255, 0, 255])],
            }),
        };
        for bc in [true, false] {
            let chains = mip_chains(std::slice::from_ref(&texture), bc, &[false]);
            let levels = &chains[0];
            assert_eq!(levels.len(), if bc { 2 } else { 3 });
            for (w, h, data) in levels {
                let pixels = if bc {
                    render::dds::decode_block_mip(format, *w, *h, data)
                } else {
                    data.clone()
                };
                assert_eq!(pixels, [0, 255, 0, 255].repeat((w * h) as usize));
            }
        }
    }

    #[test]
    fn foliage_mips_preserve_attainable_coverage_and_colour() {
        // Three of sixteen source texels pass; averaging alone loses all three at 2x2.
        let mut rgba = [10, 20, 30, 0].repeat(16);
        for i in [0, 2, 8] {
            rgba[i * 4 + 3] = 255;
        }
        let tex = Texture {
            name: "foliage".into(),
            width: 4,
            height: 4,
            rgba,
            compressed: None,
        };
        let levels = foliage_levels(&tex);
        let first = &levels[0].2;
        assert_eq!(
            first.chunks_exact(4).filter(|p| p[3] >= 128).count(),
            0,
            "ties cannot be split and zero is closest to 3/16 coverage"
        );
        assert!(first.chunks_exact(4).all(|p| p[..3] == [10, 20, 30]));

        // Four source texels pass, with two sharing a cell. The closest attainable
        // coverage is one of four lower-level texels, rather than three.
        let mut tex = tex;
        tex.rgba[4 + 3] = 255;
        let levels = foliage_levels(&tex);
        assert_eq!(
            levels[0].2.chunks_exact(4).filter(|p| p[3] >= 128).count(),
            1
        );
    }

    #[test]
    fn foliage_mips_decode_and_adjust_authored_compressed_levels() {
        let format = render::dds::PixelFormat::Bc3;
        let base = [50, 60, 70, 255].repeat(64);
        let lower = [40, 30, 20, 64].repeat(16);
        let tex = Texture {
            name: "compressed foliage".into(),
            width: 8,
            height: 8,
            rgba: Vec::new(),
            compressed: Some(crate::scene::Compressed {
                format,
                mips: vec![
                    render::dds_encode::encode_blocks(format, 8, 8, &base),
                    render::dds_encode::encode_blocks(format, 4, 4, &lower),
                ],
            }),
        };
        let levels = foliage_levels(&tex);
        assert_eq!(levels.len(), 3);
        assert!(levels
            .iter()
            .all(|(_, _, pixels)| pixels.chunks_exact(4).all(|p| p[3] >= 128)));
        assert_eq!(
            &levels[0].2[..3],
            &render::dds::decode_block_mip(format, 4, 4, &tex.compressed.as_ref().unwrap().mips[1])
                [..3]
        );
    }

    #[test]
    fn mip_levels_average_2x2_texels_down_to_1x1() {
        // A 4x2 image: the left half is red 0, the right half red 200.
        let mut rgba = Vec::new();
        for _ in 0..2 {
            for x in 0..4 {
                let r = if x < 2 { 0 } else { 200 };
                rgba.extend_from_slice(&[r, 0, 0, 255]);
            }
        }
        let levels = mip_levels(4, 2, &rgba);
        let sizes: Vec<(u32, u32)> = levels.iter().map(|(w, h, _)| (*w, *h)).collect();
        assert_eq!(sizes, vec![(2, 1), (1, 1)]);
        assert_eq!(levels[0].2, vec![0, 0, 0, 255, 200, 0, 0, 255]);
        assert_eq!(levels[1].2, vec![100, 0, 0, 255]);
        assert!(mip_levels(1, 1, &[1, 2, 3, 4]).is_empty());
    }

    #[test]
    fn authored_curve_applies_to_main_view_and_not_offscreen() {
        let Ok(gpu) = headless() else { return };
        let was_enabled = crate::gamma::frame_buffer_effects();
        crate::gamma::set_frame_buffer_effects(true);
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        scene.colour_curve = Some(std::sync::Arc::new([[1.0, 0.0, 0.0, 0.0]; 256]));
        let uploaded = renderer.upload(&gpu, &scene);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let view = renderer
            .render_main_offscreen_with(&gpu, &uploaded, camera.view_proj(1.0), 64, 64, &mut |_| {})
            .unwrap();
        let picture = renderer
            .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
            .unwrap();
        assert_eq!(&view.get_pixel(32, 32).0[..3], &[255, 0, 0]);
        assert_ne!(picture.get_pixel(32, 32), view.get_pixel(32, 32));
        crate::gamma::set_frame_buffer_effects(false);
        let disabled = renderer
            .render_main_offscreen_with(&gpu, &uploaded, camera.view_proj(1.0), 64, 64, &mut |_| {})
            .unwrap();
        crate::gamma::set_frame_buffer_effects(was_enabled);
        assert_eq!(disabled.get_pixel(32, 32), picture.get_pixel(32, 32));
    }

    #[test]
    fn main_view_capture_applies_the_scene_grade() {
        let Ok(gpu) = headless() else { return };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let uploaded = renderer.upload(&gpu, &triangle_scene(true));
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        // A constant red output makes the window's colour pass easy to detect.
        renderer.set_colour_matrix(Some([[0.0, 0.0, 0.0, 1.0], [0.0; 4], [0.0; 4]]));
        let view = renderer
            .render_main_offscreen_with(&gpu, &uploaded, camera.view_proj(1.0), 64, 64, &mut |_| {})
            .unwrap();
        let picture = renderer
            .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
            .unwrap();
        assert_eq!(&view.get_pixel(32, 32).0[..3], &[255, 0, 0]);
        assert_ne!(picture.get_pixel(32, 32), view.get_pixel(32, 32));
    }

    #[test]
    fn offscreen_picture_is_drawn_while_a_depth_of_field_is_set() {
        // A cutscene's depth of field is set for the whole renderer; a portrait (a 32 x 32 picture)
        // is drawn meanwhile. The field's frame size (64 x 64 here) is not the picture's, and the
        // picture must not go through the field's pass (a wgpu validation error, a panic).
        let Some(gpu) = headless().ok() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let uploaded = renderer.upload(&gpu, &triangle_scene(true));
        renderer.set_dof(Some(crate::dof::DofParams {
            focus: 3.0,
            focal_radius: 0.5,
            near_fade: 0.5,
            far_fade: 0.5,
            max_blur: 2.0,
            size: (64, 64),
        }));
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let image = renderer
            .render_offscreen_cleared(
                &gpu,
                &uploaded,
                camera.view_proj(1.0),
                32,
                32,
                CLEAR_COLOR,
                &mut |_| {},
            )
            .expect("render");
        assert_eq!(image.dimensions(), (32, 32));
    }

    /// A cube around the eye with the sky shader's surface, lit by the brc000d atmosphere.
    fn sky_scene(eye: Vec3) -> Scene {
        let p = |x: f32, y: f32, z: f32| Vertex {
            position: [x * 10.0, y * 10.0, z * 10.0],
            tangent: [0.0; 4],
            ..Vertex::default()
        };
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for axis in 0..3 {
            for sign in [-1.0f32, 1.0] {
                let corner = |a: f32, b: f32| {
                    let mut v = [0.0f32; 3];
                    v[axis] = sign;
                    v[(axis + 1) % 3] = a;
                    v[(axis + 2) % 3] = b;
                    p(v[0], v[1], v[2])
                };
                let base = vertices.len() as u16;
                vertices.extend([
                    corner(-1.0, -1.0),
                    corner(1.0, -1.0),
                    corner(1.0, 1.0),
                    corner(-1.0, 1.0),
                ]);
                indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
            }
        }
        let draw = Draw {
            transform: Mat4::from_translation(eye),
            vertices,
            indices,
            diffuse: WHITE_TEXTURE,
            lightmap: None,
            lit: false,
            material: "sky".into(),
            influences: None,
            cutout: false,
            fade: false,
            keep_near: false,
            plant_wind: [0.0; 4],
            terrain: false,
            terrain_blend: None,
            surface: Surface::SkyShader,
            water: WaterParams::default(),
            eye: [0.0; 4],
            falloff: crate::scene::DEFAULT_FALLOFF,
            reflection: crate::scene::DEFAULT_REFLECTION,
            cast_shadow: true,
            receive_shadow: true,
            normal: None,
            specular: None,
            relief: None,
            emissive: None,
        };
        let mut scene = Scene::new(fallback_textures(), vec![draw]);
        scene.lighting = Lighting {
            sky: crate::sky::tests_support::brc000d(),
            ..Lighting::default()
        };
        scene
    }

    #[test]
    fn the_sky_stays_behind_geometry_beyond_its_dome() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        // Assert raw material values before the indoor highlight curve.
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        renderer.highlight_shoulder = Some(false);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let mut scene = sky_scene(camera.eye);
        let mut landmark = triangle_scene(true).draws.remove(0);
        landmark.transform = Mat4::from_translation(Vec3::new(20.0, 0.0, 0.0));
        scene.draws.push(landmark);
        let uploaded = renderer.upload(&gpu, &scene);
        let image = renderer
            .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
            .expect("render");
        assert_eq!(image.get_pixel(32, 32).0, [255, 255, 255, 255]);
    }

    /// Pass 253: the sky shader of `shader.wgsl` is the CPU mirror of `sky.psh` (`sky::sky_colour`),
    /// which the interpreted bytecode confirms (`the_pixel_formula_matches_the_interpreted_bytecode`).
    /// A cube around the eye is drawn with the sky surface and the centre pixel read back in four
    /// directions, away from the sun and its disc.
    #[test]
    fn the_sky_shader_matches_the_cpu_mirror() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        for (yaw, elevation) in [
            (90.0f32, 18.0f32),
            (180.0, 5.0),
            (270.0, 60.0),
            (135.0, 35.0),
        ] {
            let camera = Camera::orbit(Vec3::ZERO, yaw, -elevation, 3.0, 1.0);
            let scene = sky_scene(camera.eye);
            let uploaded = renderer.upload(&gpu, &scene);
            let image = renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .expect("render");
            let got = image.get_pixel(32, 32).0;
            let want = crate::sky::sky_colour(&scene.lighting.sky, camera.forward(), Vec4::ZERO);
            for k in 0..3 {
                let w = (want[k] * 255.0).round();
                assert!(
                    (f32::from(got[k]) - w).abs() <= 4.0,
                    "yaw {yaw} elevation {elevation}: pixel {got:?} against {:?}",
                    want * 255.0
                );
            }
        }
    }

    /// Pass 253: the cloud shader of `shader.wgsl` is `sky::cloud_colour`, which the interpreted
    /// bytecode confirms. A cube around the eye is drawn with the cloud surface and three 1 x 1
    /// textures (the red channels 0.9, 0.8 and 0.7), and the centre pixel of a 65 x 65 image, which
    /// looks along the ray through the cube's +X face, is read back over a known clear colour.
    #[test]
    fn the_cloud_shader_matches_the_cpu_mirror() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, -20.0, 3.0, 1.0);
        let mut scene = sky_scene(camera.eye);
        let texel = |name: &str, r: u8| Texture {
            name: name.into(),
            width: 1,
            height: 1,
            rgba: vec![r, 0, 0, 255],
            compressed: None,
        };
        scene.textures.push(texel("a", 230));
        scene.textures.push(texel("b", 204));
        scene.textures.push(texel("c", 179));
        let draw = &mut scene.draws[0];
        draw.surface = Surface::Clouds;
        draw.diffuse = scene.textures.len() - 3;
        draw.normal = Some(scene.textures.len() - 2);
        draw.specular = Some(scene.textures.len() - 1);
        for v in &mut draw.vertices {
            v.uv0 = [0.3, 0.7];
        }
        let uploaded = renderer.upload(&gpu, &scene);
        let clear = wgpu::Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let image = renderer
            .render_offscreen_cleared(
                &gpu,
                &uploaded,
                camera.view_proj(1.0),
                65,
                65,
                clear,
                &mut |_| {},
            )
            .expect("render");
        let got = image.get_pixel(32, 32).0;
        let forward = camera.forward();
        let local = forward * (10.0 / forward.x);
        let want = crate::sky::cloud_colour(
            &scene.lighting.sky,
            local,
            [230.0 / 255.0, 0.8, 179.0 / 255.0],
        );
        // A cloud that is there (so the check is not of two zeros). Over black, the blended pixel is
        // colour times alpha.
        assert!(want.w > 0.3 && want.w < 1.0, "alpha {}", want.w);
        for k in 0..3 {
            let w = want[k] * want.w * 255.0;
            assert!(
                (f32::from(got[k]) - w).abs() <= 4.0,
                "pixel {got:?} against {:?} alpha {}",
                want * 255.0,
                want.w
            );
        }
    }

    #[test]
    fn foliage_backlight_is_limited_to_sunlit_generated_leaves() {
        let Ok(gpu) = headless() else {
            return;
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let pixel = |cutout: bool, fade: bool, keep_near: bool, sun: Vec3, enabled: bool| {
            let mut scene = triangle_scene(true);
            scene.draws[0].lit = true;
            scene.draws[0].cutout = cutout;
            scene.draws[0].fade = fade;
            scene.draws[0].keep_near = keep_near;
            for v in &mut scene.draws[0].vertices {
                v.normal = [1.0, 0.0, 0.0];
            }
            scene.lighting.sun_to = sun;
            scene.lighting.sun_color = Vec3::splat(0.8);
            let uploaded = renderer.upload(&gpu, &scene);
            renderer.set_foliage_backlight(enabled);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        let off = pixel(true, true, true, Vec3::X, false);
        let on = pixel(true, true, true, Vec3::X, true);
        assert!(on[1] > off[1], "foliage {off:?} -> {on:?}");
        for (cutout, fade, keep_near, sun) in [
            (false, false, false, Vec3::X), // bark
            (true, true, false, Vec3::X),   // billboard can contain trunk
            (true, true, true, Vec3::ZERO), // no sun
        ] {
            assert_eq!(
                pixel(cutout, fade, keep_near, sun, false),
                pixel(cutout, fade, keep_near, sun, true)
            );
        }
    }

    #[test]
    fn wrinkle_darkens_only_compressed_cinematic_skin() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        for vertex in &mut scene.draws[0].vertices {
            vertex.normal = [-1.0, 0.0, 0.0];
        }
        scene.draws[0].lit = true;
        scene.draws[0].surface = Surface::Wrinkle;
        scene.draws[0].influences = Some(vec![
            crate::scene::Influence {
                joints: [0; 4],
                weights: [1.0, 0.0, 0.0, 0.0]
            };
            3
        ]);
        scene.palette = vec![Mat4::IDENTITY];
        let rigid = renderer.upload(&gpu, &scene);
        scene.palette[0] = Mat4::from_scale(Vec3::new(1.0, 0.65, 1.0));
        let compressed = renderer.upload(&gpu, &scene);
        scene.draws[0].surface = Surface::Opaque;
        let other = renderer.upload(&gpu, &scene);
        let pixel = |scene: &GpuScene, cinematic: bool| {
            renderer.set_cinematic_lighting(cinematic);
            let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 2.0, 1.0);
            renderer
                .render_offscreen(&gpu, scene, camera.view_proj(1.0), 64, 64)
                .expect("render")
                .get_pixel(32, 32)
                .0
        };
        assert_eq!(pixel(&rigid, false), pixel(&rigid, true));
        let before = pixel(&compressed, false);
        let after = pixel(&compressed, true);
        assert!(after[0] < before[0], "compressed {before:?} -> {after:?}");
        assert_eq!(pixel(&other, false), pixel(&other, true));
    }

    #[test]
    fn skin_scatter_is_close_cinematic_and_skin_only() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        renderer.skin_scatter.set(true);
        let mut scene = triangle_scene(true);
        scene.lighting.probe = Some([Mat4::ZERO; 3]);
        scene.lighting.sun_to = Vec3::Z;
        scene.lighting.char_sun_color = Vec3::ONE;
        scene.lighting.ambient = Vec3::splat(0.1);
        for v in &mut scene.draws[0].vertices {
            v.normal = [-1.0, 0.0, 0.0];
        }
        scene.draws[0].lit = true;
        scene.draws[0].surface = Surface::Skin;
        let skin = renderer.upload(&gpu, &scene);
        scene.draws[0].surface = Surface::Opaque;
        let other = renderer.upload(&gpu, &scene);
        scene.draws[0].surface = Surface::Skin;
        scene.lighting.probe = None;
        let no_probe = renderer.upload(&gpu, &scene);
        let pixel = |scene: &GpuScene, distance: f32, cinematic: bool| {
            renderer.set_cinematic_lighting(cinematic);
            let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, distance, 1.0);
            renderer
                .render_offscreen(&gpu, scene, camera.view_proj(1.0), 64, 64)
                .expect("render")
                .get_pixel(32, 32)
                .0
        };
        let skin_plain = pixel(&skin, 2.0, false);
        let skin_cinematic = pixel(&skin, 2.0, true);
        assert!(
            skin_cinematic[0] > skin_plain[0],
            "{skin_plain:?} -> {skin_cinematic:?}"
        );
        assert!(skin_cinematic[0] - skin_plain[0] > skin_cinematic[2] - skin_plain[2]);
        assert_eq!(pixel(&other, 2.0, false), pixel(&other, 2.0, true));
        assert_eq!(pixel(&skin, 5.0, false), pixel(&skin, 5.0, true));
        renderer.skin_scatter.set(false);
        assert_eq!(pixel(&skin, 2.0, false), pixel(&skin, 2.0, true));
        renderer.set_dialogue_lighting(true);
        assert!(pixel(&skin, 2.0, true)[0] > skin_plain[0]);
        assert_eq!(pixel(&other, 2.0, true), pixel(&other, 2.0, false));
        let wide_plain = pixel(&skin, 5.0, false);
        let wide_dialogue = pixel(&skin, 5.0, true);
        assert!(
            wide_dialogue[0] > wide_plain[0],
            "wide {wide_plain:?} -> {wide_dialogue:?}"
        );
        let fallback_plain = pixel(&no_probe, 2.0, false);
        let fallback_dialogue = pixel(&no_probe, 2.0, true);
        assert!(fallback_dialogue[0] > fallback_plain[0], "no probe {fallback_plain:?} -> {fallback_dialogue:?}");
        renderer.diagnostic_no_dialogue_scatter.set(true);
        assert_eq!(pixel(&skin, 2.0, true), skin_plain);
        renderer.set_dialogue_lighting(false);
        assert_eq!(pixel(&skin, 2.0, true), skin_plain);
        renderer.skin_scatter.set(true);
        assert_eq!(pixel(&skin, 2.0, true), skin_cinematic);
    }

    #[test]
    fn face_concavity_is_smoothed_and_scales_in_inverse_metres() {
        let make = |scale: f32| {
            [(-1.0f32, -1.0f32), (1.0, -1.0), (0.0, 1.0)]
                .into_iter()
                .map(|(y, z)| Vertex {
                    position: [0.0, y * scale, z * scale],
                    normal: Vec3::new(-1.0, -y, -z).normalize().to_array(),
                    ..Vertex::default()
                })
                .collect::<Vec<_>>()
        };
        let mut small = make(0.1);
        let mut large = make(0.2);
        face_concavity(&mut small, &[0, 1, 2]);
        face_concavity(&mut large, &[0, 1, 2]);
        for (a, b) in small.iter().zip(&large) {
            assert!(a.uv1[0] > 0.0);
            assert!((a.uv1[0] - 2.0 * b.uv1[0]).abs() < 1e-5);
        }
        let mut degenerate = vec![Vertex::default(); 3];
        face_concavity(&mut degenerate, &[0, 1, 2, 0, 1, u16::MAX]);
        assert!(degenerate.iter().all(|v| v.uv1[0] == 0.0));
    }

    #[test]
    fn face_indirect_shadows_only_dim_near_skin_indirect_light() {
        let Ok(gpu) = headless() else {
            return;
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let mut scene = triangle_scene(true);
        scene.draws[0].lit = true;
        scene.draws[0].surface = Surface::Skin;
        for vertex in &mut scene.draws[0].vertices {
            vertex.normal = [0.0, 0.0, -1.0];
        }
        scene.lighting.probe = Some([Mat4::ZERO; 3]);
        scene.lighting.ambient = Vec3::splat(0.5);
        scene.lighting.char_sun_color = Vec3::ZERO;
        let sample = |scene: &Scene, distance: f32, enabled: bool| {
            renderer.set_face_indirect_shadows(enabled);
            let uploaded = renderer.upload(&gpu, scene);
            let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, distance, 1.0);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .expect("render")
                .get_pixel(32, 32)
                .0
        };
        let off = sample(&scene, 2.0, false);
        let on = sample(&scene, 2.0, true);
        assert!(on[0] < off[0], "indirect light: {off:?} -> {on:?}");
        assert_eq!(sample(&scene, 5.0, false), sample(&scene, 5.0, true));
        // Curving the geometric normals inward should darken a socket-like concavity; reversing
        // the curvature should not. Scale the triangle to a face-sized patch in world units.
        for vertex in &mut scene.draws[0].vertices {
            vertex.position[1] *= 0.1;
            vertex.position[2] *= 0.1;
            vertex.normal = [-1.0, -vertex.position[1] * 8.0, -vertex.position[2] * 8.0];
        }
        let concave_off = sample(&scene, 0.3, false);
        let concave_on = sample(&scene, 0.3, true);
        assert!(
            concave_on[0] < concave_off[0],
            "concavity: {concave_off:?} -> {concave_on:?}"
        );
        for vertex in &mut scene.draws[0].vertices {
            vertex.normal[1] *= -1.0;
            vertex.normal[2] *= -1.0;
        }
        let convex_off = sample(&scene, 0.3, false);
        let convex_on = sample(&scene, 0.3, true);
        assert!(
            convex_off[0].abs_diff(convex_on[0]) <= 1,
            "convex: {convex_off:?} -> {convex_on:?}"
        );
        // Restore a larger patch for the remaining checks.
        for vertex in &mut scene.draws[0].vertices {
            vertex.position[1] *= 10.0;
            vertex.position[2] *= 10.0;
            vertex.normal = [0.0, 0.0, -1.0];
        }
        scene.draws[0].surface = Surface::Opaque;
        assert_eq!(sample(&scene, 2.0, false), sample(&scene, 2.0, true));
        scene.draws[0].surface = Surface::Skin;
        scene.lighting.ambient = Vec3::ZERO;
        scene.lighting.sun_to = -Vec3::Z;
        scene.lighting.char_sun_color = Vec3::splat(0.5);
        assert_eq!(sample(&scene, 2.0, false), sample(&scene, 2.0, true));
    }

    #[test]
    fn skin_shading_uses_the_equipment_mask_and_softens_only_lit_skin() {
        let Ok(gpu) = headless() else { return };
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        renderer.skin_shading = true;
        let mut scene = triangle_scene(true);
        scene.draws[0].lit = true;
        for vertex in &mut scene.draws[0].vertices {
            vertex.normal = [-1.0, 0.0, 0.0];
        }
        scene.lighting.probe = Some([Mat4::ZERO; 3]);
        scene.lighting.sun_to = Vec3::new(0.13, 0.0, 1.0).normalize();
        scene.lighting.char_sun_color = Vec3::splat(0.8);
        let mask = scene.textures.len();
        scene.textures.push(Texture {
            name: "mixed equipment skin mask".into(),
            width: 1,
            height: 1,
            rgba: vec![255, 255, 255, 0],
            compressed: None,
        });
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let capture = |renderer: &Renderer, scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        let garment = capture(&renderer, &scene);
        scene.equipment_skin_masks.insert("test".into(), mask);
        assert_eq!(capture(&renderer, &scene), garment);
        scene.textures[mask].rgba[3] = 255;
        let skin = capture(&renderer, &scene);
        assert!(
            skin[0].saturating_sub(garment[0]) > 6 && skin[0] > skin[1],
            "{skin:?}, {garment:?}"
        );
        scene.draws[0].surface = Surface::SkinWrinkle;
        scene.equipment_skin_masks.clear();
        assert_eq!(capture(&renderer, &scene), skin);
        scene.lighting.char_sun_color = Vec3::ZERO;
        assert_eq!(capture(&renderer, &scene), garment, "skin emits no light in darkness");
        renderer.skin_shading = false;
        scene.lighting.char_sun_color = Vec3::splat(0.8);
        assert_eq!(capture(&renderer, &scene), garment);
    }

    #[test]
    fn skin_shading_keeps_the_probed_character_sun_shadow_response() {
        let Ok(gpu) = headless() else { return };
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        renderer.skin_shading = true;
        let mut scene = triangle_scene(true);
        let sun = Vec3::new(-1.0, -0.35, 0.10).normalize();
        scene.draws[0].lit = true;
        scene.draws[0].cast_shadow = false;
        scene.draws[0].surface = Surface::Skin;
        for vertex in &mut scene.draws[0].vertices {
            vertex.normal = (-Vec3::X).to_array();
        }
        scene.lighting.probe = Some([Mat4::ZERO; 3]);
        scene.lighting.sun_to = sun;
        scene.lighting.char_sun_color = Vec3::splat(0.6);
        scene.lighting.sun_color = scene.lighting.char_sun_color;

        let mut caster = scene.draws[0].clone();
        caster.surface = Surface::Opaque;
        caster.transform = Mat4::from_translation(sun) * Mat4::from_scale(Vec3::splat(0.14));
        caster.cast_shadow = true;
        scene.draws.push(caster);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 4.0, 1.0);
        let capture = |renderer: &Renderer, scene: &Scene| {
            let uploaded = renderer.upload(&gpu, scene);
            renderer.render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 65, 65)
                .unwrap().get_pixel(32, 32).0
        };

        renderer.shadows.enabled = false;
        let without = capture(&renderer, &scene);
        renderer.shadows.enabled = true;
        let with = capture(&renderer, &scene);
        assert_ne!(without, BACKGROUND);
        assert_eq!(without, with);
    }

    #[test]
    fn empty_scene_renders_background() {
        let Some(image) = render(&Scene::new(fallback_textures(), Vec::new())) else {
            return;
        };
        assert!(image.pixels().all(|p| p.0 == BACKGROUND));
    }

    #[test]
    fn an_area_with_bloom_adds_its_glow_to_the_frame() {
        let mut scene = Scene::new(fallback_textures(), Vec::new());
        scene.lighting.bloom = Some(crate::bloom::BloomParams::default());
        let Some(image) = render(&scene) else {
            return;
        };
        // An even frame blurs to itself: out = c + c * k * k * GlowIntensity, k = (lum(c) + 0.5) * 1.5.
        let c = BACKGROUND.map(|v| f32::from(v) / 255.0);
        let k = ((0.2125 * c[0] + 0.7154 * c[1] + 0.0721 * c[2]) + 0.5) * 1.5;
        let want: Vec<f32> = c[..3]
            .iter()
            .map(|v| (v + v * k * k * 0.25) * 255.0)
            .collect();
        let got = image.get_pixel(32, 32).0;
        for i in 0..3 {
            assert!(
                (f32::from(got[i]) - want[i]).abs() <= 1.5,
                "{got:?} against {want:?}"
            );
        }
    }

    #[test]
    fn depth_of_field_keeps_the_area_bloom() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let mut renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        renderer.bloom_enabled = true;
        let mut scene = triangle_scene(true);
        let no_bloom = renderer.upload(&gpu, &scene);
        scene.lighting.bloom = Some(crate::bloom::BloomParams::default());
        let with_bloom = renderer.upload(&gpu, &scene);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let view_proj = camera.view_proj(1.0);
        let size = (64, 64);
        let depth = target_view(
            &gpu,
            size,
            DEPTH_FORMAT,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let render = |scene: &GpuScene| {
            renderer
                .read_frame(&gpu, size.0, size.1, |color| {
                    renderer.draw_cleared(&gpu, scene, color, &depth, view_proj, CLEAR_COLOR, size);
                })
                .unwrap()
        };
        let sharp_with_bloom = render(&with_bloom);
        renderer.set_dof(Some(crate::dof::DofParams {
            focus: 0.1,
            focal_radius: 0.0,
            near_fade: 0.5,
            far_fade: 0.5,
            max_blur: 1.0,
            size,
        }));
        let blurred_without_bloom = render(&no_bloom);
        let blurred_with_bloom = render(&with_bloom);

        // The far triangle is blurred in both captures, but the bloom still lifts the
        // uniform background away from its edges.
        assert_ne!(blurred_with_bloom, sharp_with_bloom);
        assert!(blurred_with_bloom.get_pixel(0, 0)[0] > blurred_without_bloom.get_pixel(0, 0)[0]);
    }

    #[test]
    fn point_lights_are_the_nearest_when_there_are_too_many() {
        let light = |x: f32| PointLightSource {
            position: Vec3::new(x, 0.0, 0.0),
            color: Vec3::ONE,
            radius: 5.0,
            characters_only: false,
            is_static: true,
            owner: 0,
            priority: 0,
        };
        let scene: Vec<PointLightSource> = (0..MAX_POINT_LIGHTS)
            .map(|i| light(i as f32 * 10.0))
            .collect();
        let effects = [
            light(-1.0),
            light(-2.0),
            light(-3.0),
            light(-4.0),
            light(-5.0),
        ];
        let nearest = |all: &[PointLightSource]| -> Vec<f32> {
            frame_lights(all, &vec![false; all.len()], Vec3::ZERO)
                .iter()
                .map(|&i| all[i].position.x)
                .collect()
        };
        // Few lights: all of them, in order.
        assert_eq!(
            nearest(&[scene[0], scene[1], effects[0]]),
            [0.0, 10.0, -1.0]
        );
        // Too many: the nearest to the eye, so the effects next to it are kept.
        let all: Vec<PointLightSource> = scene.iter().chain(&effects).copied().collect();
        let kept = nearest(&all);
        assert_eq!(kept.len(), MAX_POINT_LIGHTS);
        // The scene's light at the eye is nearest, then the effects by distance.
        assert_eq!(kept[0], 0.0);
        assert_eq!(kept[1], -1.0);
        assert_eq!(kept[5], -5.0);
    }

    #[test]
    fn a_wall_far_from_the_eye_keeps_the_lights_it_picked() {
        let light = |x: f32| PointLightSource {
            position: Vec3::new(x, 0.0, 0.0),
            color: Vec3::ONE,
            radius: 5.0,
            characters_only: false,
            is_static: true,
            owner: 0,
            priority: 0,
        };
        // Slot_7's lair: its draws pick 188 lights. More torches at the eye than fit, and the wall's
        // lamps 100 m away.
        let n = MAX_POINT_LIGHTS + 6;
        let mut all: Vec<PointLightSource> = (0..n).map(|i| light(i as f32 * 0.1)).collect();
        all.extend([light(100.0), light(101.0), light(140.0)]);
        let pick = pick_lights(&all, Vec3::new(100.5, 0.0, 0.0), 1.0, 0, 3, false);
        assert_eq!(pick, [None, Some(n), Some(n + 1), None]);
        let mut picked = vec![false; all.len()];
        picked[n] = true;
        picked[n + 1] = true;
        let order = frame_lights(&all, &picked, Vec3::ZERO);
        assert_eq!(order.len(), MAX_POINT_LIGHTS);
        assert_eq!(&order[..3], [n, n + 1, 0]);
    }

    /// A lit triangle facing the camera (no light probe, so the plain lit branch of `shader.wgsl`), its
    /// centre pixel with the point lights `points` and the object tag `tag` on the draw. None without a GPU.
    fn lit_centre(points: &[PointLightSource], tag: u32) -> Option<[u8; 4]> {
        let gpu = match headless() {
            Ok(gpu) => gpu,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return None;
            }
        };
        let mut scene = triangle_scene(true);
        for v in &mut scene.draws[0].vertices {
            v.normal = [-1.0, 0.0, 0.0];
        }
        scene.draws[0].lit = true;
        scene.points = points.to_vec();
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let uploaded = renderer.upload(&gpu, &scene);
        renderer.set_light_tag(&gpu, &uploaded, 0, tag);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        Some(
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .expect("render")
                .get_pixel(32, 32)
                .0,
        )
    }

    #[test]
    fn the_character_rig_is_kept_when_there_are_too_many_lights() {
        let light = |x: f32, characters_only: bool| PointLightSource {
            position: Vec3::new(x, 0.0, 0.0),
            color: Vec3::ONE,
            radius: if characters_only { 2000.0 } else { 5.0 },
            characters_only,
            is_static: true,
            owner: 0,
            priority: 0,
        };
        // The rig lights stand far from the eye (Slot_7's lair: radius 2000), behind more torches than fit.
        let mut scene: Vec<PointLightSource> = (0..MAX_POINT_LIGHTS + 6)
            .map(|i| light(i as f32, false))
            .collect();
        scene.push(light(500.0, true));
        let kept = frame_lights(&scene, &vec![false; scene.len()], Vec3::ZERO);
        assert_eq!(kept.len(), MAX_POINT_LIGHTS);
        assert!(
            kept.iter().any(|&i| scene[i].characters_only),
            "the rig light is dropped"
        );
    }

    #[test]
    fn a_character_takes_the_rig_lights_not_the_torch_beside_it() {
        let light = |x: f32, radius: f32, characters_only: bool| PointLightSource {
            position: Vec3::new(x, 0.0, 0.0),
            color: Vec3::ONE,
            radius,
            characters_only,
            is_static: true,
            owner: 0,
            priority: 0,
        };
        let points = [
            light(0.5, 4.0, false),
            light(40.0, 2000.0, true),
            light(10.0, 2000.0, true),
            light(20.0, 2000.0, true),
            light(30.0, 2000.0, true),
        ];
        // The three rig lights that reach furthest past the character; the torch is not its category.
        assert_eq!(
            select_lights_for(&points, Vec3::ZERO, 1.0, 7, 3, true),
            0b11100
        );
        // Anything else takes the torch and no rig light.
        assert_eq!(
            select_lights_for(&points, Vec3::ZERO, 1.0, 7, 3, false),
            0b00001
        );
    }

    /// A dim white point light one metre in front of the triangle's centre.
    fn dim_light(characters_only: bool, is_static: bool, owner: u32) -> PointLightSource {
        PointLightSource {
            position: Vec3::new(-1.0, 0.0, 0.0),
            color: Vec3::splat(0.04),
            radius: 5.0,
            characters_only,
            is_static,
            owner,
            priority: 0,
        }
    }

    #[test]
    fn placed_lights_use_the_shared_flicker_without_touching_effect_lights() {
        let params = crate::scene::LightFlickerParams {
            amplitude: 0.3,
            period: 0.1,
            period_delta: 0.02,
        };
        let original = dim_light(false, true, 0);
        let mut state = (None, vec![crate::scene::LightFlicker::new(123)]);
        let mut source = [original, dim_light(false, false, 1)];
        modulate_placed_lights(&mut source[..1], &[params], &mut state, 0.0);
        assert_eq!(source[0].color, original.color);
        let mut effect = crate::scene::LightFlicker::new(123);
        effect.update(0.0, params);
        let factor = effect.update(0.05, params);
        modulate_placed_lights(&mut source[..1], &[params], &mut state, 0.05);
        assert!((source[0].color - original.color * factor).length() < 1e-6);
        assert_eq!(source[1], dim_light(false, false, 1));
    }

    #[test]
    fn placed_flicker_changes_the_rendered_light() {
        let Ok(gpu) = headless() else {
            return;
        };
        let mut scene = triangle_scene(true);
        scene.textures.push(Texture {
            name: "black-lightmap".into(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
            compressed: None,
        });
        for vertex in &mut scene.draws[0].vertices {
            vertex.normal = [-1.0, 0.0, 0.0];
        }
        scene.draws[0].lightmap = Some(scene.textures.len() - 1);
        scene.points = vec![PointLightSource {
            color: Vec3::splat(0.5),
            ..dim_light(false, true, 0)
        }];
        scene.point_flicker = vec![crate::scene::LightFlickerParams {
            amplitude: 0.8,
            period: 0.1,
            period_delta: 0.0,
        }];
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let uploaded = renderer.upload(&gpu, &scene);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let capture = |time| {
            renderer.set_animation_time(Some(time));
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .unwrap()
                .get_pixel(32, 32)
                .0
        };
        let first = capture(0.0);
        let next = capture(0.05);
        assert_ne!(
            first, next,
            "the authored modulator must reach the rendered scene"
        );
    }

    /// A triangle facing the camera with a black lightmap, so that what it shows is the point lights
    /// `points` alone: a room piece (`terrain` false) or a terrain piece (`terrain` true). None without a GPU.
    fn lightmapped_centre(points: &[PointLightSource], terrain: bool) -> Option<[u8; 4]> {
        let gpu = headless().ok()?;
        let mut scene = triangle_scene(true);
        scene.textures.push(Texture {
            name: "black lightmap".into(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
            compressed: None,
        });
        for v in &mut scene.draws[0].vertices {
            v.normal = [-1.0, 0.0, 0.0];
        }
        scene.draws[0].lightmap = Some(scene.textures.len() - 1);
        scene.draws[0].terrain = terrain;
        scene.points = points.to_vec();
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let uploaded = renderer.upload(&gpu, &scene);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        Some(
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                .expect("render")
                .get_pixel(32, 32)
                .0,
        )
    }

    #[test]
    fn local_shadow_ranking_prefers_a_near_central_fixture_and_has_hysteresis() {
        let fixture = PointLightSource {
            position: Vec3::new(0.0, 0.0, 0.5),
            color: Vec3::ONE,
            radius: 2.0,
            ..dim_light(false, true, 0)
        };
        let bounce = PointLightSource {
            position: Vec3::new(4.0, 0.0, 0.5),
            color: Vec3::ONE,
            radius: 15.0,
            ..fixture
        };
        let view = Some(Mat4::IDENTITY);
        let frustum = Frustum::new(Mat4::IDENTITY);
        assert!(frustum.intersects_sphere(bounce.position, bounce.radius));
        let offscreen_fixture = PointLightSource {
            position: Vec3::new(10.0, 0.0, 0.5),
            ..fixture
        };
        assert!(!local_shadow_reaches_view(&offscreen_fixture, None, &frustum));
        assert!(local_shadow_reaches_view(
            &offscreen_fixture,
            Some(Vec3::new(10.0, 0.0, 0.0)),
            &frustum,
        ));
        assert!(
            local_light_score(&fixture, None, Vec3::ZERO, false)
                > local_light_score(&bounce, None, Vec3::ZERO, false)
        );
        assert!(
            local_light_score(&fixture, view, Vec3::ZERO, false)
                > local_light_score(&bounce, view, Vec3::ZERO, false)
        );
        let stronger = PointLightSource {
            color: Vec3::splat(1.1),
            ..fixture
        };
        assert!(
            local_light_score(&fixture, view, Vec3::ZERO, true)
                > local_light_score(&stronger, view, Vec3::ZERO, false)
        );
        assert!(
            local_light_score(&stronger, view, Vec3::ZERO, false)
                > local_light_score(&fixture, view, Vec3::ZERO, false)
        );
    }

    /// Measures a cast edge on the same receiver as a small blocker moves toward the light.
    /// Run alone with ORIGINS_LOCAL_SHADOWS=1 and --ignored --nocapture on a GPU.
    #[test]
    #[ignore]
    fn local_shadow_penumbra_grows_with_separation() {
        let gpu = headless().expect("GPU required");
        let mut scene = triangle_scene(true);
        scene.textures.push(Texture {
            name: "black".into(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
            compressed: None,
        });
        scene.draws[0].lightmap = Some(scene.textures.len() - 1);
        for v in &mut scene.draws[0].vertices {
            v.normal = [-1.0, 0.0, 0.0];
        }
        let mut blocker = scene.draws[0].clone();
        blocker.lightmap = None;
        scene.draws.push(blocker);
        scene.points = vec![PointLightSource {
            position: Vec3::new(-1.0, 1.0, 0.0),
            color: Vec3::splat(0.5),
            ..dim_light(false, false, 0)
        }];
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let uploaded = renderer.upload(&gpu, &scene);
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
        let capture = || {
            renderer
                .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 512, 512)
                .unwrap()
        };
        renderer.set_hidden(&uploaded, 1, true);
        let reference = capture();
        renderer.set_hidden(&uploaded, 1, false);
        let mut widths = Vec::new();
        for x in [-0.12_f32, -0.55] {
            renderer.set_transform(
                &gpu,
                &uploaded,
                1,
                Mat4::from_translation(Vec3::new(x, -x, 0.0)) * Mat4::from_scale(Vec3::splat(0.25)),
            );
            let image = capture();
            // Find a horizontal edge in the lower half of the receiver. Normalizing to the
            // unblocked image removes the light's own smooth attenuation and material response.
            let mut widest = 0;
            for y in 240..300 {
                let mut run = 0;
                for px in 190..322 {
                    let lit = reference.get_pixel(px, y).0[0] as f32;
                    let value = image.get_pixel(px, y).0[0] as f32;
                    let ratio = value / lit.max(1.0);
                    if lit > 20.0 && ratio > 0.2 && ratio < 0.8 {
                        run += 1;
                        widest = widest.max(run);
                    } else {
                        run = 0;
                    }
                }
            }
            widths.push(widest);
        }
        eprintln!(
            "local penumbra 20-80% widths, pixels: near={}, far={}",
            widths[0], widths[1]
        );
        assert!(
            widths[1] > widths[0] + 2,
            "penumbra did not widen: {widths:?}"
        );
    }

    #[test]
    fn local_point_shadow_tracks_blockers_and_respects_flags() {
        if std::env::var("ORIGINS_LOCAL_SHADOWS").as_deref() != Ok("1") {
            return;
        }
        let gpu = headless().expect("GPU required for local shadow test");
        let sample = |blocker_y: f32,
                      casts: bool,
                      receives: bool,
                      alpha: u8,
                      light_y: f32,
                      terrain: bool,
                      shared: bool| {
            let mut scene = triangle_scene(true);
            scene.textures.push(Texture {
                name: "black".into(),
                width: 1,
                height: 1,
                rgba: vec![0, 0, 0, 255],
                compressed: None,
            });
            scene.textures.push(Texture {
                name: "blocker".into(),
                width: 1,
                height: 1,
                rgba: vec![255, 255, 255, alpha],
                compressed: None,
            });
            scene.draws[0].lightmap = Some(scene.textures.len() - 2);
            scene.draws[0].receive_shadow = receives;
            scene.draws[0].terrain = terrain;
            for v in &mut scene.draws[0].vertices {
                v.normal = [-1.0, 0.0, 0.0];
            }
            let mut blocker = scene.draws[0].clone();
            blocker.transform = Mat4::from_translation(Vec3::new(-0.5, blocker_y, 0.0))
                * Mat4::from_scale(Vec3::splat(0.3));
            blocker.lightmap = None;
            blocker.terrain = false;
            blocker.diffuse = scene.textures.len() - 1;
            blocker.cast_shadow = casts;
            blocker.cutout = true;
            scene.draws.push(blocker);
            scene.points = vec![
                PointLightSource {
                    position: Vec3::new(-1.0, light_y, 0.0),
                    color: Vec3::new(0.5, 0.0, 0.0),
                    ..dim_light(false, false, 0)
                },
                PointLightSource {
                    position: Vec3::new(-1.0, -light_y, 0.0),
                    color: Vec3::new(0.0, 0.5, 0.0),
                    ..dim_light(false, true, 0)
                },
            ];
            if shared {
                scene.points[1].position = scene.points[0].position;
            }
            let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
            let uploaded = renderer.upload(&gpu, &scene);
            let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0);
            let capture = || {
                renderer
                    .render_offscreen(&gpu, &uploaded, camera.view_proj(1.0), 64, 64)
                    .unwrap()
                    .get_pixel(32, 32)
                    .0
            };
            let initial = capture();
            if blocker_y == 0.5 && casts && receives && alpha == 255 && light_y == 1.0 && !terrain {
                renderer.set_transform(
                    &gpu,
                    &uploaded,
                    1,
                    Mat4::from_translation(Vec3::new(-0.5, 1.2, 0.0))
                        * Mat4::from_scale(Vec3::splat(0.3)),
                );
                let live_moved = capture();
                assert!(
                    initial[0] + 20 < live_moved[0],
                    "moving an uploaded caster clears its old shadow"
                );
                renderer.set_transform(
                    &gpu,
                    &uploaded,
                    1,
                    Mat4::from_translation(Vec3::new(-0.5, 0.5, 0.0))
                        * Mat4::from_scale(Vec3::splat(0.3)),
                );
                renderer.set_hidden(&uploaded, 1, true);
                let hidden = capture();
                assert!(
                    initial[0] + 20 < hidden[0],
                    "hidden caster does not leave a shadow"
                );
                renderer.set_hidden(&uploaded, 1, false);
                let mut lights = scene.points.clone();
                lights[0].position.y = -1.0;
                renderer.set_point_override(Some(lights));
                let moved_light = capture();
                assert!(
                    initial[0] + 20 < moved_light[0],
                    "moving a live light clears its old shadow"
                );
            }
            initial
        };
        let blocked = sample(0.5, true, true, 255, 1.0, false, false);
        let moved = sample(1.2, true, true, 255, 1.0, false, false);
        let no_cast = sample(0.5, false, true, 255, 1.0, false, false);
        let no_receive = sample(0.5, true, false, 255, 1.0, false, false);
        let clear = sample(0.5, true, true, 0, 1.0, false, false);
        let moved_light = sample(0.5, true, true, 255, -1.0, false, false);
        let second_blocked = sample(-0.5, true, true, 255, 1.0, false, false);
        assert!(
            blocked[1] > 20 && second_blocked[1] + 20 < blocked[1],
            "second point light casts independently: {blocked:?} {second_blocked:?}"
        );
        assert!(second_blocked[0] > blocked[0] + 20, "first light stays lit");
        let shared_blocked = sample(0.5, true, true, 255, 1.0, false, true);
        let shared_lit = sample(0.5, false, true, 255, 1.0, false, true);
        assert!(
            shared_blocked[0] + 20 < shared_lit[0] && shared_blocked[1] + 20 < shared_lit[1],
            "co-located sources must share their shadow: {shared_blocked:?} {shared_lit:?}"
        );
        let terrain_blocked = sample(0.5, true, true, 255, 1.0, true, false);
        let terrain_lit = sample(0.5, false, true, 255, 1.0, true, false);
        eprintln!("terrain blocked {terrain_blocked:?}, lit {terrain_lit:?}");
        assert!(terrain_blocked[0] + 10 < terrain_lit[0] && terrain_blocked[1] == terrain_lit[1]);
        eprintln!("local blocker {blocked:?}, moved {moved:?}, no cast {no_cast:?}, no receive {no_receive:?}, clear {clear:?}, moved light {moved_light:?}");
        assert!(blocked[0] + 20 < moved[0], "blocker must shadow the light");
        assert!(blocked[0] + 20 < no_cast[0] && blocked[0] + 20 < no_receive[0]);
        assert!(blocked[0] + 20 < clear[0] && blocked[0] + 20 < moved_light[0]);
    }

    #[test]
    fn lightmapped_surfaces_receive_point_lights_from_the_front() {
        let Some(unlit) = lightmapped_centre(&[], false) else {
            return;
        };
        for is_static in [false, true] {
            let front = PointLightSource {
                color: Vec3::splat(0.5),
                ..dim_light(false, is_static, 0)
            };
            let rear = PointLightSource {
                position: -front.position,
                ..front
            };
            let lit = lightmapped_centre(&[front], false).unwrap();
            let backlit = lightmapped_centre(&[rear], false).unwrap();
            eprintln!("static-light={is_static}, front={lit:?}, rear={backlit:?}");
            assert!(lit[0] > unlit[0] + 40);
            assert_eq!(backlit, unlit);
        }
    }

    /// Pass 296: a terrain piece is lit by point lights. `Terrain2.vsh` forms, per vertex, one static
    /// light (c0 and c1) and the dynamic one (c9 and c11, with the ambient c4), `cos^2(pi/2 d/r)` times
    /// N.L, and `terrain1.psh` adds them; the pixel stage has no light loop, which pass 265 took for
    /// "terrain takes no point lights". The camp's ground is terrain, so the hero's aura (a dynamic
    /// light) paints the orange pool under her only through this. Before pass 296 a terrain piece
    /// shown against a black lightmap stayed black.
    #[test]
    fn a_terrain_piece_takes_one_static_and_the_dynamic_point_light() {
        let bright = |is_static| PointLightSource {
            color: Vec3::splat(0.5),
            ..dim_light(false, is_static, 0)
        };
        let Some(dark) = lightmapped_centre(&[], true) else {
            return;
        };
        assert!(dark[0] < 4, "no light, black: {dark:?}");
        let dynamic = lightmapped_centre(&[bright(false)], true).unwrap();
        assert!(
            dynamic[0] > 50,
            "the dynamic light reaches terrain: {dynamic:?}"
        );
        let one = lightmapped_centre(&[bright(true)], true).unwrap();
        assert!(one[0] > 50, "a static light reaches terrain: {one:?}");
        // Three static lights: a room piece takes all three, a terrain piece the strongest only
        let three = [bright(true), bright(true), bright(true)];
        let room = lightmapped_centre(&three, false).unwrap();
        let terrain = lightmapped_centre(&three, true).unwrap();
        assert!(
            room[0] > terrain[0] + 40 && terrain[0].abs_diff(one[0]) < 6,
            "the room sums three, the terrain takes one: room {room:?}, terrain {terrain:?}, one {one:?}"
        );
    }

    /// Pass 324: `Terrain2.vsh` forms the point lights per vertex and the pixel stage interpolates them,
    /// so a light whose radius reaches no vertex of a triangle does not light its middle (pass 296
    /// evaluated them per pixel, which painted a pool the original's coarse ground does not show). A
    /// room piece evaluates per pixel in `static1.psh` and is lit there.
    #[test]
    fn a_terrain_piece_takes_its_point_lights_per_vertex() {
        // The triangle's corners are 1.41 to 1.73 from the light, its middle 1.0: a radius of 1.2
        let small = PointLightSource {
            color: Vec3::splat(2.0),
            radius: 1.2,
            ..dim_light(false, false, 0)
        };
        let Some(room) = lightmapped_centre(&[small], false) else {
            return;
        };
        let terrain = lightmapped_centre(&[small], true).unwrap();
        assert!(room[0] > 20, "a room piece is lit per pixel: {room:?}");
        assert!(
            terrain[0] < 4,
            "the terrain's vertices are out of reach, so is its middle: {terrain:?}"
        );
    }

    /// Pass 324: an effect's light is owned by the creature it is on, and the terrain draw is an object
    /// with an owner of its own, so the hero's flame (row 1067's `Light_l`, domain 2, owner her) does not
    /// paint the ground under her (the original's floor is dark there). A light of no owner, the camp
    /// fire, lights the ground; a room piece of no tag still takes the owned light (`light_applies`).
    #[test]
    fn a_terrain_piece_takes_no_light_a_creature_owns() {
        let bright = |owner| PointLightSource {
            color: Vec3::splat(0.5),
            ..dim_light(false, false, owner)
        };
        let Some(unowned) = lightmapped_centre(&[bright(0)], true) else {
            return;
        };
        let owned = lightmapped_centre(&[bright(7)], true).unwrap();
        let room = lightmapped_centre(&[bright(7)], false).unwrap();
        assert!(
            unowned[0] > 50,
            "an unowned light reaches terrain: {unowned:?}"
        );
        assert!(owned[0] < 4, "an owned one does not: {owned:?}");
        assert!(
            room[0] > 20,
            "a room piece of no tag still takes it: {room:?}"
        );
    }

    /// Pass 265: the engine files a light by its domain (`FUN_00464e30`) and gives a draw of the
    /// "character" category the domain 1 lights only and every other draw the others only
    /// (`FUN_004654e0`). The triangle is not skinned, so it is not a character.
    #[test]
    fn a_domain_1_light_lights_characters_only() {
        let Some(none) = lit_centre(&[], 0) else {
            return;
        };
        let rig = lit_centre(&[dim_light(true, true, 0)], 0).unwrap();
        let torch = lit_centre(&[dim_light(false, true, 0)], 0).unwrap();
        assert_eq!(rig, none, "a character rig light does not light a prop");
        assert!(
            torch[0] > none[0] + 4,
            "a torch does: {torch:?} over {none:?}"
        );
    }

    /// Pass 265: a draw gets three static lights and one non-static one (the pixel shaders' c0, c5 and
    /// c7, and c9; `FUN_0046b260`), the strongest of each kind.
    #[test]
    fn a_draw_takes_three_static_lights_and_one_dynamic_one() {
        let statics = |n: usize| vec![dim_light(false, true, 0); n];
        let with_dynamic = |n: usize, d: usize| {
            let mut v = statics(n);
            v.extend(vec![dim_light(false, false, 0); d]);
            v
        };
        let Some(two) = lit_centre(&statics(2), 0) else {
            return;
        };
        let three = lit_centre(&statics(3), 0).unwrap();
        let five = lit_centre(&statics(5), 0).unwrap();
        assert!(
            three[0] > two[0],
            "a third static light adds: {three:?} over {two:?}"
        );
        assert_eq!(five, three, "a fourth and fifth static light are dropped");
        let plus_one = lit_centre(&with_dynamic(3, 1), 0).unwrap();
        let plus_two = lit_centre(&with_dynamic(3, 2), 0).unwrap();
        assert!(
            plus_one[0] > three[0],
            "the dynamic light adds a slot of its own"
        );
        assert_eq!(plus_two, plus_one, "a second dynamic light is dropped");
    }

    /// Pass 265: an effect's light belongs to its object (`FUN_0053d210`): it lights the draws of
    /// that object and the draws of no object (the rooms), and not the draws of another object.
    #[test]
    fn an_owned_light_lights_its_owners_draws_and_the_untagged_ones() {
        let owned = [dim_light(false, false, 7)];
        let Some(none) = lit_centre(&[], 0) else {
            return;
        };
        assert!(
            lit_centre(&owned, 7).unwrap()[0] > none[0] + 4,
            "its owner's draw"
        );
        assert!(
            lit_centre(&owned, 0).unwrap()[0] > none[0] + 4,
            "a draw of no object"
        );
        assert_eq!(
            lit_centre(&owned, 8).unwrap(),
            none,
            "another object's draw"
        );
    }

    fn light_at(x: f32, radius: f32, is_static: bool) -> PointLightSource {
        PointLightSource {
            position: Vec3::new(x, 0.0, 0.0),
            color: Vec3::ONE,
            radius,
            characters_only: false,
            is_static,
            owner: 0,
            priority: 0,
        }
    }

    /// Pass 265 part 2: the engine picks the lights of an object once, from its bounding sphere, not per
    /// pixel (`FUN_00463e40`): of the static lights that reach the sphere the three with the deepest
    /// reach (light radius + object radius - distance), of the others one.
    #[test]
    fn an_object_takes_the_three_deepest_static_lights_and_one_dynamic_one() {
        // Object at the origin, radius 1. Static lights at 1, 2, 3, 4 and 9 m with radius 5 (the one at
        // 9 m does not reach), a dynamic one at 2 m and another at 3 m.
        let points = [
            light_at(4.0, 5.0, true),
            light_at(1.0, 5.0, true),
            light_at(3.0, 5.0, true),
            light_at(9.0, 5.0, true),
            light_at(2.0, 5.0, true),
            light_at(3.0, 5.0, false),
            light_at(2.0, 5.0, false),
        ];
        let mask = select_lights(&points, Vec3::ZERO, 1.0, 0);
        assert_eq!(
            mask, 0b1010110,
            "static 1, 2, 3 m and the dynamic one at 2 m"
        );
        // A big object takes the lights near its middle, not the ones near a pixel: a sphere of 6 m
        // reaches the 9 m light too, but it is the weakest.
        assert_eq!(select_lights(&points, Vec3::ZERO, 6.0, 0) & 0b1000, 0);
    }

    /// The priority byte ranks before the reach, and a character rig light, or an owned light of another
    /// object, is not a candidate.
    #[test]
    fn the_priority_byte_ranks_before_the_reach() {
        let mut far_but_urgent = light_at(4.0, 5.0, false);
        far_but_urgent.priority = 1;
        let points = [light_at(0.5, 5.0, false), far_but_urgent];
        assert_eq!(select_lights(&points, Vec3::ZERO, 1.0, 0), 0b10);
        let mut rig = light_at(0.0, 400.0, true);
        rig.characters_only = true;
        let mut owned = light_at(0.0, 5.0, false);
        owned.owner = 9;
        let points = [rig, owned];
        assert_eq!(select_lights(&points, Vec3::ZERO, 1.0, 3), 0);
        assert_eq!(select_lights(&points, Vec3::ZERO, 1.0, 9), 0b10);
        assert_eq!(select_lights(&points, Vec3::ZERO, 1.0, 0), 0b10);
    }

    #[test]
    fn cached_light_ranking_matches_full_ranking_when_lights_and_actors_change() {
        let mut points = [
            light_at(2.0, 5.0, true),
            light_at(4.0, 5.0, true),
            light_at(1.0, 5.0, false),
            light_at(1.0, 5.0, false),
            light_at(3.0, 3.0, true),
        ];
        let mut cache = PlacedLightPicks::default();
        let mut query = LightQuery { centre: Vec3::ZERO, radius: 1.0, tag: 0, statics: 3, character: false };
        let mut compare = |points: &[PointLightSource], query: LightQuery| {
            cache.update(&points[..3], 1);
            assert_eq!(
                cache.pick(0, query, points, 3),
                pick_lights(points, query.centre, query.radius, query.tag, query.statics, query.character)
            );
        };
        compare(&points, query);
        points[0].color = Vec3::splat(0.4);
        compare(&points, query);
        points[3].priority = 1;
        compare(&points, query);
        points[1].position = Vec3::splat(90.0);
        compare(&points, query);
        query.centre = Vec3::X * 90.0;
        compare(&points, query);
    }

    /// Pass 296: `Terrain2.vsh` has one static light slot (c0, c1) and one dynamic one (c9, c11), so a
    /// terrain piece keeps the first static light of the ranking, the one that reaches it furthest,
    /// and the dynamic light as before; any other draw keeps three static ones.
    #[test]
    fn a_terrain_piece_keeps_the_first_static_light_of_the_ranking() {
        let points = [
            light_at(2.0, 5.0, true),
            light_at(0.0, 5.0, true),
            light_at(1.0, 5.0, true),
            light_at(0.5, 5.0, false),
        ];
        // the light at x = 0 reaches furthest; the dynamic light rides along
        assert_eq!(select_lights_n(&points, Vec3::ZERO, 1.0, 0, 1), 0b1010);
        assert_eq!(select_lights_n(&points, Vec3::ZERO, 1.0, 0, 3), 0b1111);
        assert_eq!(select_lights(&points, Vec3::ZERO, 1.0, 0), 0b1111);
    }

    #[test]
    fn a_light_is_filed_by_its_domain_and_its_static_flag() {
        assert_eq!(dim_light(false, false, 0).bits(), 0);
        assert_eq!(dim_light(true, false, 0).bits(), 1);
        assert_eq!(dim_light(false, true, 0).bits(), 2);
        assert_eq!(dim_light(true, true, 0).bits(), 3);
    }

    #[test]
    fn object_uniform_tells_the_shader_which_maps_to_read() {
        let flags = [0.0; 4];
        let water = WaterParams::default();
        let plain = object_uniform(Mat4::IDENTITY, flags, 7, 0, water, DrawMaps::default());
        assert_eq!(plain.ids, [7, 0, 0, 0]);
        let both = object_uniform(
            Mat4::IDENTITY,
            flags,
            7,
            0,
            water,
            DrawMaps {
                normal: true,
                specular: true,
                emissive: false,
                skin: 0,
                terrain: None,
                remote: None,
                light_tag: 0,
                character: false,
                lights: ALL_LIGHTS,
                eye: [0.0; 4],
                falloff: crate::scene::DEFAULT_FALLOFF,
                reflection: crate::scene::DEFAULT_REFLECTION,
                probe: 0,
                probe_blend: [[0.0; 4]; MAX_PROBES / 4],
                probe_blended_sh: [[[0.0; 4]; 4]; 3],
                no_receive_shadow: false,
                relief: 0.0,
                metal: [1.0, 0.0, 0.62, 0.25],
                cloth_sheen: [0.0; 4],
                plant_wind: [0.0; 4],
            },
        );
        assert_eq!(both.ids, [7, 0, 1, 1]);
        assert_eq!(both.metal, [1.0, 0.0, 0.62, 0.25]);
        assert_eq!(both.probe[3], 0.0, "a receiver samples the sun's maps");
        let unshadowed = object_uniform(
            Mat4::IDENTITY,
            flags,
            7,
            0,
            water,
            DrawMaps {
                no_receive_shadow: true,
                relief: 0.0,
                ..DrawMaps::default()
            },
        );
        assert_eq!(
            unshadowed.probe[3], 1.0,
            "a draw with ReceiveRuntimeShadow 0 does not"
        );
        let relief = object_uniform(
            Mat4::IDENTITY,
            flags,
            7,
            0,
            water,
            DrawMaps {
                relief: 1.5,
                ..DrawMaps::default()
            },
        );
        assert_eq!(relief.tflags[3], 1.5, "the relief aspect rides in tflags.w");
        let emissive = object_uniform(
            Mat4::IDENTITY,
            flags,
            7,
            0,
            water,
            DrawMaps {
                specular: true,
                emissive: true,
                ..DrawMaps::default()
            },
        );
        assert_eq!(emissive.ids[3], 3, "specular is bit 0, emissive bit 1");
    }

    /// A deterministic stream of numbers in [0, 1), so the cull tests are the same on every run.
    fn stream(seed: u32) -> impl FnMut() -> f32 {
        let mut state = seed | 1;
        move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as f32 / (u32::MAX as f32 + 1.0)
        }
    }

    /// A random affine matrix with general (not orthonormal) linear part and a translation within
    /// `reach` metres.
    fn random_affine(next: &mut impl FnMut() -> f32, reach: f32) -> Mat4 {
        let mut col = || {
            Vec4::new(
                next() * 4.0 - 2.0,
                next() * 4.0 - 2.0,
                next() * 4.0 - 2.0,
                0.0,
            )
        };
        let (x, y, z) = (col(), col(), col());
        let t = Vec4::new(
            (next() * 2.0 - 1.0) * reach,
            (next() * 2.0 - 1.0) * reach,
            (next() * 2.0 - 1.0) * reach,
            1.0,
        );
        Mat4::from_cols(x, y, z, t)
    }

    #[test]
    fn a_skinned_draw_in_view_holds_every_vertex_in_every_pose() {
        // The culling of a skinned draw never drops a vertex that lies in the frustum, whatever
        // its palette is: the skin is a weighted sum of the joints' matrices, so the vertex is in
        // the box of each joint's posed bind box, and the draw's box holds them all.
        let mut next = stream(0x9e37_79b9);
        let palette_len = 9;
        let mut inside = 0;
        for trial in 0..60 {
            let mut vertices = Vec::new();
            let mut influences = Vec::new();
            for _ in 0..48 {
                let p = Vec3::new(next() - 0.5, next() - 0.5, next() - 0.5) * 2.0;
                vertices.push(Vertex {
                    position: p.to_array(),
                    ..Vertex::default()
                });
                // Up to four joints of the palette, with random weights that sum to one
                let mut joints = [0u32; 4];
                let mut weights = [0.0f32; 4];
                for k in 0..4 {
                    joints[k] = (next() * palette_len as f32) as u32 % palette_len as u32;
                    weights[k] = next() + 0.05;
                }
                let sum: f32 = weights.iter().sum();
                for w in &mut weights {
                    *w /= sum;
                }
                influences.push(Influence { joints, weights });
            }
            let joints_boxes = skin_bounds(&vertices, &influences, palette_len)
                .expect("normalised weights in a palette are bounded");
            let joints: Vec<u32> = joints_boxes.iter().map(|(j, _)| *j as u32).collect();
            let mut bind = vec![Aabb::EMPTY; palette_len];
            for (j, b) in &joints_boxes {
                bind[*j] = *b;
            }
            // A camera that looks at the mesh from a random side, sometimes very near
            let target = Vec3::new(next() - 0.5, next() - 0.5, next() - 0.5) * 2.0;
            let camera = Camera::orbit(
                target,
                next() * 360.0,
                next() * 80.0 - 40.0,
                0.5 + next() * 6.0,
                1.0,
            );
            let frustum = Frustum::new(camera.view_proj(1.0 + trial as f32 * 0.01));
            let transform = random_affine(&mut next, 1.5);
            for _pose in 0..20 {
                let palette: Vec<Mat4> = (0..palette_len)
                    .map(|_| random_affine(&mut next, 1.0))
                    .collect();
                let posed: Vec<Aabb> = (0..palette_len)
                    .map(|j| {
                        if bind[j].min.x <= bind[j].max.x {
                            posed_box(&bind[j], palette[j])
                        } else {
                            Aabb::EMPTY
                        }
                    })
                    .collect();
                let in_view = skinned_in_view(Some(&joints), &posed, transform, &frustum);
                // Each joint moves each of its vertices into its posed box
                for (v, s) in vertices.iter().zip(&influences) {
                    for (&j, &w) in s.joints.iter().zip(&s.weights) {
                        if w <= 0.0 {
                            continue;
                        }
                        let p = palette[j as usize].transform_point3(Vec3::from(v.position));
                        let b = posed[j as usize];
                        let tol = 1e-4 * (1.0 + p.abs().max_element());
                        assert!(
                            p.cmpge(b.min - Vec3::splat(tol)).all()
                                && p.cmple(b.max + Vec3::splat(tol)).all(),
                            "trial {trial}: joint {j} moves a vertex to {p:?}, outside {b:?}"
                        );
                    }
                }
                for (v, s) in vertices.iter().zip(&influences) {
                    // The shader's skin, then the draw's transform
                    let mut skin = Mat4::ZERO;
                    for (&j, &w) in s.joints.iter().zip(&s.weights) {
                        skin += palette[j as usize] * w;
                    }
                    let world =
                        transform.transform_point3(skin.transform_point3(Vec3::from(v.position)));
                    if frustum.intersects_sphere(world, 0.0) {
                        inside += 1;
                        assert!(
                            in_view,
                            "trial {trial}: a vertex at {world:?} is in the frustum, the draw is culled"
                        );
                    }
                }
            }
        }
        assert!(inside > 500, "the test saw only {inside} vertices in view");
    }

    #[test]
    fn a_skinned_draw_far_from_the_frustum_is_culled_and_an_unbounded_one_is_not() {
        let vertices = vec![
            Vertex {
                position: [0.0, 0.0, 0.0],
                ..Vertex::default()
            },
            Vertex {
                position: [0.5, 0.0, 0.0],
                ..Vertex::default()
            },
        ];
        let influences = vec![
            Influence {
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
            Influence {
                joints: [1, 0, 0, 0],
                weights: [0.5, 0.5, 0.0, 0.0],
            },
        ];
        let boxes = skin_bounds(&vertices, &influences, 2).expect("bounded");
        assert_eq!(boxes.iter().map(|(j, _)| *j).collect::<Vec<_>>(), [0, 1]);
        let mut bind = [Aabb::EMPTY; 2];
        for (j, b) in &boxes {
            bind[*j] = *b;
        }
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 20.0, 10.0, 1.0);
        let frustum = Frustum::new(camera.view_proj(1.0));
        let joints = [0u32, 1];
        // Both joints moved 1000 m away: out of view, whatever the transform
        let away = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
        let posed: Vec<Aabb> = bind.iter().map(|b| posed_box(b, away)).collect();
        assert!(!skinned_in_view(
            Some(&joints),
            &posed,
            Mat4::IDENTITY,
            &frustum
        ));
        // At the origin, the camera's target: in view
        let at = posed_box(&bind[0], Mat4::IDENTITY);
        let posed_here: Vec<Aabb> = bind.iter().map(|b| posed_box(b, Mat4::IDENTITY)).collect();
        assert!(at.min.x <= at.max.x);
        assert!(skinned_in_view(
            Some(&joints),
            &posed_here,
            Mat4::IDENTITY,
            &frustum
        ));
        // A draw whose weights do not sum to one, or that names a joint beyond the palette, is not
        // bounded: it is always in view
        let short = vec![Influence {
            joints: [0, 0, 0, 0],
            weights: [0.9, 0.0, 0.0, 0.0],
        }];
        assert!(skin_bounds(&vertices[..1], &short, 2).is_none());
        let beyond = vec![Influence {
            joints: [5, 0, 0, 0],
            weights: [1.0, 0.0, 0.0, 0.0],
        }];
        assert!(skin_bounds(&vertices[..1], &beyond, 2).is_none());
        assert!(skinned_in_view(None, &posed, Mat4::IDENTITY, &frustum));
    }

    #[test]
    fn normal_matrix_keeps_normals_perpendicular() {
        // Non-uniform scale: a normal perpendicular to the X-axis edge stays perpendicular.
        let model = Mat4::from_scale(Vec3::new(4.0, 1.0, 1.0));
        let n = normal_matrix(model);
        let edge = model.transform_vector3(Vec3::new(0.0, 1.0, 0.0));
        let normal = n.transform_vector3(Vec3::new(0.0, 0.0, 1.0));
        assert!(edge.dot(normal).abs() < 1e-5);
        assert_eq!(normal_matrix(Mat4::ZERO), Mat4::IDENTITY);
    }
}
