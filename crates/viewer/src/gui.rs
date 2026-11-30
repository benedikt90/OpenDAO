//! Scaleform (Flash GFx) GUI drawing: a [`flash::movie::Player`]'s display list composited over a
//! wgpu target, the stage scaled to fit the target with its aspect ratio kept (letterboxed).
//!
//! What is drawn, per draw item of the display list, in depth order:
//! - shapes and glyph outlines: the tessellated triangles of [`flash::tess`], one draw per batch,
//!   with the item's affine transform and colour multiply and add. Solid, linear and radial
//!   gradient fills (a 256-entry ramp texture each), and bitmap fills of external `.dds` images.
//! - text fields: the glyph outlines of the field's font, laid out on one baseline (`\n` breaks
//!   lines), in the field's colour. The draw item does not carry the alignment, so text is drawn
//!   left-aligned. A field with no font is skipped.
//! - bitmaps placed as external images: a textured quad at the image's declared size.
//! - masks (`setMask`, and the static masks of a movie): a stack in the stencil buffer clips
//!   each item to the intersection of its own mask and the ones it inherits.
//! - blend modes: normal, multiply, screen, add and subtract. Other modes draw as normal.
//!
//! Not drawn: filters (blur, glow, drop shadow, ...), which the draw item does not carry.
//!
//! Meshes are uploaded once per tessellation. `flash` caches tessellations, so a movie that draws
//! the same shapes every frame uploads nothing after the first frame.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::mpsc;

use anyhow::{bail, Context, Result};
use bytemuck::{Pod, Zeroable};
use flash::gfx::{Character, GradientRecord, Movie};
use flash::movie::{
    advance_of, wrap_words, Affine, Content, DrawItem, Player, TextContent, IMAGE_PLACEHOLDER,
};
use flash::tess::{Batch, FillKind, TessellatedShape};
use wgpu::util::DeviceExt;

use crate::gpu::Gpu;
use crate::scene::Texture;

const SHADER: &str = include_str!("gui.wgsl");
/// Flash coordinates are twips: twenty of them make a pixel.
const TWIPS: f32 = 20.0;
/// The gutter a text field leaves inside its box, in twips (as the C++ text layout does).
const GUTTER: f32 = 2.0 * TWIPS;
/// Each draw's uniform sits at a multiple of this offset in the uniform buffer.
const SLOT: usize = 256;
/// The format of the stencil buffer that masks use.
const STENCIL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth24PlusStencil8;
/// Stencil modes of a draw.
const STENCIL_NONE: u8 = 0;
const STENCIL_TEST: u8 = 1;
const STENCIL_PUSH: u8 = 2;
const STENCIL_POP: u8 = 3;
/// Paint modes, as `gui.wgsl` reads them.
const MODE_SOLID: f32 = 0.0;
const MODE_LINEAR: f32 = 1.0;
const MODE_RADIAL: f32 = 2.0;
const MODE_BITMAP: f32 = 3.0;
/// A glyph: the coverage of its atlas texel is the alpha of the text colour.
const MODE_GLYPH: f32 = 4.0;
/// The side of a glyph atlas, in texels.
const ATLAS_SIZE: u32 = 1024;
/// Sub-samples per pixel side when a glyph's coverage is measured: 16 samples a pixel.
const GLYPH_SAMPLES: u32 = 4;
/// Glyph scales are quantized to steps of 1/256 of a natural-log unit (0.4 percent), so that a
/// text field that animates its size does not rasterise a glyph for every frame.
const GLYPH_SCALE_STEPS: f32 = 256.0;
/// Glyph origins are placed at quarter pixels.
const GLYPH_PHASES: i32 = 4;
const IDENTITY_MUL: [f32; 4] = [1.0; 4];
const IDENTITY_ADD: [f32; 4] = [0.0; 4];
const VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    0 => Float32x2,
    1 => Float32x2,
];

/// A 2x3 affine transform in f32: `x' = a*x + c*y + tx`, `y' = b*x + d*y + ty`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct M2 {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    tx: f32,
    ty: f32,
}

impl M2 {
    const IDENTITY: M2 = M2 {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    fn scale(sx: f32, sy: f32) -> M2 {
        M2 {
            a: sx,
            d: sy,
            ..M2::IDENTITY
        }
    }

    fn from_flash(t: Affine) -> M2 {
        M2 {
            a: t.a,
            b: t.b,
            c: t.c,
            d: t.d,
            tx: t.tx,
            ty: t.ty,
        }
    }

    /// `self` after `other`: a point goes through `other` first, then through `self`.
    fn after(self, other: M2) -> M2 {
        M2 {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            tx: self.a * other.tx + self.c * other.ty + self.tx,
            ty: self.b * other.tx + self.d * other.ty + self.ty,
        }
    }
}

/// A uniform stage-to-target scale centred on the authored stage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub scale: f32,
    pub offset: (f32, f32),
}

impl Fit {
    /// Scale a stage of `stage` pixels to fit a target of `target` pixels.
    pub fn new(stage: (u32, u32), target: (u32, u32)) -> Fit {
        Self::with_visible_stage(stage, stage, target)
    }

    /// Scale from the visible dimensions the scripts see, with the centre of the design at the centre of the target.
    pub fn for_player(player: &Player, target: (u32, u32)) -> Fit {
        Self::with_visible_stage(player.stage_size(), player.visible_stage_size(), target)
    }

    fn with_visible_stage(stage: (u32, u32), visible: (u32, u32), target: (u32, u32)) -> Fit {
        let (sw, sh) = (stage.0 as f32, stage.1 as f32);
        let (tw, th) = (target.0 as f32, target.1 as f32);
        let scale = (tw / visible.0.max(1) as f32).min(th / visible.1.max(1) as f32);
        Fit {
            scale,
            offset: ((tw - sw * scale) / 2.0, (th - sh * scale) / 2.0),
        }
    }

    fn matrix(&self) -> M2 {
        M2 {
            a: self.scale,
            d: self.scale,
            tx: self.offset.0,
            ty: self.offset.1,
            ..M2::IDENTITY
        }
    }

    /// A target pixel, as a stage pixel: the inverse of the fit, for mouse input.
    pub fn to_stage(&self, x: f64, y: f64) -> (f64, f64) {
        let s = f64::from(self.scale).max(1e-9);
        (
            (x - f64::from(self.offset.0)) / s,
            (y - f64::from(self.offset.1)) / s,
        )
    }
}

/// Where a GUI image is in its texture. Dragon Age packs its images into atlases: an image's
/// pixel `(x, y)` (of its `size`) is at `offset + (x, y) / size * scale` in the atlas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub offset: [f32; 2],
    pub scale: [f32; 2],
    /// The image's size in pixels. (0, 0) means the texture's own size.
    pub size: (u32, u32),
}

impl Placement {
    /// A texture of its own, as a whole: the image is the texture.
    pub fn whole() -> Placement {
        Placement {
            offset: [0.0; 2],
            scale: [1.0; 2],
            size: (0, 0),
        }
    }
}

/// Where the bitmaps a movie names come from: the texture a name is in, and where. The game
/// implements this with its texture archives and the GUI atlas descriptions.
pub trait ImageSource {
    /// The texture that holds the image `name`, and its placement in it. None if there is no such
    /// image.
    fn locate(&mut self, name: &str) -> Option<(String, Placement)>;
    /// The texture `texture`, decoded. None if it cannot be read.
    fn load(&mut self, texture: &str) -> Option<Texture>;
    /// The revision of the texture `texture`: an image the game draws live (a character portrait)
    /// returns a new number each time it changes, and the renderer uploads it again. Textures
    /// that never change return 0.
    fn revision(&self, _texture: &str) -> u64 {
        0
    }
}

/// The uniform of one draw, as `gui.wgsl` reads it. 112 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct Params {
    row0: [f32; 4],
    row1: [f32; 4],
    mul: [f32; 4],
    add: [f32; 4],
    color: [f32; 4],
    info: [f32; 4],
    view: [f32; 4],
}

const PARAMS_SIZE: u64 = std::mem::size_of::<Params>() as u64;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct Vertex {
    pos: [f32; 2],
    uv: [f32; 2],
}

/// A triangle list on the GPU.
struct GpuMesh {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    count: u32,
}

/// A texture, with the bind group that samples it.
struct GpuTexture {
    bind: wgpu::BindGroup,
    size: (u32, u32),
}

/// What a cached texture is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TextureKey {
    /// A gradient ramp, by its records.
    Ramp(Vec<u8>),
    /// A bitmap, by the name it was loaded under.
    Image(String),
}

/// One draw of a frame: its mesh and texture, its uniform and its blend and stencil state.
#[derive(Clone)]
struct Draw {
    mesh: Rc<GpuMesh>,
    texture: Rc<GpuTexture>,
    params: Params,
    blend: u8,
    stencil: u8,
    stencil_ref: u32,
}

/// The state every draw of one display item shares.
#[derive(Debug, Clone, Copy)]
struct ItemState {
    blend: u8,
    stencil: u8,
    stencil_ref: u32,
    mul: [f32; 4],
    add: [f32; 4],
}

/// What a frame needs from the caller while it is built.
struct Ctx<'a> {
    gpu: &'a Gpu,
    player: &'a Player,
    images: &'a mut dyn ImageSource,
    /// The target size, in pixels.
    size: (u32, u32),
    /// The images the item being built read (see [`ItemBuild::images`]).
    seen: Vec<ImageUse>,
    /// Whether an image could not be read: the build is then not kept.
    failed: bool,
}

/// An image a build read: its name, where it was found (None if it was not), and its texture's revision then.
type ImageUse = (String, Option<(String, Placement)>, u64);

/// What one display item was built into: its draws, and the images the build read for it (see [`BuiltMovie`]).
struct ItemBuild {
    /// The item the draws were built from.
    item: DrawItem,
    draws: Vec<Draw>,
    /// The images read for the item (see [`ImageUse`]).
    images: Vec<ImageUse>,
}

