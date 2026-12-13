//! Sun shadows: two partitions of the camera's depth range, each a depth map rendered from the sun.
//!
//! The partition split is a plane of constant view depth (`Fit::split`), as the engine's shaders
//! select between two shadow maps by the sign of a plane distance (see `shader.wgsl`, `sun_visibility`).
//! Partition 0 is the near one (view depth up to the split) and partition 1 the far one.
//!
//! Each partition is an orthographic depth map fitted to its slice of the camera frustum, seen from
//! the sun. Its xy extent is the slice's, snapped to the texel grid so the shadows do not shimmer as
//! the camera moves. Its depth range covers the whole scene, so a caster outside the slice still
//! shadows what is inside it.
//!
//! Casters are the opaque draws whose mesh has CastRuntimeShadow (alpha-tested cards cut out, skinned
//! draws posed), drawn with the main vertex stages. A solid caster has no fragment stage at all, so the GPU keeps its early
//! hidden-surface removal; an alpha-tested one has `fs_shadow`, which discards its clear texels.
//! The depth maps are a single `Depth32Float` array of two layers, sampled with a comparison sampler.

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

use glam::{Mat4, Vec2, Vec3, Vec4};

use crate::camera::Frustum;
use crate::gpu::{self, Bound, Gpu, GpuDraw, GpuScene, GpuTiming, DEPTH_FORMAT};
use crate::profile;
use crate::scene::{Aabb, Influence, Lighting, PointLightSource, Surface, Vertex};

/// `VideoOptions.EnableShadows` (exe default 1, registration `0x5e7dd0`): off makes the next renderer without the sun's
/// shadow maps. Set with [`set_enabled`] before the renderer is made; `ORIGINS_SHADOWS=0` switches them off too.
static OPTION_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Set the `EnableShadows` option for the renderers made from now on.
pub fn set_enabled(on: bool) {
    OPTION_ENABLED.store(on, Ordering::Relaxed);
}

/// Counts the changes to the static casters of any scene: a scene uploaded, or the transform of a
/// static caster set. The static maps are rendered again when it differs from the count they were
/// rendered at. A global count, so a scene replaced by another is never mistaken for it. A hidden
/// caster does not count: its shadow stays in the map (see `Shadows::render_static`).
pub(crate) static STATIC_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Number of shadow partitions: near and far. The engine's shaders sample two shadow maps.
pub const PARTITIONS: usize = 2;
pub(crate) const LOCAL_LIGHTS: usize = 2;
const LOCAL_FACES: usize = 6;
const PROJECTION_SIZE: usize = std::mem::size_of::<[[f32; 4]; 4]>();
pub(crate) type LocalShadow = (PointLightSource, [Mat4; LOCAL_FACES]);

/// The default side of each depth map in texels, `ORIGINS_SHADOW_MAP` overrides it.
pub const DEFAULT_SIZE: u32 = 2048;

/// The partition box is at least this many times the view slice it covers (see `fit`).
const STABLE_MARGIN: f32 = 1.25;

/// The partition box's centre moves in steps of this fraction of its side (see `fit`).
const STABLE_GRID: u32 = 8;

/// The view depth in metres where the near partition ends. Not in the install: a guess, chosen so
/// the character at the play camera's distance has a fine map and the far scene a coarse one.
pub const SPLIT_DISTANCE: f32 = 25.0;

/// `g_vCameraPosition.w` (CP), which `static1.psh` saturates and turns into the share of the baked
/// lightmap RGB that the sun's shadow takes: `w = 1 - K * (1 - visibility)`, `K = 0.15 + 0.35 * CP`.
/// The engine stores `camera->vtable[0x98]()` into the view struct's position vector (`FUN_004597d0`,
/// `FUN_004656c0`); that getter returns the camera's field at +0x138, which the camera constructor
/// (`FUN_00465da0`) zeroes and whose setter (vtable +0x24) has no call site that was found
/// (`NOTES.md`, "Pass 253"). So CP itself is a choice: 1 (the saturated value) puts the shadows of the 21
/// census frames closer to the originals than 0 does (the lifted blacks, 12 slots, fall to 9, the sunlit
/// slots 2 and 4 go from 1.08 and 1.00 to 1.00 and 0.95). `ORIGINS_CP` overrides it.
pub const CAMERA_POSITION_W: f32 = 1.0;

/// The UV offsets of the receiver's taps in `static1.psh` (`c33.xy`, `c33.zw`, `c34.xy`, `c34.zw`), after the
/// centre tap. `sun_visibility` in `shader.wgsl` holds the same numbers.
pub const RECEIVER_OFFSETS: [[f32; 2]; 4] = [
    [-0.00141302, -0.000598593],
    [0.00141838, -0.00115336],
    [-0.000141276, -0.00139408],
    [0.000517439, 0.000440816],
];

/// How many taps `static1.psh` averages from the partition `layer` (0 near, 1 far). Decoded in pass 460: the
/// far map (`smpShadowPartition2`, s15) compares the centre and the first three offsets and averages them with
/// weight 0.25 (`c30.y`); the near map (s7) reads the centre's depth and five blurred-moment taps with weight
/// 0.2 (`c35.x`), of which the port has the five depth compares.
pub const fn receiver_taps(layer: usize) -> usize {
    if layer == 1 {
        4
    } else {
        5
    }
}

/// The lightmap's shadow strength `K` for the camera factor CP (see [`CAMERA_POSITION_W`]).
pub fn lightmap_shadow_k_for(cp: f32) -> f32 {
    0.15 + 0.35 * cp.clamp(0.0, 1.0)
}

/// The lightmap's shadow strength the renderer uses: `K` for `ORIGINS_CP`, or [`CAMERA_POSITION_W`].
pub fn lightmap_shadow_k() -> f32 {
    static K: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *K.get_or_init(|| {
        let cp = std::env::var("ORIGINS_CP")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(CAMERA_POSITION_W);
        lightmap_shadow_k_for(cp)
    })
}

/// Depth bias of the casters, as the depth stencil's constant and slope terms. Guessed: the engine's
/// bias is not in the shaders, and the value only has to keep surfaces from shadowing themselves.
const BIAS_CONSTANT: i32 = 2;
const BIAS_SLOPE: f32 = 2.0;

/// All light views share the main camera's read-only frame state. The separate matrix
/// slots let the encoder change projections without changing any queued buffer writes.
struct ViewUniforms {
    buffer: wgpu::Buffer,
    group: wgpu::BindGroup,
    stride: usize,
    upload: RefCell<Vec<u8>>,
}