impl ItemBuild {
    /// Whether the images the item read are still the same: each is found in the same place, and its texture is at
    /// the same revision. A texture can change without the list changing (a portrait is redrawn live).
    fn holds(&self, images: &mut dyn ImageSource) -> bool {
        self.images.iter().all(|(name, found, revision)| {
            images.locate(name) == *found
                && found
                    .as_ref()
                    .is_none_or(|(texture, _)| images.revision(texture) == *revision)
        })
    }
}

/// The draws a movie's display list was built into, kept between frames (see [`GuiRenderer::draw`]). Each item is
/// kept with its draws, so an item that changes is built again alone.
struct BuiltMovie {
    /// Kept alive so that the address the entry is keyed by stays unique.
    #[allow(dead_code)]
    movie: Rc<Movie>,
    size: (u32, u32),
    fit: Fit,
    /// Whether the target was cleared to the stage's background (the first draw is the background).
    cleared: bool,
    /// Each item of the list, in order, with what it was built into.
    items: Vec<ItemBuild>,
    draws: Rc<Vec<Draw>>,
    used: u64,
}

impl BuiltMovie {
    /// Whether the build is still the one for this list, size and clear: every item is the same, and the images
    /// they read are unchanged.
    fn matches(
        &self,
        size: (u32, u32),
        cleared: bool,
        list: &[DrawItem],
        images: &mut dyn ImageSource,
    ) -> bool {
        self.size == size
            && self.cleared == cleared
            && self.items.len() == list.len()
            && self
                .items
                .iter()
                .zip(list)
                .all(|(old, item)| old.item == *item)
            && self.items.iter().all(|old| old.holds(&mut *images))
    }
}

/// How a batch is painted: its colour, its mode (see `gui.wgsl`), the texture it samples, and the
/// scale of its uv.
type Paint = ([f32; 4], f32, Rc<GpuTexture>, (f32, f32));

/// Cached meshes of a tessellation, one per batch. The tessellation is kept with them, so its
/// address stays unique for as long as the entry is cached.
type MeshCache = HashMap<usize, MeshEntry>;

/// The meshes of one tessellated shape, and the draw they were last used in.
struct MeshEntry {
    /// Kept alive so that the address the entry is keyed by stays unique.
    #[allow(dead_code)]
    shape: Rc<TessellatedShape>,
    meshes: Vec<Option<Rc<GpuMesh>>>,
    used: u64,
}

/// A glyph's cache key: its outline (by address, kept alive by the entry), its device scale and
/// its origin's phase in quarter pixels.
type GlyphKey = (usize, u32, u32, u8, u8);

/// Where a glyph's coverage is in an atlas, and where its quad goes.
#[derive(Clone)]
struct GlyphSlot {
    texture: Rc<GpuTexture>,
    /// The top-left texel of the glyph in the atlas.
    at: (u32, u32),
    /// The glyph's size, in texels, which is also its size in pixels.
    size: (u32, u32),
    /// The glyph's top-left pixel, from the pixel its origin is in.
    offset: (i32, i32),
}

/// What a glyph is drawn as: an atlas slot, nothing (no outline), or its outline (too large for
/// an atlas).
#[derive(Clone)]
enum Glyph {
    Empty,
    Slot(GlyphSlot),
    Outline,
}

struct GlyphEntry {
    glyph: Glyph,
    /// Kept alive so that the outline's address stays unique while the entry is cached.
    #[allow(dead_code)]
    shape: Rc<TessellatedShape>,
    used: u64,
}

/// The atlas glyphs are packed into: shelves of rows, filled left to right.
struct GlyphAtlas {
    raw: wgpu::Texture,
    texture: Rc<GpuTexture>,
    /// The next free texel in the current row, and the row's top and height.
    x: u32,
    y: u32,
    row: u32,
}

/// How many draws a cached mesh or texture is kept after its last use. A shape that is dropped
/// from a frame and comes back is uploaded again, which is cheap; a cache that kept every shape of
/// every frame grew without bound (an animated shape is a new entry each frame, and each entry
/// holds its buffers).
const KEEP_DRAWS: u64 = 64;

/// Drop the cache entries not used in the last [`KEEP_DRAWS`] draws, as of draw `now`.
fn sweep<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>, now: u64, used: impl Fn(&V) -> u64) {
    map.retain(|_, entry| used(entry).saturating_add(KEEP_DRAWS) >= now);
}

/// Draws Flash GUIs with wgpu. Create one per device, and reuse it every frame: it keeps the
/// pipelines, textures and meshes it has made.
pub struct GuiRenderer {
    format: wgpu::TextureFormat,
    layout_uniform: wgpu::BindGroupLayout,
    layout_texture: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
    pipelines: HashMap<(u8, u8), wgpu::RenderPipeline>,
    sampler: wgpu::Sampler,
    uniforms: wgpu::Buffer,
    uniform_bind: wgpu::BindGroup,
    uniform_slots: usize,
    /// Each texture, and the draw it was last used in (see [`KEEP_DRAWS`]).
    textures: HashMap<TextureKey, (Rc<GpuTexture>, u64)>,
    /// The draws made so far, which the caches are swept by.
    draws: u64,
    /// The revision each live image was uploaded at (see `ImageSource::revision`).
    revisions: HashMap<String, u64>,
    white: Rc<GpuTexture>,
    meshes: MeshCache,
    /// Glyphs drawn from the atlas, by key (see [`GlyphKey`]).
    glyphs: HashMap<GlyphKey, GlyphEntry>,
    /// The last build of each movie, by the movie's address (see [`BuiltMovie`]).
    built: HashMap<usize, BuiltMovie>,
    atlas: Option<GlyphAtlas>,
    quad: Rc<GpuMesh>,
    stencil: Option<((u32, u32), wgpu::TextureView)>,
    warned: HashSet<String>,
}

impl GuiRenderer {
    /// A renderer that draws into targets of `format`.
    pub fn new(gpu: &Gpu, format: wgpu::TextureFormat) -> GuiRenderer {
        let device = &gpu.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gui"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout_uniform = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gui uniforms"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(PARAMS_SIZE),
                },
                count: None,
            }],
        });
        let layout_texture = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gui texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gui"),
            bind_group_layouts: &[&layout_uniform, &layout_texture],
            push_constant_ranges: &[],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("gui"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform_slots = 64;
        let uniforms = create_uniforms(device, uniform_slots);
        let uniform_bind = uniform_bind_group(device, &layout_uniform, &uniforms);
        let white = upload_texture(gpu, &layout_texture, &sampler, 1, 1, &[255; 4]);
        let quad = Rc::new(GpuMesh::new(
            device,
            &[
                Vertex {
                    pos: [0.0, 0.0],
                    uv: [0.0, 0.0],
                },
                Vertex {
                    pos: [1.0, 0.0],
                    uv: [1.0, 0.0],
                },
                Vertex {
                    pos: [1.0, 1.0],
                    uv: [1.0, 1.0],
                },
                Vertex {
                    pos: [0.0, 1.0],
                    uv: [0.0, 1.0],
                },
            ],
            &[0, 1, 2, 0, 2, 3],
        ));

        GuiRenderer {
            format,
            layout_uniform,
            layout_texture,
            pipeline_layout,
            shader,
            pipelines: HashMap::new(),
            sampler,
            uniforms,
            uniform_bind,
            uniform_slots,
            textures: HashMap::new(),
            draws: 0,
            revisions: HashMap::new(),
            white,
            meshes: HashMap::new(),
            glyphs: HashMap::new(),
            built: HashMap::new(),
            atlas: None,
            quad,
            stencil: None,
            warned: HashSet::new(),
        }
    }

    /// Draw the display list of `player` over `target`, which is `size` pixels. With `clear`, the
    /// target is first cleared to that colour and the stage's background is drawn; without it, the
    /// GUI is composited over what the target already holds. `images` finds the bitmaps a movie
    /// names. Returns the number of draws.
    /// The GPU bytes the renderer keeps, by category, and how many cache entries of each it holds
    /// (see [`crate::mem`]).
    pub fn mem_rows(&self) -> Vec<crate::mem::Row> {
        let texture_bytes: u64 = self
            .textures
            .values()
            .map(|(t, _)| u64::from(t.size.0) * u64::from(t.size.1) * 4)
            .sum();
        let mesh_bytes: u64 = self
            .meshes
            .values()
            .flat_map(|entry| entry.meshes.iter().flatten())
            .map(|m| m.vertices.size() + m.indices.size())
            .sum();
        vec![
            ("gpu gui textures (rgba8)", texture_bytes),
            ("gpu gui meshes (cache)", mesh_bytes),
            ("# gui texture entries", self.textures.len() as u64),
            ("# gui mesh cache entries", self.meshes.len() as u64),
        ]
    }

    pub fn draw(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        size: (u32, u32),
        player: &Player,
        images: &mut dyn ImageSource,
        clear: Option<[f64; 4]>,
    ) -> usize {
        let fit = Fit::for_player(player, size);
        let stage = fit.matrix();
        // Curves are flattened for the target's pixels, which may be more than the stage's
        player.set_device_scale(f64::from(fit.scale));
        self.draws += 1;
        sweep(&mut self.meshes, self.draws, |e| e.used);
        sweep(&mut self.textures, self.draws, |(_, used)| *used);
        sweep(&mut self.glyphs, self.draws, |e| e.used);
        sweep(&mut self.built, self.draws, |e| e.used);

        // The build is kept while the movie's display list, the target size and the clear are unchanged, and the
        // images its items read are too (see [`BuiltMovie`]). A list that changed is built again, but an item the
        // last build holds unchanged is taken from it. The list is still walked each frame for the comparison.
        let started = std::time::Instant::now();
        let movie = player.movie_handle();
        let key = Rc::as_ptr(&movie) as usize;
        let list = crate::profile::time("gui walk", || player.draw_list());
        let cleared = clear.is_some();
        // Item uniforms include the old projection as well as their own transform.
        let previous = self
            .built
            .remove(&key)
            .filter(|p| p.size == size && p.fit == fit);
        let out = match previous {
            Some(prev) if prev.matches(size, cleared, &list, images) => {
                crate::profile::add("gui cache hit", std::time::Duration::ZERO);
                let draws = Rc::clone(&prev.draws);
                self.built.insert(
                    key,
                    BuiltMovie {
                        used: self.draws,
                        ..prev
                    },
                );
                draws
            }
            prev => {
                let before = prev.map_or_else(Vec::new, |prev| prev.items);
                let mut ctx = Ctx {
                    gpu,
                    player,
                    images,
                    size,
                    seen: Vec::new(),
                    failed: false,
                };
                let (draws, items) = self.build(&mut ctx, stage, cleared, &list, before);
                let draws = Rc::new(draws);
                if !ctx.failed {
                    let entry = BuiltMovie {
                        movie,
                        size,
                        fit,
                        cleared,
                        items,
                        draws: Rc::clone(&draws),
                        used: self.draws,
                    };
                    self.built.insert(key, entry);
                }
                draws
            }
        };
        crate::profile::add("gui build", started.elapsed());

        crate::profile::time("gui render", || self.render(gpu, target, size, &out, clear))
    }

    /// The draws of a display list, back to front (see [`GuiRenderer::draw`]), and what each item was built
    /// into. With `cleared`, the stage's background is drawn first. An item that `before` (the last build's
    /// items, in the list's order) holds unchanged keeps its draws: an item's draws do not depend on the other
    /// items, except the stencil numbers of a mask, so an item with a mask is built again.
    fn build(
        &mut self,
        ctx: &mut Ctx,
        stage: M2,
        cleared: bool,
        list: &[DrawItem],
        before: Vec<ItemBuild>,
    ) -> (Vec<Draw>, Vec<ItemBuild>) {
        let mut out = Vec::new();
        if cleared {
            let bg = ctx.player.background_color();
            let color = [
                f32::from(bg[0]) / 255.0,
                f32::from(bg[1]) / 255.0,
                f32::from(bg[2]) / 255.0,
                1.0,
            ];
            let (w, h) = ctx.player.stage_size();
            let matrix = stage.after(M2::scale(w as f32, h as f32));
            let state = ItemState {
                blend: 0,
                stencil: STENCIL_NONE,
                stencil_ref: 0,
                mul: IDENTITY_MUL,
                add: IDENTITY_ADD,
            };
            let quad = Rc::clone(&self.quad);
            let params = self.params(ctx, matrix, &state, color, MODE_SOLID, (1.0, 1.0));
            out.push(Draw {
                mesh: quad,
                texture: Rc::clone(&self.white),
                params,
                blend: 0,
                stencil: STENCIL_NONE,
                stencil_ref: 0,
            });
        }

        let mut before = before.into_iter();
        let mut items: Vec<ItemBuild> = Vec::with_capacity(list.len());
        let mut current_masks: &[Rc<[DrawItem]>] = &[];
        for item in list {
            let old = before.next();
            if let Some(old) = old.filter(|old| {
                item.masks.is_empty() && old.item == *item && old.holds(&mut *ctx.images)
            }) {
                items.push(old);
                continue;
            }
            let mut draws = Vec::new();
            let mut state = item_state(item);
            if let Ok(level) = u8::try_from(item.masks.len()) {
                if level > 0 {
                    // Keep the common enclosing masks. Return pixels to the previous level
                    // before applying the next mask, so stencil values can be reused safely.
                    let common = current_masks
                        .iter()
                        .zip(&item.masks)
                        .take_while(|(old, new)| Rc::ptr_eq(old, new))
                        .count();
                    for (depth, shapes) in current_masks.iter().enumerate().skip(common).rev() {
                        self.draw_mask(
                            ctx,
                            &mut draws,
                            shapes,
                            stage,
                            STENCIL_POP,
                            (depth + 1) as u32,
                        );
                    }
                    for (depth, shapes) in item.masks.iter().enumerate().skip(common) {
                        self.draw_mask(ctx, &mut draws, shapes, stage, STENCIL_PUSH, depth as u32);
                    }
                    current_masks = &item.masks;
                    state.stencil = STENCIL_TEST;
                    state.stencil_ref = u32::from(level);
                }
                self.push_item(ctx, &mut draws, item, stage, &state);
            }
            let images = ctx.seen.split_off(0);
            items.push(ItemBuild {
                item: item.clone(),
                draws,
                images,
            });
        }
        for item in &items {
            out.extend(item.draws.iter().cloned());
        }
        (out, items)
    }

    /// Advance or restore this mask's stencil level. The compare against the previous level
    /// makes overlapping shapes in one mask count exactly once.
    fn draw_mask(
        &mut self,
        ctx: &mut Ctx,
        out: &mut Vec<Draw>,
        shapes: &[DrawItem],
        stage: M2,
        stencil: u8,
        stencil_ref: u32,
    ) {
        let state = ItemState {
            blend: 0,
            stencil,
            stencil_ref,
            mul: IDENTITY_MUL,
            add: IDENTITY_ADD,
        };
        for shape in shapes {
            self.push_item(ctx, out, shape, stage, &state);
        }
    }

    /// Draw one item of the display list, in the state `state`.
    fn push_item(
        &mut self,
        ctx: &mut Ctx,
        out: &mut Vec<Draw>,
        item: &DrawItem,
        stage: M2,
        state: &ItemState,
    ) {
        let base = stage.after(M2::from_flash(item.transform));
        match &item.content {
            Content::Shape(_) => {
                for shape in ctx.player.tessellate(item) {
                    self.push_shape(ctx, out, &shape, base, None, state);
                }
            }
            Content::Bitmap(id) => self.push_bitmap(ctx, out, *id, base, state),
            Content::Image(image) => {
                let Some((texture, place)) = self.image(ctx, &image.name) else {
                    return;
                };
                let matrix = base.after(M2::scale(
                    image.width as f32 * TWIPS,
                    image.height as f32 * TWIPS,
                ));
                let color = [place.offset[0], place.offset[1], 0.0, 0.0];
                let params = self.params(
                    ctx,
                    matrix,
                    state,
                    color,
                    MODE_BITMAP,
                    (place.scale[0], place.scale[1]),
                );
                out.push(Draw {
                    mesh: Rc::clone(&self.quad),
                    texture,
                    params,
                    blend: state.blend,
                    stencil: state.stencil,
                    stencil_ref: state.stencil_ref,
                });
            }
            Content::Text(text) => self.push_text(ctx, out, item, text, stage, state),
        }
    }

    /// Draw one tessellated shape, batch by batch. `base` maps the shape's own units to the
    /// target. `solid` replaces every paint with that colour, as text does.
    fn push_shape(
        &mut self,
        ctx: &mut Ctx,
        out: &mut Vec<Draw>,
        shape: &Rc<TessellatedShape>,
        base: M2,
        solid: Option<[f32; 4]>,
        state: &ItemState,
    ) {
        let meshes = self.batch_meshes(ctx.gpu, shape);
        for (batch, mesh) in shape.batches.iter().zip(meshes) {
            let Some(mesh) = mesh else { continue };
            let Some((color, mode, texture, inv)) = self.paint(ctx, batch, solid) else {
                continue;
            };
            let params = self.params(ctx, base, state, color, mode, inv);
            out.push(Draw {
                mesh,
                texture,
                params,
                blend: state.blend,
                stencil: state.stencil,
                stencil_ref: state.stencil_ref,
            });
        }
    }

    /// The paint of a batch: a colour, a mode, the texture it samples, and the scale of its uv.
    fn paint(&mut self, ctx: &mut Ctx, batch: &Batch, solid: Option<[f32; 4]>) -> Option<Paint> {
        if let Some(color) = solid {
            return Some((color, MODE_SOLID, Rc::clone(&self.white), (1.0, 1.0)));
        }
        match &batch.fill {
            FillKind::Solid(c) => Some((rgba(*c), MODE_SOLID, Rc::clone(&self.white), (1.0, 1.0))),
            FillKind::LinearGradient(g) => {
                let texture = self.ramp(ctx.gpu, &g.records);
                Some(([1.0; 4], MODE_LINEAR, texture, (1.0, 1.0)))
            }
            FillKind::RadialGradient(g) | FillKind::FocalRadialGradient(g) => {
                let texture = self.ramp(ctx.gpu, &g.records);
                Some(([1.0; 4], MODE_RADIAL, texture, (1.0, 1.0)))
            }
            FillKind::Bitmap(fill) => {
                let name = match ctx.player.movie().characters.get(&fill.bitmap_id) {
                    Some(Character::ExternalImage(image)) => image.name.clone(),
                    _ => {
                        self.warn(format!(
                            "bitmap fill of character {} is not an image",
                            fill.bitmap_id
                        ));
                        return None;
                    }
                };
                let (texture, place) = self.image(ctx, &name)?;
                let (w, h) = place.size;
                Some((
                    [place.offset[0], place.offset[1], 0.0, 0.0],
                    MODE_BITMAP,
                    texture,
                    (
                        place.scale[0] / w.max(1) as f32,
                        place.scale[1] / h.max(1) as f32,
                    ),
                ))
            }
        }
    }

    /// A bitmap placed as an image: a quad at the image's declared size, textured with it.
    fn push_bitmap(
        &mut self,
        ctx: &mut Ctx,
        out: &mut Vec<Draw>,
        id: u16,
        base: M2,
        state: &ItemState,
    ) {
        let Some(Character::ExternalImage(image)) = ctx.player.movie().characters.get(&id) else {
            self.warn(format!("bitmap character {id} is not an image"));
            return;
        };
        let (name, w, h) = (image.name.clone(), image.width, image.height);
        let Some((texture, place)) = self.image(ctx, &name) else {
            return;
        };
        let matrix = base.after(M2::scale(f32::from(w) * TWIPS, f32::from(h) * TWIPS));
        let color = [place.offset[0], place.offset[1], 0.0, 0.0];
        let params = self.params(
            ctx,
            matrix,
            state,
            color,
            MODE_BITMAP,
            (place.scale[0], place.scale[1]),
        );
        out.push(Draw {
            mesh: Rc::clone(&self.quad),
            texture,
            params,
            blend: state.blend,
            stencil: state.stencil,
            stencil_ref: state.stencil_ref,
        });
    }

    /// A text field: its glyphs on a baseline, one after the other, in the field's colour.
    fn push_text(
        &mut self,
        ctx: &mut Ctx,
        out: &mut Vec<Draw>,
        item: &DrawItem,
        text: &TextContent,
        stage: M2,
        state: &ItemState,
    ) {
        if text.text.is_empty() {
            return;
        }
        let Some(font_id) = text.font else {
            self.warn(format!("text field without a font: {:?}", text.text));
            return;
        };
        let Some(Character::Font(font)) = ctx.player.movie().characters.get(&font_id) else {
            self.warn(format!("font character {font_id} is missing"));
            return;
        };
        let Some(mut glyphs) = ctx.player.glyph_advances(font_id) else {
            return;
        };
        let meshes = ctx.player.tessellate(item);
        let mut meshes = meshes.into_iter();

        let units = text.twips_per_glyph_unit() as f32;
        // An inline image (`<img>` of the HTML) takes its width in the line, as a glyph does. They are told apart by the
        // place they stand at; the line measures use the first one's width for all (the money icons are one size).
        let images: Vec<Option<(u16, f32, f32, f32)>> = text
            .images
            .iter()
            .map(|image| {
                let (id, vspace) = (*image)?;
                match ctx.player.movie().characters.get(&id) {
                    Some(Character::ExternalImage(image)) => Some((
                        id,
                        f32::from(image.width) * TWIPS,
                        f32::from(image.height) * TWIPS,
                        vspace * TWIPS,
                    )),
                    _ => None,
                }
            })
            .collect();
        if let Some((_, width, _, _)) = images.iter().flatten().next() {
            Rc::make_mut(&mut glyphs).insert(IMAGE_PLACEHOLDER as u16, Some(width / units));
        }
        let color = rgba(text.color);
        let shadow_color = rgba(text.shadow_color);
        // The movie gives Scaleform's text shadow its own colour. A rollover can
        // recolour the text via a parent RGB transform, while fading the whole field.
        let shadow_state = ItemState {
            mul: [1.0, 1.0, 1.0, state.mul[3]],
            add: [0.0, 0.0, 0.0, state.add[3]],
            ..*state
        };
        let text_start = out.len();
        let mut shadows = Vec::new();
        let base = stage.after(M2::from_flash(item.transform));
        let ascent = font
            .ascent
            .map(|a| f32::from(a) * units)
            .unwrap_or(text.size * TWIPS * 0.85);
        let line_height = text.size * TWIPS * 1.2;
        let room = text.width * TWIPS - 2.0 * GUTTER;
        let lines: Vec<String> = text
            .text
            .split(['\n', '\r'])
            .flat_map(|paragraph| {
                if text.word_wrap {
                    wrap_words(paragraph, &glyphs, units, room)
                } else {
                    vec![paragraph.to_string()]
                }
            })
            .collect();
        // The lines above the field's `scroll` are not drawn, and the rest start at the top of the field. Their glyph
        // meshes still come off the iterator, which holds one per glyph of the whole text.
        let skipped = (text.scroll.max(1) - 1) as usize;
        // Each drawn character's place in the text (a line break or a space that a wrap drops is skipped over), for the
        // colour an HTML `<font color>` tag gave it
        let source: Vec<char> = text.text.chars().collect();
        let mut cursor = 0usize;
        // How many inline images the lines drawn so far held
        let mut shown_images = 0usize;
        for (line, chars) in lines.iter().enumerate() {
            if line < skipped {
                let glyphs_in_line = chars
                    .chars()
                    .filter(|&c| {
                        c != IMAGE_PLACEHOLDER
                            && u16::try_from(u32::from(c))
                                .is_ok_and(|code| glyphs.contains_key(&code))
                    })
                    .count();
                meshes.by_ref().take(glyphs_in_line).for_each(drop);
                shown_images += chars.chars().filter(|&c| c == IMAGE_PLACEHOLDER).count();
                continue;
            }
            let baseline = GUTTER + ascent + (line - skipped) as f32 * line_height;
            // Paragraph alignment: the line's width is measured first, then it is placed in the box.
            // A line wider than the box stays at the left edge.
            let line_width = chars
                .chars()
                .filter_map(|c| advance_of(&glyphs, c))
                .sum::<f32>()
                * units;
            let start = match text.align {
                1 => room - line_width,
                2 => (room - line_width) / 2.0,
                _ => 0.0,
            }
            .max(0.0);
            let mut pen = 0.0f32;
            for c in chars.chars() {
                if c == IMAGE_PLACEHOLDER {
                    // Its bottom on the baseline, as `align='baseline'` says, raised by the tag's `vspace` (the margin under
                    // it: the money icons' -10 lowers the 24 pixel coin onto the digits; Scaleform's rule is guessed from
                    // that intent); its own width moves the pen
                    if let Some(&Some((id, width, height, vspace))) = images.get(shown_images) {
                        let local = M2 {
                            tx: GUTTER + start + pen * units,
                            ty: baseline - height - vspace,
                            ..M2::IDENTITY
                        };
                        self.push_bitmap(ctx, out, id, base.after(local), state);
                        pen += width / units;
                    }
                    shown_images += 1;
                    continue;
                }
                let Some(code) = u16::try_from(u32::from(c)).ok() else {
                    continue;
                };
                let Some(advance) = glyphs.get(&code) else {
                    continue;
                };
                let Some(mesh) = meshes.next() else {
                    break;
                };
                let colour = if text.colours.is_empty() {
                    color
                } else {
                    while cursor < source.len() && source[cursor] != c {
                        cursor += 1;
                    }
                    let at = cursor;
                    cursor += 1;
                    text.colours
                        .get(at)
                        .copied()
                        .flatten()
                        .map_or(color, |c| rgba([c[0], c[1], c[2], text.color[3]]))
                };
                let local = M2 {
                    a: units,
                    d: units,
                    tx: GUTTER + start + pen * units,
                    ty: baseline,
                    ..M2::IDENTITY
                };
                for &[x, y] in text.shadow_offsets.iter() {
                    let shadow = M2 {
                        tx: local.tx + x * TWIPS,
                        ty: local.ty + y * TWIPS,
                        ..local
                    };
                    self.push_glyph(
                        ctx,
                        &mut shadows,
                        &mesh,
                        base.after(shadow),
                        shadow_color,
                        &shadow_state,
                    );
                }
                self.push_glyph(ctx, out, &mesh, base.after(local), colour, state);
                pen += advance.unwrap_or(0.0);
            }
        }
        if !shadows.is_empty() {
            out.splice(text_start..text_start, shadows);
        }
    }

    /// One glyph of a text field, drawn at `m` (glyph units to target pixels) in `color`. An upright
    /// glyph is drawn from an atlas of its coverage, rasterised at its size on the target, so its
    /// edges are anti-aliased. The outline of a rotated, skewed or mirrored glyph is drawn as it is.
    fn push_glyph(
        &mut self,
        ctx: &mut Ctx,
        out: &mut Vec<Draw>,
        shape: &Rc<TessellatedShape>,
        m: M2,
        color: [f32; 4],
        state: &ItemState,
    ) {
        let upright = m.a > 0.0 && m.d > 0.0 && m.b.abs() <= 1e-6 * m.a && m.c.abs() <= 1e-6 * m.d;
        if !upright {
            self.push_shape(ctx, out, shape, m, Some(color), state);
            return;
        }
        let (sx, sy) = (quantize_scale(m.a), quantize_scale(m.d));
        // The origin in quarter pixels: its pixel, and its phase within the pixel
        let quarters_x = (m.tx * GLYPH_PHASES as f32).round() as i32;
        let quarters_y = (m.ty * GLYPH_PHASES as f32).round() as i32;
        let (ix, iy) = (
            quarters_x.div_euclid(GLYPH_PHASES),
            quarters_y.div_euclid(GLYPH_PHASES),
        );
        let (px, py) = (
            quarters_x.rem_euclid(GLYPH_PHASES) as u8,
            quarters_y.rem_euclid(GLYPH_PHASES) as u8,
        );
        let key = (
            Rc::as_ptr(shape) as usize,
            sx.to_bits(),
            sy.to_bits(),
            px,
            py,
        );
        let draws = self.draws;
        let glyph = match self.glyphs.get_mut(&key) {
            Some(entry) => {
                entry.used = draws;
                entry.glyph.clone()
            }
            None => {
                let phase = (f32::from(px) / 4.0, f32::from(py) / 4.0);
                let glyph = self.raster_glyph(ctx.gpu, shape, (sx, sy), phase);
                self.glyphs.insert(
                    key,
                    GlyphEntry {
                        glyph: glyph.clone(),
                        shape: Rc::clone(shape),
                        used: draws,
                    },
                );
                glyph
            }
        };
        match glyph {
            Glyph::Empty => {}
            Glyph::Outline => self.push_shape(ctx, out, shape, m, Some(color), state),
            Glyph::Slot(slot) => {
                // One texel is one pixel, so the quad covers the glyph's pixels exactly
                let matrix = M2 {
                    a: slot.size.0 as f32,
                    d: slot.size.1 as f32,
                    tx: (ix + slot.offset.0) as f32,
                    ty: (iy + slot.offset.1) as f32,
                    ..M2::IDENTITY
                };
                let uv_scale = (
                    slot.size.0 as f32 / ATLAS_SIZE as f32,
                    slot.size.1 as f32 / ATLAS_SIZE as f32,
                );
                let mut params = self.params(ctx, matrix, state, color, MODE_GLYPH, uv_scale);
                params.view[2] = slot.at.0 as f32 / ATLAS_SIZE as f32;
                params.view[3] = slot.at.1 as f32 / ATLAS_SIZE as f32;
                out.push(Draw {
                    mesh: Rc::clone(&self.quad),
                    texture: slot.texture,
                    params,
                    blend: state.blend,
                    stencil: state.stencil,
                    stencil_ref: state.stencil_ref,
                });
            }
        }
    }

    /// Rasterise a glyph at `scale` device pixels per glyph unit, its origin at `phase` within a
    /// pixel, and write its coverage into the atlas.
    fn raster_glyph(
        &mut self,
        gpu: &Gpu,
        shape: &TessellatedShape,
        scale: (f32, f32),
        phase: (f32, f32),
    ) -> Glyph {
        let Some((offset, size, alpha)) = rasterize_glyph(shape, scale, phase) else {
            return Glyph::Empty;
        };
        if size.0 > ATLAS_SIZE || size.1 > ATLAS_SIZE {
            return Glyph::Outline;
        }
        let (texture, at) = self.glyph_place(gpu, size);
        let rgba: Vec<u8> = alpha.iter().flat_map(|&a| [255, 255, 255, a]).collect();
        let raw = &self
            .atlas
            .as_ref()
            .expect("the atlas was just placed in")
            .raw;
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: raw,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: at.0,
                    y: at.1,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            &rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * size.0),
                rows_per_image: Some(size.1),
            },
            wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
        );
        Glyph::Slot(GlyphSlot {
            texture,
            at,
            size,
            offset,
        })
    }

    /// A free place of `size` texels in the atlas: the next place in the current row, the start of
    /// the next row, or a new atlas when the current one is full. A place is never reused, so a
    /// glyph drawn earlier in the frame still reads the texels it was written to.
    fn glyph_place(&mut self, gpu: &Gpu, size: (u32, u32)) -> (Rc<GpuTexture>, (u32, u32)) {
        if let Some(atlas) = self.atlas.as_mut() {
            if atlas.x + size.0 > ATLAS_SIZE {
                atlas.x = 0;
                atlas.y += atlas.row;
                atlas.row = 0;
            }
            if atlas.x + size.0 <= ATLAS_SIZE && atlas.y + size.1 <= ATLAS_SIZE {
                let at = (atlas.x, atlas.y);
                atlas.x += size.0;
                atlas.row = atlas.row.max(size.1);
                return (Rc::clone(&atlas.texture), at);
            }
        }
        let raw = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gui glyph atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_SIZE,
                height: ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let texture = bind_texture(
            gpu,
            &self.layout_texture,
            &self.sampler,
            &raw,
            (ATLAS_SIZE, ATLAS_SIZE),
        );
        self.atlas = Some(GlyphAtlas {
            raw,
            texture: Rc::clone(&texture),
            x: size.0,
            y: 0,
            row: size.1,
        });
        (texture, (0, 0))
    }

    /// The uniform of a draw at `matrix` (its stage-pixel transform, as the vertices go through it).
    fn params(
        &self,
        ctx: &Ctx,
        matrix: M2,
        state: &ItemState,
        color: [f32; 4],
        mode: f32,
        inv: (f32, f32),
    ) -> Params {
        Params {
            row0: [matrix.a, matrix.c, matrix.tx, 0.0],
            row1: [matrix.b, matrix.d, matrix.ty, 0.0],
            mul: state.mul,
            add: state.add,
            color,
            // w: 1 for multiply, whose blend takes premultiplied colour
            info: [mode, inv.0, inv.1, if state.blend == 1 { 1.0 } else { 0.0 }],
            view: [ctx.size.0 as f32, ctx.size.1 as f32, 0.0, 0.0],
        }
    }

    /// The meshes of a shape's batches, uploaded on first use.
    fn batch_meshes(
        &mut self,
        gpu: &Gpu,
        shape: &Rc<TessellatedShape>,
    ) -> Vec<Option<Rc<GpuMesh>>> {
        let key = Rc::as_ptr(shape) as usize;
        let draws = self.draws;
        if let Some(entry) = self.meshes.get_mut(&key) {
            entry.used = draws;
            return entry.meshes.clone();
        }
        let meshes: Vec<Option<Rc<GpuMesh>>> = shape
            .batches
            .iter()
            .map(|batch| GpuMesh::from_batch(&gpu.device, batch).map(Rc::new))
            .collect();
        self.meshes.insert(
            key,
            MeshEntry {
                shape: Rc::clone(shape),
                meshes: meshes.clone(),
                used: draws,
            },
        );
        meshes
    }

    /// The gradient ramp for these records, uploaded on first use.
    fn ramp(&mut self, gpu: &Gpu, records: &[GradientRecord]) -> Rc<GpuTexture> {
        let mut key = Vec::with_capacity(records.len() * 5);
        for r in records {
            key.push(r.ratio);
            key.extend_from_slice(&r.color);
        }
        let key = TextureKey::Ramp(key);
        if let Some((texture, used)) = self.textures.get_mut(&key) {
            *used = self.draws;
            return Rc::clone(texture);
        }
        let mut pixels = Vec::with_capacity(256 * 4);
        for i in 0..256 {
            pixels.extend_from_slice(&sample_ramp(records, i as f32));
        }
        let texture = upload_texture(gpu, &self.layout_texture, &self.sampler, 256, 1, &pixels);
        self.textures.insert(key, (Rc::clone(&texture), self.draws));
        texture
    }

    /// The bitmap `name`: its texture (uploaded on first use) and where it is in that texture. None
    /// (logged once) if the image or its texture cannot be found.
    fn image(&mut self, ctx: &mut Ctx, name: &str) -> Option<(Rc<GpuTexture>, Placement)> {
        let Some((texture_name, mut place)) = ctx.images.locate(name) else {
            ctx.seen.push((name.to_string(), None, 0));
            self.warn(format!("bitmap {name:?} is not in the game"));
            return None;
        };
        let key = TextureKey::Image(texture_name.clone());
        let revision = ctx.images.revision(&texture_name);
        ctx.seen.push((
            name.to_string(),
            Some((texture_name.clone(), place)),
            revision,
        ));
        if self.revisions.get(&texture_name).copied().unwrap_or(0) != revision {
            // A live image changed: its old texture is dropped and the new one is uploaded below
            self.textures.remove(&key);
            self.revisions.insert(texture_name.clone(), revision);
        }
        let draws = self.draws;
        let texture = match self.textures.get_mut(&key) {
            Some((texture, used)) => {
                *used = draws;
                Rc::clone(texture)
            }
            None => {
                let Some(image) = ctx.images.load(&texture_name) else {
                    ctx.failed = true;
                    self.warn(format!(
                        "texture {texture_name:?} of {name:?} cannot be read"
                    ));
                    return None;
                };
                // An atlas is usually block-compressed (BC1/BC3) and kept without RGBA: `pixels` decodes it
                let pixels = image.pixels();
                if pixels.len() != image.width as usize * image.height as usize * 4 {
                    ctx.failed = true;
                    self.warn(format!("texture {texture_name:?} has the wrong size"));
                    return None;
                }
                let texture = upload_texture(
                    ctx.gpu,
                    &self.layout_texture,
                    &self.sampler,
                    image.width,
                    image.height,
                    &pixels,
                );
                self.textures.insert(key, (Rc::clone(&texture), draws));
                texture
            }
        };
        if place.size == (0, 0) {
            place.size = texture.size;
        }
        Some((texture, place))
    }

    fn warn(&mut self, message: String) {
        if self.warned.insert(message.clone()) {
            eprintln!("gui: {message}");
        }
    }

    /// Record the frame: one render pass, a draw per item, uniforms written up front.
    fn render(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        size: (u32, u32),
        draws: &[Draw],
        clear: Option<[f64; 4]>,
    ) -> usize {
        if draws.is_empty() && clear.is_none() {
            return 0;
        }
        self.ensure_uniforms(gpu, draws.len());
        if let Some(size) = NonZeroU64::new((draws.len() * SLOT) as u64) {
            let mut staging = gpu.queue.write_buffer_with(&self.uniforms, 0, size)
                .expect("GUI uniform staging buffer");
            for (slot, draw) in staging.chunks_exact_mut(SLOT).zip(draws) {
                let (data, pad) = slot.split_at_mut(PARAMS_SIZE as usize);
                data.copy_from_slice(bytemuck::bytes_of(&draw.params));
                pad.fill(0);
            }
        }

        let mut prepared = None;
        for draw in draws {
            let key = (draw.blend, draw.stencil);
            if prepared != Some(key) {
                self.ensure_pipeline(gpu, draw.blend, draw.stencil);
                prepared = Some(key);
            }
        }
        self.ensure_stencil(gpu, size);
        let stencil = &self.stencil.as_ref().expect("the stencil buffer exists").1;

        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gui") });
        {
            let load = match clear {
                Some([r, g, b, a]) => wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a }),
                None => wgpu::LoadOp::Load,
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: stencil,
                    depth_ops: None,
                    stencil_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0),
                        store: wgpu::StoreOp::Discard,
                    }),
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            let mut active_pipeline = None;
            let mut active_texture: Option<&Rc<GpuTexture>> = None;
            let mut active_mesh: Option<&Rc<GpuMesh>> = None;
            let mut active_stencil = None;
            // Preserve the display list's ordering while keeping unchanged bindings in place.
            for (i, draw) in draws.iter().enumerate() {
                let key = (draw.blend, draw.stencil);
                if active_pipeline != Some(key) {
                    pass.set_pipeline(&self.pipelines[&key]);
                    active_pipeline = Some(key);
                }
                pass.set_bind_group(0, &self.uniform_bind, &[(i * SLOT) as u32]);
                if !active_texture.is_some_and(|texture| Rc::ptr_eq(texture, &draw.texture)) {
                    pass.set_bind_group(1, &draw.texture.bind, &[]);
                    active_texture = Some(&draw.texture);
                }
                if active_stencil != Some(draw.stencil_ref) {
                    pass.set_stencil_reference(draw.stencil_ref);
                    active_stencil = Some(draw.stencil_ref);
                }
                if !active_mesh.is_some_and(|mesh| Rc::ptr_eq(mesh, &draw.mesh)) {
                    pass.set_vertex_buffer(0, draw.mesh.vertices.slice(..));
                    pass.set_index_buffer(draw.mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    active_mesh = Some(&draw.mesh);
                }
                pass.draw_indexed(0..draw.mesh.count, 0, 0..1);
            }
        }
        gpu.queue.submit(Some(encoder.finish()));
        draws.len()
    }

    fn ensure_uniforms(&mut self, gpu: &Gpu, draws: usize) {
        if draws <= self.uniform_slots {
            return;
        }
        self.uniform_slots = draws.next_power_of_two();
        self.uniforms = create_uniforms(&gpu.device, self.uniform_slots);
        self.uniform_bind = uniform_bind_group(&gpu.device, &self.layout_uniform, &self.uniforms);
    }

    fn ensure_stencil(&mut self, gpu: &Gpu, size: (u32, u32)) {
        if matches!(&self.stencil, Some((s, _)) if *s == size) {
            return;
        }
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gui stencil"),
            size: wgpu::Extent3d {
                width: size.0.max(1),
                height: size.1.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: STENCIL_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        self.stencil = Some((
            size,
            texture.create_view(&wgpu::TextureViewDescriptor::default()),
        ));
    }

    /// Make the pipeline for a blend and stencil mode, if it is not made yet.
    fn ensure_pipeline(&mut self, gpu: &Gpu, blend: u8, stencil: u8) {
        if self.pipelines.contains_key(&(blend, stencil)) {
            return;
        }
        let (compare, pass_op, write_mask, writes) = match stencil {
            STENCIL_TEST => (
                wgpu::CompareFunction::Equal,
                wgpu::StencilOperation::Keep,
                0,
                wgpu::ColorWrites::ALL,
            ),
            STENCIL_PUSH | STENCIL_POP => (
                wgpu::CompareFunction::Equal,
                if stencil == STENCIL_PUSH {
                    wgpu::StencilOperation::IncrementClamp
                } else {
                    wgpu::StencilOperation::DecrementClamp
                },
                0xff,
                wgpu::ColorWrites::empty(),
            ),
            _ => (
                wgpu::CompareFunction::Always,
                wgpu::StencilOperation::Keep,
                0,
                wgpu::ColorWrites::ALL,
            ),
        };
        let face = wgpu::StencilFaceState {
            compare,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op,
        };
        let pipeline = gpu
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("gui"),
                layout: Some(&self.pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &self.shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &VERTEX_ATTRIBUTES,
                    }],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: STENCIL_FORMAT,
                    depth_write_enabled: false,
                    depth_compare: wgpu::CompareFunction::Always,
                    stencil: wgpu::StencilState {
                        front: face,
                        back: face,
                        read_mask: 0xff,
                        write_mask,
                    },
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.format,
                        blend: Some(blend_state(blend)),
                        write_mask: writes,
                    })],
                }),
                multiview: None,
                cache: None,
            });
        self.pipelines.insert((blend, stencil), pipeline);
    }
}