impl ViewUniforms {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        camera: &wgpu::Buffer,
    ) -> Self {
        let align = device.limits().min_uniform_buffer_offset_alignment as usize;
        let stride = PROJECTION_SIZE.div_ceil(align) * align;
        let size = stride * (PARTITIONS + LOCAL_LIGHTS * LOCAL_FACES);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shadow view projections"),
            size: size as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shadow camera"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: camera.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &buffer,
                        offset: 0,
                        size: wgpu::BufferSize::new(PROJECTION_SIZE as u64),
                    }),
                },
            ],
        });
        Self { buffer, group, stride, upload: RefCell::new(vec![0; size]) }
    }

    fn local_offset(light: usize) -> usize {
        PARTITIONS + light * LOCAL_FACES
    }

    fn write(&self, queue: &wgpu::Queue, sun: Option<&Fit>, local: &[Option<LocalShadow>; LOCAL_LIGHTS]) {
        let mut bytes = self.upload.borrow_mut();
        let mut end = 0;
        let mut write = |slot: usize, vp: &Mat4| {
            let start = slot * self.stride;
            let matrix_end = start + PROJECTION_SIZE;
            bytes[start..matrix_end].copy_from_slice(bytemuck::bytes_of(&vp.to_cols_array_2d()));
            end = end.max(matrix_end);
        };
        if let Some(fit) = sun {
            for (i, vp) in fit.vp.iter().enumerate() {
                write(i, vp);
            }
        }
        for (light, local) in local.iter().enumerate() {
            if let Some((_, matrices)) = local {
                for (face, vp) in matrices.iter().enumerate() {
                    write(Self::local_offset(light) + face, vp);
                }
            }
        }
        if end != 0 {
            queue.write_buffer(&self.buffer, 0, &bytes[..end]);
        }
    }

    fn bind(&self, pass: &mut wgpu::RenderPass<'_>, slot: usize) {
        pass.set_bind_group(0, &self.group, &[(slot * self.stride) as u32]);
    }
}

fn layer_of(texture: &wgpu::Texture, i: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        label: Some("sun shadow layer"),
        dimension: Some(wgpu::TextureViewDimension::D2),
        base_array_layer: i,
        array_layer_count: Some(1),
        ..Default::default()
    })
}

fn depth_layers(texture: &wgpu::Texture) -> [wgpu::TextureView; PARTITIONS] {
    std::array::from_fn(|i| layer_of(texture, i as u32))
}

struct StaticMaps {
    texture: wgpu::Texture,
    layers: [wgpu::TextureView; PARTITIONS],
}

impl StaticMaps {
    fn new(device: &wgpu::Device, size: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sun shadow static casters"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: PARTITIONS as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let layers = depth_layers(&texture);
        Self { texture, layers }
    }
}

/// The depth maps of the sun and the pipelines that fill them.
pub struct Shadows {
    /// Whether the shadow pass runs at all (`ORIGINS_SHADOWS=0` turns it off).
    pub enabled: bool,
    views: ViewUniforms,
    pub(crate) blend_half_width: f32,
    /// The maps the main pass samples: each frame's static casters (copied from `static_maps`)
    /// and then its skinned casters.
    texture: wgpu::Texture,
    /// One layer per partition, each a depth attachment of the skinned casters' pass.
    layers: [wgpu::TextureView; PARTITIONS],
    /// Only exterior sun passes need the static depth cache. Portraits and indoor
    /// scenes should not allocate a second full-size array just to leave it idle.
    static_maps: OnceCell<StaticMaps>,
    /// The partitions and the static epoch (see [`STATIC_EPOCH`]) the cache was rendered for.
    cached: Cell<Option<([Mat4; PARTITIONS], u64)>>,
    /// The two layers as an array, sampled by the main pass through the camera group.
    pub sample_view: wgpu::TextureView,
    /// Comparison sampler: each tap is a lit or shadowed test with bilinear filtering.
    pub sampler: wgpu::Sampler,
    /// The casters that are not alpha-tested: no fragment stage.
    static_pipeline: wgpu::RenderPipeline,
    skinned_pipeline: wgpu::RenderPipeline,
    /// The alpha-tested casters: `fs_shadow` discards their clear texels.
    static_cutout_pipeline: wgpu::RenderPipeline,
    static_sun_cutout_pipeline: wgpu::RenderPipeline,
    skinned_cutout_pipeline: wgpu::RenderPipeline,
    actor_pipeline: wgpu::RenderPipeline,
    actor_cutout_pipeline: wgpu::RenderPipeline,
    /// The side of each map in texels.
    size: u32,
    local_layers: Vec<wgpu::TextureView>,
    pub local_view: wgpu::TextureView,
    pub local_enabled: bool,
}

/// The sun's light for a frame: the view-projection of each partition, and the plane that splits
/// them. A world point is in the far partition where `dot(split.xyz, p) + split.w > 0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub vp: [Mat4; PARTITIONS],
    pub split: Vec4,
    pub blend_half_width: f32,
    /// Local occlusion focus and radius for the optional indoor approximation, or None for sun maps.
    pub interior_light: Option<Vec4>,
}

impl Fit {
    pub(crate) fn actor_projection(&self) -> bool {
        self.interior_light.is_some_and(|light| light.w < 0.0)
    }

    fn partition_count(&self) -> usize {
        if self.actor_projection() {
            1
        } else {
            PARTITIONS
        }
    }
}

impl Shadows {
    /// The maps and pipelines. The shadow camera group excludes the maps so a pass never
    /// binds the depth texture it is writing to.
    pub(crate) fn new(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        [static_layout, skinned_layout]: &[wgpu::PipelineLayout; 2],
        [static_cutout, skinned_cutout]: &[wgpu::PipelineLayout; 2],
        camera_layout: &wgpu::BindGroupLayout,
        camera: &wgpu::Buffer,
    ) -> Shadows {
        let enabled = OPTION_ENABLED.load(Ordering::Relaxed)
            && std::env::var("ORIGINS_SHADOWS").map_or(true, |v| v != "0");
        let size = if enabled {
            std::env::var("ORIGINS_SHADOW_MAP")
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(DEFAULT_SIZE)
                .clamp(256, 4096)
        } else {
            // A disabled map is one texel, so the bindings still exist.
            1
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sun shadow maps"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: PARTITIONS as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let layers = depth_layers(&texture);
        let sample_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("sun shadow maps"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sun shadow compare"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });

        let static_buffers = [wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &gpu::VERTEX_ATTRIBUTES,
        }];
        let skinned_buffers = [
            wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &gpu::VERTEX_ATTRIBUTES,
            },
            wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Influence>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &gpu::SKIN_ATTRIBUTES,
            },
        ];
        let static_pipeline = caster_pipeline(
            device,
            shader,
            static_layout,
            "viewer shadow",
            "vs_main",
            &static_buffers,
            None,
        );
        let static_cutout_pipeline = caster_pipeline(
            device,
            shader,
            static_cutout,
            "viewer shadow cutout",
            "vs_main",
            &static_buffers,
            Some("fs_shadow"),
        );
        let static_sun_cutout_pipeline = caster_pipeline(
            device,
            shader,
            static_cutout,
            "viewer sun shadow cutout",
            "vs_main",
            &static_buffers,
            Some("fs_sun_shadow"),
        );
        let skinned_pipeline = caster_pipeline(
            device,
            shader,
            skinned_layout,
            "viewer shadow skinned",
            "vs_skinned",
            &skinned_buffers,
            None,
        );
        let skinned_cutout_pipeline = caster_pipeline(
            device,
            shader,
            skinned_cutout,
            "viewer shadow skinned cutout",
            "vs_skinned",
            &skinned_buffers,
            Some("fs_shadow"),
        );

        let actor_pipeline = caster_pipeline(
            device, shader, skinned_layout, "viewer actor shadow", "vs_actor_shadow",
            &skinned_buffers, None,
        );
        let actor_cutout_pipeline = caster_pipeline(
            device, shader, skinned_cutout, "viewer actor shadow cutout", "vs_actor_shadow",
            &skinned_buffers, Some("fs_shadow"),
        );

        let local_enabled = std::env::var("ORIGINS_LOCAL_SHADOWS").as_deref() == Ok("1");
        let local_size = if local_enabled { 512 } else { 1 };
        let local_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("local point shadow maps"),
            size: wgpu::Extent3d { width: local_size, height: local_size, depth_or_array_layers: (LOCAL_LIGHTS * LOCAL_FACES) as u32 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let local_layers = (0..(LOCAL_LIGHTS * LOCAL_FACES) as u32)
            .map(|i| layer_of(&local_texture, i))
            .collect();
        let local_view = local_texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        Shadows {
            views: ViewUniforms::new(device, camera_layout, camera),
            local_layers, local_view, local_enabled,
            enabled,
            blend_half_width: if std::env::var("ORIGINS_SHADOW_BLEND").as_deref() == Ok("1") {
                2.0
            } else {
                0.0
            },
            texture,
            layers,
            static_maps: OnceCell::new(),
            cached: Cell::new(None),
            sample_view,
            sampler,
            static_pipeline,
            skinned_pipeline,
            static_cutout_pipeline,
            static_sun_cutout_pipeline,
            skinned_cutout_pipeline,
            actor_pipeline,
            actor_cutout_pipeline,
            size,
        }
    }

    /// Queue one upload of the light view matrices before encoding their passes.
    pub(crate) fn write_views(
        &self,
        queue: &wgpu::Queue,
        sun: Option<&Fit>,
        local: &[Option<LocalShadow>; LOCAL_LIGHTS],
    ) {
        self.views.write(queue, sun, local);
    }

    /// Record static depth when its cache changed, then copy and add skinned casters.
    pub(crate) fn record_sun(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        scene: &GpuScene,
        fit: &Fit,
        timing: Option<&GpuTiming>,
    ) {
        // The static casters are rendered again only when the partitions or the static scene
        // change; otherwise their maps are copied in. The skinned casters move every frame, so
        // they are drawn on top of the copy each frame.
        let epoch = STATIC_EPOCH.load(Ordering::Relaxed);
        // ORIGINS_SHADOW_CACHE=0 renders the static casters every frame, to compare with the cache
        static CACHE_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let cache_on = *CACHE_ON
            .get_or_init(|| std::env::var("ORIGINS_SHADOW_CACHE").map_or(true, |v| v != "0"));
        if fit.interior_light.is_none() {
            let maps = self
                .static_maps
                .get_or_init(|| StaticMaps::new(device, self.size));
            if !cache_on || self.cached.get() != Some((fit.vp, epoch)) {
                profile::count("shadow static refresh", 1);
                self.record_static(encoder, scene, fit, maps);
                self.cached.set(Some((fit.vp, epoch)));
            }
            for layer in 0..PARTITIONS as u32 {
                let origin = wgpu::Origin3d {
                    x: 0,
                    y: 0,
                    z: layer,
                };
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &maps.texture,
                        mip_level: 0,
                        origin,
                        aspect: wgpu::TextureAspect::DepthOnly,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: &self.texture,
                        mip_level: 0,
                        origin,
                        aspect: wgpu::TextureAspect::DepthOnly,
                    },
                    wgpu::Extent3d {
                        width: self.size,
                        height: self.size,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }

        let partitions = fit.partition_count();
        for (layer, vp) in fit.vp.iter().take(partitions).enumerate() {
            let light = Frustum::new(*vp);
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("sun shadow skinned"),
                    color_attachments: &[],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.layers[layer],
                        // Keeps the static casters copied in above
                        depth_ops: Some(wgpu::Operations {
                            load: if fit.interior_light.is_some() {
                                wgpu::LoadOp::Clear(1.0)
                            } else {
                                wgpu::LoadOp::Load
                            },
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: timing
                        .and_then(|t| t.shadow(layer == 0, layer + 1 == partitions)),
                    occlusion_query_set: None,
                });
                self.views.bind(&mut pass, layer);
                pass.set_bind_group(2, &scene.palette_group, &[]);
                let mut bound = Bound::default();
                let mut casters = 0;
                // Each skinned caster is culled against this partition's light frustum (see `GpuDraw::in_view`)
                let posed = scene.posed.borrow();
                // ORIGINS_SHADOW_SKINNED=0 leaves the skinned casters out, to compare the frame with
                // and without the characters' shadows
                static SKINNED_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                let skinned_on = *SKINNED_ON.get_or_init(|| {
                    std::env::var("ORIGINS_SHADOW_SKINNED").map_or(true, |v| v != "0")
                });
                static EXCLUDED: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
                let excluded = *EXCLUDED.get_or_init(|| std::env::var("ORIGINS_INTERIOR_EXCLUDE_TAG")
                    .ok().and_then(|s| s.parse().ok()));
                for draw in scene.draws.iter().filter(|d| {
                    skinned_on
                        && casts(d)
                        && d.influences.is_some()
                        && d.drawn(&light, &posed)
                        && (fit.interior_light.is_none()
                            || excluded != Some(d.state.get().light_tag))
                }) {
                    if fit.actor_projection() {
                        let pipeline = if draw.cutout() {
                            &self.actor_cutout_pipeline
                        } else {
                            &self.actor_pipeline
                        };
                        bound.shadow(&mut pass, pipeline, draw, scene);
                    } else {
                        draw_caster(&mut pass, &mut bound, draw, scene, self, false);
                    }
                    casters += 1;
                }
                profile::count("shadow casters (skinned)", casters);
            }
        }
    }