impl GpuMesh {
    fn new(device: &wgpu::Device, vertices: &[Vertex], indices: &[u32]) -> GpuMesh {
        GpuMesh {
            vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("gui vertices"),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            }),
            indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("gui indices"),
                contents: bytemuck::cast_slice(indices),
                usage: wgpu::BufferUsages::INDEX,
            }),
            count: indices.len() as u32,
        }
    }

    /// The mesh of a batch: its vertices with their uvs, and its triangles. None for an empty batch.
    fn from_batch(device: &wgpu::Device, batch: &Batch) -> Option<GpuMesh> {
        if batch.indices.len() < 3 || batch.vertices.is_empty() {
            return None;
        }
        let vertices: Vec<Vertex> = batch
            .vertices
            .iter()
            .enumerate()
            .map(|(i, pos)| Vertex {
                pos: *pos,
                uv: batch.uvs.get(i).copied().unwrap_or([0.0, 0.0]),
            })
            .collect();
        let indices: Vec<u32> = batch
            .indices
            .iter()
            .copied()
            .take(batch.indices.len() / 3 * 3)
            .collect();
        Some(GpuMesh::new(device, &vertices, &indices))
    }
}

/// The blend state of a blend mode (see [`blend_index`]).
fn blend_state(blend: u8) -> wgpu::BlendState {
    use wgpu::{BlendComponent, BlendFactor as F, BlendOperation as Op};
    let c = |src, dst, op| BlendComponent {
        src_factor: src,
        dst_factor: dst,
        operation: op,
    };
    let alpha = c(F::One, F::OneMinusSrcAlpha, Op::Add);
    match blend {
        // multiply
        1 => wgpu::BlendState {
            color: c(F::Dst, F::OneMinusSrcAlpha, Op::Add),
            alpha,
        },
        // screen
        2 => wgpu::BlendState {
            color: c(F::One, F::OneMinusSrc, Op::Add),
            alpha,
        },
        // add
        3 => wgpu::BlendState {
            color: c(F::SrcAlpha, F::One, Op::Add),
            alpha: c(F::One, F::One, Op::Add),
        },
        // subtract: dst - src * alpha
        4 => wgpu::BlendState {
            color: c(F::SrcAlpha, F::One, Op::ReverseSubtract),
            alpha,
        },
        _ => wgpu::BlendState {
            color: c(F::SrcAlpha, F::OneMinusSrcAlpha, Op::Add),
            alpha,
        },
    }
}