    /// The dump reads the depth maps only after the caller has submitted the recorded passes.
    pub(crate) fn dump_if_requested(&self, gpu: &Gpu, fit: &Fit) {
        if let Some(prefix) = dump_prefix() {
            self.dump(gpu, &prefix, fit);
        }
    }

    /// Write each partition's static and final depth map to `<prefix>_<layer>_static.png` and
    /// `<prefix>_<layer>.png` (depth as grey, the casters' near end bright), and print how many
    /// texels the skinned casters changed. Debug only: `ORIGINS_SHADOW_DUMP=<prefix>` writes them at
    /// frame `ORIGINS_SHADOW_DUMP_FRAME` (default 90) of the scene.
    fn dump(&self, gpu: &Gpu, prefix: &str, fit: &Fit) {
        static FRAME: AtomicU64 = AtomicU64::new(0);
        let at = std::env::var("ORIGINS_SHADOW_DUMP_FRAME")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(90);
        if FRAME.fetch_add(1, Ordering::Relaxed) != at {
            return;
        }
        for layer in 0..PARTITIONS as u32 {
            let stat = if fit.interior_light.is_some() {
                Some(vec![1.0; (self.size * self.size) as usize])
            } else {
                self.static_maps
                    .get()
                    .and_then(|m| self.read_layer(gpu, &m.texture, layer))
            };
            let all = self.read_layer(gpu, &self.texture, layer);
            let (Some(stat), Some(all)) = (stat, all) else {
                continue;
            };
            // The ortho box's side in metres: the first row of the projection holds 2 / side
            let m = fit.vp[layer as usize].row(0).truncate().length();
            eprintln!(
                "shadow dump: layer {layer}: box side {:.1} m, texel {:.3} m",
                2.0 / m,
                2.0 / m / self.size as f32
            );
            let changed = stat.iter().zip(&all).filter(|(a, b)| a != b).count();
            let covered = all.iter().filter(|d| **d < 1.0).count();
            eprintln!(
                "shadow dump: layer {layer}: {} texels, {covered} hold a caster, the skinned casters changed {changed}",
                all.len()
            );
            // Depth in metres along the light, less its local mean (a box of 128 texels), so
            // the props on the sloping ground show: +-4 m is the grey range.
            let metres = 1.0 / fit.vp[layer as usize].row(2).truncate().length();
            let side = self.size as usize;
            let grey = |depths: &[f32]| -> Vec<u8> {
                let mut sum = vec![0.0_f64; (side + 1) * (side + 1)];
                for y in 0..side {
                    let mut row = 0.0;
                    for x in 0..side {
                        row += f64::from(depths[y * side + x]);
                        sum[(y + 1) * (side + 1) + x + 1] = sum[y * (side + 1) + x + 1] + row;
                    }
                }
                let r = 64_usize;
                (0..side * side)
                    .map(|i| {
                        let (x, y) = (i % side, i / side);
                        let (x0, x1) = (x.saturating_sub(r), (x + r).min(side));
                        let (y0, y1) = (y.saturating_sub(r), (y + r).min(side));
                        let at = |xx: usize, yy: usize| sum[yy * (side + 1) + xx];
                        let n = ((x1 - x0) * (y1 - y0)) as f64;
                        let mean = (at(x1, y1) - at(x0, y1) - at(x1, y0) + at(x0, y0)) / n;
                        let d = (f64::from(depths[i]) - mean) * f64::from(metres);
                        (128.0 - d / 4.0 * 127.0).clamp(0.0, 255.0) as u8
                    })
                    .collect()
            };
            // The skinned casters in red over the static map in grey
            let base = grey(&stat);
            let mut rgb = Vec::with_capacity(base.len() * 3);
            for (g, (a, b)) in base.iter().zip(stat.iter().zip(&all)) {
                if a != b {
                    rgb.extend_from_slice(&[255, 0, 0]);
                } else {
                    rgb.extend_from_slice(&[*g, *g, *g]);
                }
            }
            if let Some(img) = image::RgbImage::from_raw(side as u32, side as u32, rgb) {
                let _ = img.save(format!("{prefix}_{layer}.png"));
            }
        }
    }

    /// The depths of one layer of `texture`, row by row, or None when the readback fails.
    fn read_layer(&self, gpu: &Gpu, texture: &wgpu::Texture, layer: u32) -> Option<Vec<f32>> {
        let side = self.size;
        let row = side * 4;
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sun shadow dump"),
            size: u64::from(row) * u64::from(side),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("sun shadow dump"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: 0,
                    z: layer,
                },
                aspect: wgpu::TextureAspect::DepthOnly,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(side),
                },
            },
            wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: 1,
            },
        );
        gpu.queue.submit(Some(encoder.finish()));
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        gpu.device.poll(wgpu::PollType::wait()).ok()?;
        rx.recv().ok()?.ok()?;
        let data = slice.get_mapped_range();
        let (chunks, _) = data.as_chunks::<4>();
        Some(chunks.iter().map(|c| f32::from_le_bytes(*c)).collect())
    }

    /// Render the static casters of each partition into the cache: the opaque draws that are not
    /// skinned, in each partition's view, whether hidden or not (a hidden caster's shadow still falls
    /// on what is in view).
    fn record_static(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        scene: &GpuScene,
        fit: &Fit,
        maps: &StaticMaps,
    ) {
        for (layer, vp) in fit.vp.iter().enumerate() {
            let light = Frustum::new(*vp);
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("sun shadow static"),
                    color_attachments: &[],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &maps.layers[layer],
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                self.views.bind(&mut pass, layer);
                pass.set_bind_group(2, &scene.palette_group, &[]);
                let mut bound = Bound::default();
                let mut casters = 0;
                let posed = scene.posed.borrow();
                for draw in scene.draws.iter().filter(|d| {
                    fit.interior_light.is_none()
                        && casts(d)
                        && d.influences.is_none()
                        && d.lod_visible()
                        && d.in_view(&light, &posed)
                }) {
                    draw_caster(&mut pass, &mut bound, draw, scene, self, true);
                    casters += 1;
                }
                profile::count("shadow casters (static)", casters);
            }
        }
    }

    pub(crate) fn record_local(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        scene: &GpuScene,
        light: PointLightSource,
        matrices: &[Mat4; LOCAL_FACES],
        slot: usize,
        count: usize,
        timing: Option<&GpuTiming>,
    ) {
        for (layer, vp) in matrices.iter().enumerate() {
            let frustum = Frustum::new(*vp);
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("local point shadow"),
                    color_attachments: &[],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.local_layers[slot * LOCAL_FACES + layer],
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: timing.and_then(|t| {
                        t.local_shadow(slot == 0 && layer == 0, slot + 1 == count && layer + 1 == LOCAL_FACES)
                    }),
                    occlusion_query_set: None,
                });
                self.views.bind(&mut pass, ViewUniforms::local_offset(slot) + layer);
                pass.set_bind_group(2, &scene.palette_group, &[]);
                let mut bound = Bound::default();
                let posed = scene.posed.borrow();
                // Diagnostic attribution: compare one actor present/absent in the map while
                // leaving the visible model, lighting, camera and animation untouched.
                static EXCLUDED: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
                let excluded = *EXCLUDED.get_or_init(|| {
                    std::env::var("ORIGINS_LOCAL_EXCLUDE_TAG")
                        .ok()
                        .and_then(|s| s.parse().ok())
                });
                static LOGGED: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                if let Some(tag) = std::env::var("ORIGINS_LOCAL_TRACE_TAG")
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        let draws: Vec<_> = scene.draws.iter().filter(|d| d.state.get().light_tag == tag).collect();
                        eprintln!("local caster tag {tag}: {} draws, {} cast, {} skinned", draws.len(),
                            draws.iter().filter(|d| casts(d)).count(), draws.iter().filter(|d| d.influences.is_some()).count());
                    }
                }
                for draw in scene.draws.iter().filter(|d| {
                    casts(d)
                        && excluded != Some(d.state.get().light_tag)
                        && d.drawn(&frustum, &posed)
                        && !local_emitter_enclosure(light, d.state.get().light_tag, d.world.get())
                }) {
                    draw_caster(&mut pass, &mut bound, draw, scene, self, false);
                }
            }
        }
    }

    /// The side of each map in texels.
    pub fn size(&self) -> u32 {
        self.size
    }
}