/// The blend index of a Flash blend mode: 0 normal, 1 multiply, 2 screen, 3 add, 4 subtract.
/// Modes not drawn specially (lighten, difference, ...) are normal.
fn blend_index(mode: u8) -> u8 {
    match mode {
        3 => 1,
        4 => 2,
        8 => 3,
        9 => 4,
        _ => 0,
    }
}

/// The state of an item before its mask (if any) is applied: its blend mode and colour transform.
fn item_state(item: &DrawItem) -> ItemState {
    ItemState {
        blend: blend_index(item.blend),
        stencil: STENCIL_NONE,
        stencil_ref: 0,
        mul: item.color.mul,
        add: item.color.add,
    }
}

/// Colour stop `r` of a gradient ramp: the records interpolated linearly, clamped at both ends.
fn sample_ramp(records: &[GradientRecord], r: f32) -> [u8; 4] {
    let (Some(first), Some(last)) = (records.first(), records.last()) else {
        return [0; 4];
    };
    if r <= f32::from(first.ratio) {
        return first.color;
    }
    if r >= f32::from(last.ratio) {
        return last.color;
    }
    let next = records
        .iter()
        .position(|rec| f32::from(rec.ratio) > r)
        .unwrap_or(records.len() - 1);
    let (a, b) = (&records[next.saturating_sub(1)], &records[next]);
    let span = f32::from(b.ratio) - f32::from(a.ratio);
    let t = if span > 0.0 {
        (r - f32::from(a.ratio)) / span
    } else {
        0.0
    };
    let mut out = [0u8; 4];
    for (i, o) in out.iter_mut().enumerate() {
        *o = (f32::from(a.color[i]) + (f32::from(b.color[i]) - f32::from(a.color[i])) * t).round()
            as u8;
    }
    out
}

fn rgba(c: [u8; 4]) -> [f32; 4] {
    [
        f32::from(c[0]) / 255.0,
        f32::from(c[1]) / 255.0,
        f32::from(c[2]) / 255.0,
        f32::from(c[3]) / 255.0,
    ]
}

/// Upload RGBA8 pixels as a texture, with the bind group that samples it.
fn upload_texture(
    gpu: &Gpu,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Rc<GpuTexture> {
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gui texture"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    gpu.queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * width),
            rows_per_image: Some(height),
        },
        size,
    );
    bind_texture(gpu, layout, sampler, &texture, (width, height))
}

/// The bind group that samples `texture` (of `size`) with `sampler`.
fn bind_texture(
    gpu: &Gpu,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    texture: &wgpu::Texture,
    size: (u32, u32),
) -> Rc<GpuTexture> {
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gui texture"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    Rc::new(GpuTexture { bind, size })
}

/// A glyph's scale, quantized (see [`GLYPH_SCALE_STEPS`]).
fn quantize_scale(scale: f32) -> f32 {
    ((scale.ln() * GLYPH_SCALE_STEPS).round() / GLYPH_SCALE_STEPS).exp()
}

/// Whether point `p` is in triangle `tri`, on either side (glyph triangles have either winding).
fn in_triangle(tri: &[[f32; 2]; 3], p: [f32; 2]) -> bool {
    let edge =
        |a: [f32; 2], b: [f32; 2]| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
    let (d0, d1, d2) = (
        edge(tri[0], tri[1]),
        edge(tri[1], tri[2]),
        edge(tri[2], tri[0]),
    );
    (d0 >= 0.0 && d1 >= 0.0 && d2 >= 0.0) || (d0 <= 0.0 && d1 <= 0.0 && d2 <= 0.0)
}

/// A rasterised glyph: the offset of its top-left pixel, its size, and its alpha by pixel.
type RasterGlyph = ((i32, i32), (u32, u32), Vec<u8>);