/// The prefix of the debug dump of the depth maps (`ORIGINS_SHADOW_DUMP`), read once.
fn dump_prefix() -> Option<String> {
    static PREFIX: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PREFIX
        .get_or_init(|| std::env::var("ORIGINS_SHADOW_DUMP").ok())
        .clone()
}

/// Whether a draw casts a shadow: the opaque draws whose mesh has CastRuntimeShadow, cut out or not.
/// Blended and additive surfaces, water and the sky do not.
pub(crate) fn casts(draw: &GpuDraw) -> bool {
    caster(draw.surface, draw.cast_shadow)
}

/// The caster rule of [`casts`], on a draw's surface and its mesh's CastRuntimeShadow flag.
pub(crate) fn caster(surface: Surface, cast_shadow: bool) -> bool {
    matches!(
        surface,
        Surface::Opaque
            | Surface::Hair
            | Surface::HairLod
            | Surface::Skin
            | Surface::Wrinkle
            | Surface::SkinWrinkle
            | Surface::AuthoredAlpha {
                mode: crate::scene::AlphaMode::Mask,
                ..
            }
    ) && cast_shadow
}

/// A lamp embedded in its owner's own mesh would occlude almost every direction. Omit only
/// owner draws whose bounds contain the emitter; other owner geometry continues to cast.
fn local_emitter_enclosure(light: PointLightSource, tag: u32, bounds: Aabb) -> bool {
    if light.owner == 0 || tag != light.owner {
        return false;
    }
    let margin = Vec3::splat(0.05);
    light.position.cmpge(bounds.min - margin).all() && light.position.cmple(bounds.max + margin).all()
}

/// Bind and draw one caster into the open shadow pass.
fn draw_caster<'a>(
    pass: &mut wgpu::RenderPass<'_>,
    bound: &mut Bound<'a>,
    draw: &'a GpuDraw,
    scene: &GpuScene,
    shadows: &'a Shadows,
    sun: bool,
) {
    let pipeline = match (draw.influences.is_some(), draw.cutout()) {
        (true, true) => &shadows.skinned_cutout_pipeline,
        (true, false) => &shadows.skinned_pipeline,
        (false, true) if sun => &shadows.static_sun_cutout_pipeline,
        (false, true) => &shadows.static_cutout_pipeline,
        (false, false) => &shadows.static_pipeline,
    };
    bound.shadow(pass, pipeline, draw, scene);
}

/// A depth-only pipeline of the viewer's shader. Casters are drawn from both sides, so a card or a
/// thin wall casts from either face, and the bias keeps a surface from shadowing itself. `fragment`
/// is the fragment stage, if any: none for a solid caster.
fn caster_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    label: &str,
    vertex: &str,
    buffers: &[wgpu::VertexBufferLayout<'_>],
    fragment: Option<&str>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vertex),
            compilation_options: Default::default(),
            buffers,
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
            format: DEPTH_FORMAT,
            depth_write_enabled: true,
            depth_compare: wgpu::CompareFunction::Less,
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState {
                constant: BIAS_CONSTANT,
                slope_scale: BIAS_SLOPE,
                clamp: 0.0,
            },
        }),
        multisample: wgpu::MultisampleState::default(),
        // No colour target: the fragment stage, when there is one, only discards.
        fragment: fragment.map(|entry_point| wgpu::FragmentState {
            module: shader,
            entry_point: Some(entry_point),
            compilation_options: Default::default(),
            targets: &[],
        }),
        multiview: None,
        cache: None,
    })
}