/// The coverage of a glyph's outline, drawn at `scale` device pixels per glyph unit with its origin
/// at `phase` within a pixel. The result is the offset of its top-left pixel from the origin's
/// pixel, its size in pixels, and the alpha of each pixel (row by row). Each pixel is measured by
/// [`GLYPH_SAMPLES`] squared sub-samples. None if the outline has no triangles.
fn rasterize_glyph(
    shape: &TessellatedShape,
    scale: (f32, f32),
    phase: (f32, f32),
) -> Option<RasterGlyph> {
    let mut tris: Vec<[[f32; 2]; 3]> = Vec::new();
    for batch in shape.batches.iter().filter(|b| !b.is_line) {
        for t in batch.indices.as_chunks::<3>().0 {
            let Some(points) = t
                .iter()
                .map(|&i| batch.vertices.get(i as usize).copied())
                .collect::<Option<Vec<[f32; 2]>>>()
            else {
                continue;
            };
            let tri = [0, 1, 2].map(|k| {
                let v = points[k];
                [phase.0 + v[0] * scale.0, phase.1 + v[1] * scale.1]
            });
            let area = (tri[1][0] - tri[0][0]) * (tri[2][1] - tri[0][1])
                - (tri[1][1] - tri[0][1]) * (tri[2][0] - tri[0][0]);
            if area.abs() > 1e-12 {
                tris.push(tri);
            }
        }
    }
    if tris.is_empty() {
        return None;
    }
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for tri in &tris {
        for p in tri {
            for a in 0..2 {
                lo[a] = lo[a].min(p[a]);
                hi[a] = hi[a].max(p[a]);
            }
        }
    }
    let origin = (lo[0].floor() as i32, lo[1].floor() as i32);
    let size = (
        (hi[0].ceil() as i32 - origin.0).max(1) as u32,
        (hi[1].ceil() as i32 - origin.1).max(1) as u32,
    );
    // The sub-samples of each pixel that are inside the outline, one bit each
    let n = GLYPH_SAMPLES;
    let mut bits = vec![0u32; (size.0 * size.1) as usize];
    for tri in &tris {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in tri {
            x0 = x0.min(p[0]);
            y0 = y0.min(p[1]);
            x1 = x1.max(p[0]);
            y1 = y1.max(p[1]);
        }
        let px0 = (x0 - origin.0 as f32).floor().max(0.0) as u32;
        let py0 = (y0 - origin.1 as f32).floor().max(0.0) as u32;
        let px1 = ((x1 - origin.0 as f32).ceil().max(0.0) as u32).min(size.0);
        let py1 = ((y1 - origin.1 as f32).ceil().max(0.0) as u32).min(size.1);
        for py in py0..py1 {
            for px in px0..px1 {
                let mut mask = 0u32;
                for s in 0..n * n {
                    let p = [
                        origin.0 as f32 + px as f32 + ((s % n) as f32 + 0.5) / n as f32,
                        origin.1 as f32 + py as f32 + ((s / n) as f32 + 0.5) / n as f32,
                    ];
                    if in_triangle(tri, p) {
                        mask |= 1 << s;
                    }
                }
                bits[(py * size.0 + px) as usize] |= mask;
            }
        }
    }
    let total = (n * n) as f32;
    let alpha = bits
        .iter()
        .map(|mask| (mask.count_ones() as f32 * 255.0 / total).round() as u8)
        .collect();
    Some((origin, size, alpha))
}

fn create_uniforms(device: &wgpu::Device, slots: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gui uniforms"),
        size: (slots * SLOT) as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn uniform_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    buffer: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gui uniforms"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer,
                offset: 0,
                size: NonZeroU64::new(PARAMS_SIZE),
            }),
        }],
    })
}

/// Draw the stage into `texture` (the size of a target made by [`offscreen_target`]) and read it
/// back as an image: the offscreen path for screenshots.
pub fn read_back(gpu: &Gpu, texture: &wgpu::Texture, size: (u32, u32)) -> Result<image::RgbaImage> {
    let (width, height) = size;
    if width == 0 || height == 0 {
        bail!("image size must be non-zero");
    }
    let unpadded = 4 * width;
    let padded =
        unpadded.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gui readback"),
        size: u64::from(padded) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("gui readback"),
        });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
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
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit(Some(encoder.finish()));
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
    // A window's surface is BGRA (macOS): the picture's red and blue swap places.
    if matches!(
        texture.format(),
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
    ) {
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }
    image::RgbaImage::from_raw(width, height, pixels).context("building the image")
}

/// A colour target that [`read_back`] can read, of `size` pixels.
pub fn offscreen_target(gpu: &Gpu, size: (u32, u32)) -> wgpu::Texture {
    offscreen_target_as(gpu, size, crate::gpu::OFFSCREEN_FORMAT)
}

/// A colour target of `format` (the window's surface format, for a screenshot of the window) that
/// [`read_back`] can read, of `size` pixels.
pub fn offscreen_target_as(
    gpu: &Gpu,
    size: (u32, u32),
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gui offscreen"),
        size: wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

#[cfg(test)]
mod tests {
    use super::{
        offscreen_target, offscreen_target_as, read_back, sweep, GuiRenderer, ImageSource,
        Placement, KEEP_DRAWS,
    };
    use flash::movie::wrap_words;
    use std::collections::HashMap;

    /// A window's surface is BGRA, and a screenshot of it reads back in RGBA: a pure red texel is
    /// stored as bytes [B, G, R, A] = [0, 0, 255, 255] and comes back as [255, 0, 0, 255] (pass 219:
    /// the screenshot step panicked on the format, and before that the red and blue swapped).
    #[test]
    fn a_bgra_target_reads_back_in_rgba_order() {
        let Ok(gpu) = crate::gpu::headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let size = (4, 4);
        let texture = offscreen_target_as(&gpu, size, wgpu::TextureFormat::Bgra8Unorm);
        let bytes: Vec<u8> = (0..16).flat_map(|_| [0u8, 0, 255, 255]).collect();
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(16),
                rows_per_image: Some(4),
            },
            wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
        );
        let image = read_back(&gpu, &texture, size).expect("reading back");
        assert_eq!(image.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(image.get_pixel(3, 3).0, [255, 0, 0, 255]);
    }

    #[test]
    fn a_paragraph_wraps_at_spaces_and_keeps_its_glyphs_in_order() {
        // Every glyph is 10 units wide, and the units are twips: a line holds 4 of them
        let glyphs: HashMap<u16, Option<f32>> =
            "abcde ".chars().map(|c| (c as u16, Some(10.0))).collect();
        assert_eq!(
            wrap_words("aa bb cc", &glyphs, 1.0, 45.0),
            vec!["aa ", "bb ", "cc"]
        );
        assert_eq!(wrap_words("aa bb", &glyphs, 1.0, 45.0), vec!["aa ", "bb"]);
        assert_eq!(
            wrap_words("", &glyphs, 1.0, 45.0),
            vec![""],
            "an empty paragraph keeps its line"
        );
        assert_eq!(
            wrap_words("aaaaaaaa", &glyphs, 1.0, 45.0),
            vec!["aaaaaaaa"],
            "a word too long stays whole"
        );
        let lines = wrap_words("aa bb cc dd ee", &glyphs, 1.0, 45.0);
        assert_eq!(lines.concat(), "aa bb cc dd ee");
    }

    /// The caches keep the entries used in the last `KEEP_DRAWS` draws, and no others: a cache
    /// that animated shapes filled every frame stays at the working set.
    /// A glyph of one triangle, with the given corners in glyph units.
    fn triangle_glyph(corners: [[f32; 2]; 3]) -> flash::tess::TessellatedShape {
        flash::tess::TessellatedShape {
            batches: vec![flash::tess::Batch {
                style: 1,
                is_line: false,
                fill: flash::tess::FillKind::Solid([255; 4]),
                vertices: corners.to_vec(),
                uvs: vec![[0.0; 2]; 3],
                indices: vec![0, 1, 2],
            }],
        }
    }

    /// The triangle (0,0), (4,0), (0,4) has a diagonal edge. Its pixels on that edge are partly
    /// covered, so their alpha is neither 0 nor 255: the glyph is anti-aliased, not stair-stepped.
    #[test]
    fn a_glyph_edge_is_anti_aliased() {
        let shape = triangle_glyph([[0.0, 0.0], [4.0, 0.0], [0.0, 4.0]]);
        let (origin, size, alpha) =
            super::rasterize_glyph(&shape, (1.0, 1.0), (0.0, 0.0)).expect("a glyph");
        assert_eq!((origin, size), ((0, 0), (4, 4)));
        let at = |x: u32, y: u32| alpha[(y * size.0 + x) as usize];
        assert_eq!(at(0, 0), 255, "the corner is inside");
        assert_eq!(at(3, 3), 0, "the far corner is outside");
        for (x, y) in [(2, 1), (3, 0)] {
            let a = at(x, y);
            assert!(a > 0 && a < 255, "pixel ({x}, {y}) has alpha {a}");
        }
    }

    /// A glyph covers its area whatever its phase within the pixel and whichever way its triangles
    /// wind. A rectangle whose edges fall on quarter pixels is covered exactly (each quarter-pixel
    /// cell holds one sub-sample), and a triangle to within its sub-sampled edge pixels.
    #[test]
    fn a_glyph_covers_its_area_at_any_phase_and_winding() {
        let rect_glyph = |corners: [[f32; 2]; 4]| flash::tess::TessellatedShape {
            batches: vec![flash::tess::Batch {
                style: 1,
                is_line: false,
                fill: flash::tess::FillKind::Solid([255; 4]),
                vertices: corners.to_vec(),
                uvs: vec![[0.0; 2]; 4],
                indices: vec![0, 1, 2, 0, 2, 3],
            }],
        };
        let rect = [[0.0, 0.0], [3.5, 0.0], [3.5, 2.25], [0.0, 2.25]];
        let mut mirrored = rect;
        mirrored.reverse();
        for shape in [rect_glyph(rect), rect_glyph(mirrored)] {
            for phase in [(0.0, 0.0), (0.25, 0.5), (0.75, 0.25)] {
                let (_, _, alpha) =
                    super::rasterize_glyph(&shape, (1.0, 1.0), phase).expect("a glyph");
                let area: f32 = alpha.iter().map(|&a| f32::from(a) / 255.0).sum();
                assert!(
                    (area - 3.5 * 2.25).abs() < 0.02,
                    "phase {phase:?}: area {area}"
                );
            }
        }
        let corners = [[0.0, 0.0], [4.0, 0.0], [0.0, 4.0]];
        let mut reversed = corners;
        reversed.swap(1, 2);
        for shape in [triangle_glyph(corners), triangle_glyph(reversed)] {
            for phase in [(0.0, 0.0), (0.25, 0.5), (0.75, 0.25)] {
                let (_, _, alpha) =
                    super::rasterize_glyph(&shape, (1.0, 1.0), phase).expect("a glyph");
                let area: f32 = alpha.iter().map(|&a| f32::from(a) / 255.0).sum();
                assert!((area - 8.0).abs() < 0.75, "phase {phase:?}: area {area}");
            }
        }
    }

    /// A glyph's scale is quantized to within a fraction of a percent, so the quad matches the
    /// outline's size, and a glyph that does not change size keeps its cache key.
    #[test]
    fn a_glyph_scale_is_quantized_within_a_fraction_of_a_percent() {
        for scale in [0.0007f32, 0.0117, 0.5, 1.0, 3.7, 24.0] {
            let q = super::quantize_scale(scale);
            assert!((q / scale - 1.0).abs() < 0.002, "{scale} became {q}");
            assert_eq!(super::quantize_scale(q), q);
        }
    }

    #[test]
    fn caches_are_swept_to_the_recent_draws() {
        let mut cache: HashMap<usize, u64> = (0..1000).map(|i| (i, i as u64)).collect();
        sweep(&mut cache, 1000, |used| *used);
        assert!(cache.contains_key(&999));
        assert!(
            cache.len() <= KEEP_DRAWS as usize + 1,
            "{} kept",
            cache.len()
        );
        assert!(!cache.contains_key(&0));
    }

    /// Images by name: each name is a swatch of its colour, and each texture has the revision it last changed at.
    #[derive(Default)]
    struct Swatches {
        colors: HashMap<String, [u8; 4]>,
        revisions: HashMap<String, u64>,
    }

    impl ImageSource for Swatches {
        fn locate(&mut self, name: &str) -> Option<(String, Placement)> {
            Some((name.to_string(), Placement::whole()))
        }

        fn load(&mut self, texture: &str) -> Option<crate::scene::Texture> {
            let color = self.colors.get(texture).copied()?;
            Some(crate::scene::Texture {
                name: texture.to_string(),
                width: 2,
                height: 2,
                rgba: color.repeat(4),
                compressed: None,
            })
        }

        fn revision(&self, texture: &str) -> u64 {
            self.revisions.get(texture).copied().unwrap_or(0)
        }
    }

    #[test]
    fn stencil_intersects_nested_masks_and_restores_the_outer_mask() {
        use super::{Ctx, M2};
        use flash::avm::ClipId;
        use flash::gfx::{Movie, Rect};
        use flash::movie::{Affine, Content, DrawItem, LoadedImage, NoExternal, Player};
        use std::rc::Rc;

        let Ok(gpu) = crate::gpu::headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let size = (32, 16);
        let player = Player::new(
            Movie {
                frame_size: Rect::default(),
                frame_rate: 30.0,
                frame_count: 1,
                background_color: [0, 0, 0],
                file_attributes: Default::default(),
                exporter_info: None,
                characters: HashMap::new(),
                exports: HashMap::new(),
                imports: HashMap::new(),
                timeline: vec![Default::default()],
                scaling_grids: HashMap::new(),
                warnings: Vec::new(),
            },
            Box::new(NoExternal),
        );
        let image = |name: &str, x, y, width, height| DrawItem {
            clip: ClipId(0),
            transform: Affine {
                a: 0.05,
                b: 0.0,
                c: 0.0,
                d: 0.05,
                tx: x,
                ty: y,
            },
            color: Default::default(),
            blend: 0,
            depth: 0,
            masks: Vec::new(),
            grid: None,
            content: Content::Image(LoadedImage {
                name: name.into(),
                width,
                height,
            }),
        };
        let outer: Rc<[DrawItem]> = Rc::from([image("red", 0.0, 0.0, 20.0, 16.0)]);
        let inner = Rc::from([image("red", 10.0, 0.0, 18.0, 16.0)]);
        let right = Rc::from([image("red", 24.0, 0.0, 8.0, 16.0)]);
        let list = [
            DrawItem {
                masks: vec![Rc::clone(&outer), inner],
                ..image("red", 0.0, 0.0, 32.0, 8.0)
            },
            DrawItem {
                masks: vec![outer],
                ..image("green", 0.0, 8.0, 32.0, 8.0)
            },
            DrawItem {
                masks: vec![right],
                ..image("blue", 0.0, 8.0, 32.0, 8.0)
            },
        ];
        let (red, green, blue, black) = (
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [0, 0, 0, 255],
        );
        let mut images = Swatches::default();
        for (name, color) in [("red", red), ("green", green), ("blue", blue)] {
            images.colors.insert(name.into(), color);
        }

        let mut ctx = Ctx {
            gpu: &gpu,
            player: &player,
            images: &mut images,
            size,
            seen: Vec::new(),
            failed: false,
        };
        let mut gui = GuiRenderer::new(&gpu, crate::gpu::OFFSCREEN_FORMAT);
        let (draws, _) = gui.build(&mut ctx, M2::IDENTITY, false, &list, Vec::new());
        let target = offscreen_target(&gpu, size);
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        gui.render(&gpu, &view, size, &draws, Some([0.0, 0.0, 0.0, 1.0]));
        let rgba = read_back(&gpu, &target, size).unwrap();
        for (x, y, expected) in [
            (4, 4, black),
            (14, 4, red),
            (22, 4, black),
            (4, 12, green),
            (14, 12, green),
            (22, 12, black),
            (26, 12, blue),
        ] {
            assert_eq!(rgba.get_pixel(x, y).0, expected, "pixel ({x}, {y})");
        }
    }

    /// Pass 449: a movie's build is kept while its list, size and images are unchanged, and a kept build
    /// draws what a fresh build draws, after the list changes (a clip's image is another) and after an
    /// image changes under the same list (its revision).
    #[test]
    fn a_cached_build_draws_what_a_fresh_build_draws_after_a_change() {
        use flash::avm::ClipId;
        use flash::gfx::{
            Character, Control, FileAttributes, Frame, Matrix, Movie, PlaceObject, Rect, Sprite,
        };
        use flash::movie::{NoExternal, Player};

        let Ok(gpu) = crate::gpu::headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let size = (400, 300);
        let movie = Movie {
            frame_size: Rect {
                x: 0,
                y: 0,
                width: 400 * 20,
                height: 300 * 20,
            },
            frame_rate: 30.0,
            frame_count: 1,
            background_color: [0, 0, 0],
            file_attributes: FileAttributes::default(),
            exporter_info: None,
            characters: HashMap::from([(
                1,
                Character::Sprite(Sprite {
                    frame_count: 1,
                    frames: vec![Frame::default()],
                }),
            )]),
            exports: HashMap::new(),
            imports: HashMap::new(),
            timeline: vec![Frame {
                controls: vec![
                    Control::PlaceObject(PlaceObject {
                        depth: 1,
                        character_id: Some(1),
                        name: Some("box".to_string()),
                        matrix: Some(Matrix {
                            tx: 100.0 * 20.0,
                            ty: 100.0 * 20.0,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    Control::PlaceObject(PlaceObject {
                        depth: 2,
                        character_id: Some(1),
                        name: Some("other".to_string()),
                        matrix: Some(Matrix {
                            tx: 250.0 * 20.0,
                            ty: 100.0 * 20.0,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                ],
                ..Default::default()
            }],
            scaling_grids: Default::default(),
            warnings: Vec::new(),
        };
        let mut player = Player::new(movie, Box::new(NoExternal));
        let box_clip: ClipId = player.find_by_name("box")[0];
        let other_clip: ClipId = player.find_by_name("other")[0];
        let target = offscreen_target(&gpu, size);
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let clear = Some([0.0, 0.0, 0.0, 1.0]);
        let (red, green, blue, yellow) = (
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 0, 255],
        );
        let mut images = Swatches::default();
        for (name, color) in [
            ("red", red),
            ("green", green),
            ("blue", blue),
            ("yellow", yellow),
        ] {
            images.colors.insert(name.to_string(), color);
        }
        let mut cached = GuiRenderer::new(&gpu, crate::gpu::OFFSCREEN_FORMAT);
        player.set_clip_image(box_clip, "red", 40.0, 40.0);
        player.set_clip_image(other_clip, "blue", 40.0, 40.0);

        // The first build is kept, and a second draw of the same list uses it
        cached.draw(&gpu, &view, size, &player, &mut images, clear);
        cached.draw(&gpu, &view, size, &player, &mut images, clear);

        // One item changes (the box's image): it is built again, and the other item keeps its draws
        player.set_clip_image(box_clip, "green", 40.0, 40.0);
        cached.draw(&gpu, &view, size, &player, &mut images, clear);
        let after_list = read_back(&gpu, &target, size).expect("reading back");
        let mut fresh = GuiRenderer::new(&gpu, crate::gpu::OFFSCREEN_FORMAT);
        fresh.draw(&gpu, &view, size, &player, &mut images, clear);
        let fresh_list = read_back(&gpu, &target, size).expect("reading back");
        assert_eq!(after_list.get_pixel(120, 120).0, green);
        assert_eq!(after_list.get_pixel(270, 120).0, blue);
        assert_eq!(after_list.as_raw(), fresh_list.as_raw());

        // The list is the same, and one texture changes under it: its revision says so
        images.colors.insert("blue".to_string(), yellow);
        images.revisions.insert("blue".to_string(), 1);
        cached.draw(&gpu, &view, size, &player, &mut images, clear);
        let after_revision = read_back(&gpu, &target, size).expect("reading back");
        let mut fresh = GuiRenderer::new(&gpu, crate::gpu::OFFSCREEN_FORMAT);
        fresh.draw(&gpu, &view, size, &player, &mut images, clear);
        let fresh_revision = read_back(&gpu, &target, size).expect("reading back");
        assert_eq!(after_revision.get_pixel(270, 120).0, yellow);
        assert_eq!(after_revision.get_pixel(120, 120).0, green);
        assert_eq!(after_revision.as_raw(), fresh_revision.as_raw());
    }
}