/// Pick a placed, non-character light that reaches the focus from above. The map is an
/// orthographic approximation to this point light, so the selection is deliberately limited
/// to its authored radius. Character fill rigs and owner-specific effects are not room lights.
pub(crate) fn interior_light(
    lights: &[PointLightSource],
    focus: Vec3,
    previous: Option<usize>,
) -> Option<usize> {
    let score = |light: &PointLightSource| {
        let delta = light.position - focus;
        let distance = delta.length();
        if light.characters_only
            || light.owner != 0
            || !light.is_static
            || light.radius <= 0.0
            || distance >= light.radius
            || delta.z <= 0.2
            || !distance.is_finite()
        {
            return None;
        }
        let score = light.color.max(Vec3::ZERO).length() * (1.0 - distance / light.radius);
        (score > 0.0 && score.is_finite()).then_some(score)
    };
    let best = lights
        .iter()
        .enumerate()
        .filter_map(|(i, l)| score(l).map(|s| (i, s)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    // Keep the previous light until a competitor is at least 25% stronger.
    if let Some((i, old)) = previous.and_then(|i| lights.get(i).and_then(score).map(|s| (i, s))) {
        if best.1 <= old * 1.25 {
            return Some(i);
        }
    }
    Some(best.0)
}

/// Approximate the direction of the indirect actor shadow using all fixtures that illuminate
/// the contact. Weight by their authored range so crossing its edge never changes the direction
/// abruptly. The upward component represents the room's baked fill.
pub(crate) fn interior_contact_direction(lights: &[PointLightSource], feet: Vec3, height: f32) -> Vec3 {
    let centre = feet + Vec3::Z * height;
    let direct = lights.iter().fold(Vec3::ZERO, |sum, light| {
        let offset = light.position - centre;
        let distance = offset.length();
        if light.characters_only || light.owner != 0
            || !distance.is_finite() || !(0.01..light.radius).contains(&distance)
        {
            return sum;
        }
        let reach = (1.0 - distance / light.radius).clamp(0.0, 1.0);
        let lift = ((light.position.z - feet.z) / height).clamp(0.0, 1.0);
        let strength = light.color.max(Vec3::ZERO).dot(Vec3::new(0.2126, 0.7152, 0.0722));
        sum + offset.with_z(offset.z.max(height * 0.2)).normalize_or_zero()
            * (reach * lift * strength)
    });
    (Vec3::Z * 0.2 + direct).normalize_or_zero()
}

/// Offset in the receiver plane per metre of height above the actor's feet.
pub(crate) fn interior_shadow_shear(lights: &[PointLightSource], foot: Vec3, radius: f32) -> glam::Vec2 {
    let light = interior_contact_direction(lights, foot, (radius * 2.0).clamp(0.45, 1.1));
    (-light.truncate() / light.z.max(0.25)).clamp_length_max(1.25)
}

/// Fit the indirect character shadow to its receivers in world space. The pad covers the
/// shader's maximum occluder distance and a full caster at the edge of a receiver footprint.
pub(crate) fn fit_actor_contacts(contacts: impl IntoIterator<Item = [f32; 4]>, light_to: Vec3) -> Option<Fit> {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for [x, y, z, width] in contacts {
        let feet = Vec3::new(x, y, z);
        if !feet.is_finite() || !width.is_finite() || width <= 0.0 {
            continue;
        }
        let extent = Vec3::splat((width * 2.5).max(1.0) + 3.0);
        min = min.min(feet - extent);
        max = max.max(feet + extent);
    }
    if !min.is_finite() || !max.is_finite() {
        return None;
    }
    let dir = -light_to.normalize();
    let up = if dir.z.abs() > 0.99 { Vec3::Y } else { Vec3::Z };
    let radius = (max - min).length() * 0.5;
    let view = Mat4::look_to_rh((min + max) * 0.5 - dir * (radius + 1.0), dir, up);
    let map = Mat4::orthographic_rh(-radius, radius, -radius, radius, 0.0, 2.0 * radius + 2.0) * view;
    Some(Fit {
        vp: [map; PARTITIONS],
        split: Vec4::ZERO,
        blend_half_width: 0.0,
        interior_light: Some(Vec4::new(0.0, 0.0, 0.0, -1.0)),
    })
}

/// The partitions of the sun for the camera `view_proj`, or None when there is no sun or the view
/// has no perspective depth (a top-down view). `size` is the side of a map in texels. The near
/// partition ends at `split_distance` metres of view depth, or at the frustum's far plane.
pub(crate) fn fit(
    view_proj: Mat4,
    lighting: &Lighting,
    bounds: &Aabb,
    split_distance: f32,
    blend_half_width: f32,
) -> Option<Fit> {
    let sun_to = lighting.sun_to.normalize_or_zero();
    if sun_to == Vec3::ZERO
        || lighting.sun_color.length_squared() <= 0.0
        || bounds.min.x > bounds.max.x
    {
        return None;
    }
    // Perspective depth: w of the clip position is the view depth, so its row is a plane whose
    // value at a point is the point's depth. An orthographic view has no such row.
    let row3 = view_proj.row(3);
    if row3.truncate().length_squared() < 1e-12 {
        return None;
    }
    let depth = |p: Vec3| row3.dot(p.extend(1.0));

    // The four frustum edges, each from its near corner to its far corner. Along an edge the depth
    // is affine, so the point at a depth is found by interpolating.
    let inv = view_proj.inverse();
    let unproject = |x: f32, y: f32, z: f32| {
        let p = inv * Vec4::new(x, y, z, 1.0);
        p.truncate() / p.w
    };
    let mut edges = [(Vec3::ZERO, Vec3::ZERO, 0.0_f32, 0.0_f32); 4];
    for (edge, (x, y)) in edges
        .iter_mut()
        .zip([(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)])
    {
        let near = unproject(x, y, 0.0);
        let far = unproject(x, y, 1.0);
        *edge = (near, far, depth(near), depth(far));
    }
    let near = edges.iter().map(|e| e.2).fold(f32::INFINITY, f32::min);
    let far = edges.iter().map(|e| e.3).fold(f32::NEG_INFINITY, f32::max);
    if !(near.is_finite() && far.is_finite() && far > near) {
        return None;
    }
    let split = split_distance.clamp(near, far);
    let blend_half_width = blend_half_width.min(split - near).min(far - split);
    let slice_corners = |d0: f32, d1: f32| {
        let mut out = [Vec3::ZERO; 8];
        for (i, (near, far, dn, df)) in edges.iter().enumerate() {
            for (k, d) in [d0, d1].into_iter().enumerate() {
                let t = (d - dn) / (df - dn);
                out[k * 4 + i] = *near + (*far - *near) * t;
            }
        }
        out
    };

    // The light looks along the sun's travel. Its eye is a sphere's radius behind the scene's
    // centre, so every point of the scene is in front of it.
    let dir = -sun_to;
    let up = if dir.z.abs() > 0.99 { Vec3::Y } else { Vec3::Z };
    let radius = bounds.radius().max(1.0);
    let view = Mat4::look_to_rh(bounds.center() - dir * radius, dir, up);
    let (mut z_near, mut z_far) = (f32::INFINITY, f32::NEG_INFINITY);
    for i in 0..8u32 {
        let corner = Vec3::new(
            if i & 1 == 0 {
                bounds.min.x
            } else {
                bounds.max.x
            },
            if i & 2 == 0 {
                bounds.min.y
            } else {
                bounds.max.y
            },
            if i & 4 == 0 {
                bounds.min.z
            } else {
                bounds.max.z
            },
        );
        let d = -view.transform_point3(corner).z;
        z_near = z_near.min(d);
        z_far = z_far.max(d);
    }

    let mut vp = [Mat4::IDENTITY; PARTITIONS];
    for (i, (d0, d1)) in [
        (near, split + blend_half_width),
        (split - blend_half_width, far),
    ]
    .into_iter()
    .enumerate()
    {
        let (mut lo, mut hi) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
        for corner in slice_corners(d0, d1) {
            let v = view.transform_point3(corner).truncate();
            lo = lo.min(v);
            hi = hi.max(v);
        }
        // A square box, stable while the camera moves so the static casters' maps are reused (see
        // `Shadows::render`): its side is a power of two, at least 1.25 times the slice's larger
        // side, and its centre is on a grid of an eighth of the side. The slice then stays inside
        // the box (its half-extent plus half a grid cell is within half the side), and the box
        // changes only when the slice's size crosses a power of two or its centre a grid cell.
        let extent = (hi - lo).max_element().max(1e-3);
        let side = (extent * STABLE_MARGIN).max(1e-3).log2().ceil().exp2();
        let grid = side / STABLE_GRID as f32;
        let centre = ((lo + hi) * 0.5 / grid).round() * grid;
        let half = side * 0.5;
        let ortho = Mat4::orthographic_rh(
            centre.x - half,
            centre.x + half,
            centre.y - half,
            centre.y + half,
            z_near - 1.0,
            z_far + 1.0,
        );
        vp[i] = ortho * view;
    }
    let split_plane = Vec4::new(row3.x, row3.y, row3.z, row3.w - split);
    Some(Fit {
        vp,
        split: split_plane,
        blend_half_width,
        interior_light: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Camera;
    use crate::scene::Draw;
    use glam::Vec3;

    #[test]
    fn a_room_fixture_steers_the_contact_before_the_actor_reaches_its_base() {
        let light = PointLightSource {
            position: Vec3::new(0.0, 0.0, 2.0),
            radius: 6.0,
            color: Vec3::ONE,
            is_static: true,
            characters_only: false,
            owner: 0,
            priority: 0,
        };
        let direction = |x| interior_contact_direction(&[light], Vec3::new(x, 0.0, 0.0), 1.0);
        assert!(direction(3.0).x < -0.5);
        assert!(direction(5.9).angle_between(Vec3::Z) < 0.1);
        assert_eq!(direction(6.0), Vec3::Z);
        let shear = |x| interior_shadow_shear(&[light], Vec3::new(x, 0.0, 0.0), 0.5);
        assert!(shear(-2.0).x < -0.4);
        assert!(shear(2.0).x > 0.4);
        assert_eq!(shear(6.0), glam::Vec2::ZERO);
    }

    #[test]
    fn actor_shadow_fit_covers_the_floor_and_skinned_casters() {
        let feet = Vec3::new(28.0, -32.0, 4.0);
        let contacts = [[feet.x, feet.y, feet.z, 0.5], [31.0, -30.0, 4.2, 0.5]];
        let light_to = Vec3::new(0.6, 0.4, 0.7);
        let fit = fit_actor_contacts(contacts, light_to).unwrap();
        assert_eq!(fit.partition_count(), 1);
        assert_eq!(fit.split, Vec4::ZERO);
        for point in [feet + Vec3::Z * 2.0, feet - light_to.normalize() * 3.0] {
            let projected = fit.vp[0].transform_point3(point);
            assert!(projected.truncate().abs().max_element() < 1.0, "{projected:?}");
            assert!((0.0..1.0).contains(&projected.z), "{projected:?}");
        }
    }

    #[test]
    fn indoor_light_selection_respects_reach_and_domain() {
        let light = PointLightSource {
            position: Vec3::new(0.0, 0.0, 3.0),
            color: Vec3::ONE,
            radius: 5.0,
            characters_only: false,
            is_static: true,
            owner: 0,
            priority: 0,
        };
        assert_eq!(interior_light(&[light], Vec3::ZERO, None), Some(0));
        assert_eq!(
            interior_light(&[light], Vec3::new(10.0, 0.0, 0.0), None),
            None
        );
        assert_eq!(
            interior_light(&[light], Vec3::new(0.0, 0.0, 4.0), None),
            None
        );
        assert_eq!(
            interior_light(
                &[PointLightSource {
                    characters_only: true,
                    ..light
                }],
                Vec3::ZERO,
                None
            ),
            None
        );
        assert_eq!(
            interior_light(&[PointLightSource { owner: 1, ..light }], Vec3::ZERO, None),
            None
        );
    }

    #[test]
    fn indoor_light_hysteresis_avoids_switching_at_equal_strength() {
        let light = PointLightSource {
            position: Vec3::new(-2.0, 0.0, 3.0),
            color: Vec3::ONE,
            radius: 8.0,
            characters_only: false,
            is_static: true,
            owner: 0,
            priority: 0,
        };
        let lights = [
            light,
            PointLightSource {
                position: Vec3::new(2.0, 0.0, 3.0),
                ..light
            },
        ];
        assert_eq!(
            interior_light(&lights, Vec3::new(0.1, 0.0, 0.0), Some(0)),
            Some(0)
        );
        assert_eq!(
            interior_light(&lights, Vec3::new(2.0, 0.0, 0.0), Some(0)),
            Some(1)
        );
        assert_eq!(
            interior_light(&lights, Vec3::new(-0.1, 0.0, 0.0), Some(1)),
            Some(1)
        );
    }

    fn lit_scene() -> Lighting {
        Lighting {
            sun_to: Vec3::new(0.3, -0.2, 0.9).normalize(),
            sun_color: Vec3::ONE,
            ..Lighting::default()
        }
    }

    fn bounds() -> Aabb {
        Aabb {
            min: Vec3::new(-200.0, -200.0, -5.0),
            max: Vec3::new(200.0, 200.0, 40.0),
        }
    }

    fn draw_of(surface: Surface, cast_shadow: bool) -> Draw {
        Draw {
            transform: glam::Mat4::IDENTITY,
            vertices: Vec::new(),
            indices: Vec::new(),
            diffuse: 0,
            lightmap: None,
            normal: None,
            specular: None,
            relief: None,
            emissive: None,
            lit: false,
            material: "test".into(),
            influences: None,
            cutout: false,
            fade: false,
            keep_near: false,
            plant_wind: [0.0; 4],
            terrain: false,
            terrain_blend: None,
            surface,
            water: [[0.0; 4]; 8],
            eye: [0.0; 4],
            falloff: crate::scene::DEFAULT_FALLOFF,
            reflection: crate::scene::DEFAULT_REFLECTION,
            cast_shadow,
            receive_shadow: true,
        }
    }

    /// A draw whose mesh has CastRuntimeShadow 0 is not in the list the shadow pass draws: the opaque
    /// draws are casters only when they cast.
    #[test]
    fn a_draw_that_does_not_cast_is_not_in_the_caster_list() {
        let draws = [
            draw_of(Surface::Opaque, true),
            draw_of(Surface::Opaque, false),
            draw_of(Surface::Translucent, true),
        ];
        let casters: Vec<&Draw> = draws
            .iter()
            .filter(|d| caster(d.surface, d.cast_shadow))
            .collect();
        assert_eq!(casters.len(), 1);
        assert!(casters[0].cast_shadow);
        assert_eq!(casters[0].surface, Surface::Opaque);
    }

    /// `static1.psh` averages four taps of the far map and the shader must do the same: the WGSL holds the
    /// offsets as literals and picks the count by layer.
    #[test]
    fn the_far_map_is_read_with_four_taps_as_static1_does() {
        let wgsl = include_str!("shader.wgsl");
        assert_eq!(receiver_taps(0), 5);
        assert_eq!(receiver_taps(1), 4);
        for o in RECEIVER_OFFSETS {
            assert!(
                wgsl.contains(&format!("vec2<f32>({}, {})", o[0], o[1])),
                "the shader holds the tap {o:?}"
            );
        }
        assert!(
            wgsl.contains("let count = select(5, 4, layer == 1u);"),
            "the shader takes four taps from the far layer"
        );
    }

    #[test]
    fn no_sun_or_ortho_view_has_no_fit() {
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 20.0, 30.0, 1.0);
        let vp = camera.view_proj(1.0);
        assert!(fit(vp, &Lighting::default(), &bounds(), SPLIT_DISTANCE, 0.0).is_none());
        let top = Camera::top_down(Vec3::ZERO, 0.0, 100.0, 60.0).view_proj(1.0);
        assert!(fit(top, &lit_scene(), &bounds(), SPLIT_DISTANCE, 0.0).is_none());
    }

    #[test]
    fn partitions_split_at_the_distance_and_cover_the_slice() {
        let camera = Camera::orbit(Vec3::new(0.0, 0.0, 2.0), 30.0, 15.0, 12.0, 1.0);
        let view_proj = camera.view_proj(4.0 / 3.0);
        let fit = fit(view_proj, &lit_scene(), &bounds(), SPLIT_DISTANCE, 0.0).expect("a fit");

        // A point 10 m in front of the camera is near, one 60 m out is far, and the plane is their
        // depth comparison.
        let near_point = camera.eye + camera.forward() * 10.0;
        let far_point = camera.eye + camera.forward() * 60.0;
        let plane = |p: Vec3| fit.split.truncate().dot(p) + fit.split.w;
        assert!(plane(near_point) <= 0.0, "near point on the far side");
        assert!(plane(far_point) > 0.0, "far point on the near side");

        // Each partition's box holds the points of its slice, in its own clip volume.
        for (layer, p) in [(0usize, near_point), (1, far_point)] {
            let clip = fit.vp[layer] * p.extend(1.0);
            let ndc = clip.truncate() / clip.w;
            assert!(
                ndc.x.abs() <= 1.0 && ndc.y.abs() <= 1.0,
                "layer {layer}: {ndc:?}"
            );
            assert!((0.0..=1.0).contains(&ndc.z), "layer {layer} depth {ndc:?}");
        }
    }

    #[test]
    fn blended_partitions_cover_the_shared_screen_region() {
        let camera = Camera::orbit(Vec3::ZERO, 30.0, 15.0, 12.0, 1.0);
        let vp = camera.view_proj(1.5);
        let fit = fit(vp, &lit_scene(), &bounds(), SPLIT_DISTANCE, 2.0).unwrap();
        assert_eq!(fit.blend_half_width, 2.0);
        for distance in [23.0, 25.0, 27.0] {
            let centre = camera.eye + camera.forward() * distance;
            let clip = vp * centre.extend(1.0);
            for x in [-1.0, 1.0] {
                for y in [-1.0, 1.0] {
                    let world = vp.inverse() * Vec4::new(x, y, clip.z / clip.w, 1.0);
                    for partition in fit.vp {
                        let point = partition * (world / world.w);
                        assert!(point.x.abs() <= 1.0 && point.y.abs() <= 1.0);
                    }
                }
            }
        }
    }

    #[test]
    fn a_caster_above_the_slice_is_inside_the_depth_range() {
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 30.0, 10.0, 1.0);
        let fit = fit(
            camera.view_proj(1.0),
            &lit_scene(),
            &bounds(),
            SPLIT_DISTANCE,
            0.0,
        )
        .expect("a fit");
        // A point up the sun's ray from a point near the camera, inside the scene bounds, is in
        // the near partition's depth range.
        let sun = lit_scene().sun_to;
        let caster = Vec3::new(0.0, 0.0, 30.0) + sun * 5.0;
        let clip = fit.vp[0] * caster.extend(1.0);
        let z = clip.z / clip.w;
        assert!((0.0..=1.0).contains(&z), "caster depth {z}");
    }

    #[test]
    fn the_near_partition_holds_a_character_at_the_play_camera_in_fine_texels() {
        // The play camera looks at the hero from about 10 m. A character (feet to head, 1.9 m)
        // standing at the focus, and the ground up the sun's ray from its feet (where its shadow
        // falls), are inside the near partition's box and depth range, and a texel of the map is
        // under 5 cm, so a thin limb's shadow is not lost to the resolution.
        let focus = Vec3::new(120.0, 80.0, 1.0);
        let camera = Camera::orbit(focus, 35.0, 20.0, 10.0, 1.0);
        let lighting = lit_scene();
        let scene = Aabb {
            min: Vec3::new(-100.0, -100.0, -20.0),
            max: Vec3::new(300.0, 300.0, 60.0),
        };
        let view_proj = camera.view_proj(4.0 / 3.0);
        let fit = fit(view_proj, &lighting, &scene, SPLIT_DISTANCE, 0.0).expect("a fit");
        let side = 2.0 / fit.vp[0].row(0).truncate().length();
        let texel = side / DEFAULT_SIZE as f32;
        assert!(texel < 0.05, "a near texel is {texel} m");
        let feet = focus;
        let shadow_tip = feet - lighting.sun_to * 3.0;
        for (name, p) in [
            ("feet", feet),
            ("head", feet + Vec3::Z * 1.9),
            ("ground the shadow falls on", shadow_tip),
        ] {
            let clip = fit.vp[0] * p.extend(1.0);
            let ndc = clip.truncate() / clip.w;
            assert!(ndc.x.abs() < 1.0 && ndc.y.abs() < 1.0, "{name}: {ndc:?}");
            assert!((0.0..1.0).contains(&ndc.z), "{name} depth {ndc:?}");
        }
        // The hero is in the near partition (the split plane is on the near side of it)
        let plane = |p: Vec3| fit.split.truncate().dot(p) + fit.split.w;
        assert!(plane(feet) <= 0.0 && plane(feet + Vec3::Z * 1.9) <= 0.0);
    }
}
