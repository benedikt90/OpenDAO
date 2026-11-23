//! The gamma of the Options screen (`VideoOptions.Gamma`): a final colour curve on the frame the main view draws.
//!
//! The scene is drawn into an intermediate frame, and one pass writes it to the target with each colour raised to
//! [`exponent`]. The curve covers the 3D scene only: the HUD and the menus are drawn over the result, after it.
//! The exe's gamma ramp is not decoded, so the curve and its scale are a guess (GUESSED): 0.5, the stored default,
//! is the identity, and the ends are a factor of two either way.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::gpu::Gpu;

/// The gamma the Options screen stores, 0 to 1, with 0.5 the default (`DragonAge.ini`'s `Gamma=0.5`).
const DEFAULT_GAMMA: f32 = 0.5;

/// The gamma the play view uses, as f32 bits. Set by [`set_gamma`] from the Options screen.
static GAMMA: AtomicU32 = AtomicU32::new(DEFAULT_GAMMA.to_bits());

/// Set the gamma of the main view (0 to 1, as the Options screen stores it).
pub fn set_gamma(gamma: f32) {
    GAMMA.store(gamma.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
}

/// Whether the frame buffer effects run in the main view (`VideoOptions.EnableFrameBufferEffects`): the area bloom, the
/// depth of field, the colour matrix and the motion blur. The option is 0 in the install's `DragonAge.ini`, and then the
/// original draws none of them (pass 770; the exe reads the switch at `0x5e18d5`, `0x5e73b2`, `0x5ebbcb`; which effects
/// it gates is the audit's reading of the options text and the effects' `.ffx` descriptions: GUESSED). On until the
/// frontend sets it, so a viewer tool that never reads the options keeps its look.
static FRAME_BUFFER_EFFECTS: AtomicBool = AtomicBool::new(true);

/// Set the frame buffer effects switch of the main view (see [`FRAME_BUFFER_EFFECTS`]).
pub fn set_frame_buffer_effects(on: bool) {
    FRAME_BUFFER_EFFECTS.store(on, Ordering::Relaxed);
}

/// Whether the main view runs the frame buffer effects (see [`set_frame_buffer_effects`]).
pub fn frame_buffer_effects() -> bool {
    FRAME_BUFFER_EFFECTS.load(Ordering::Relaxed)
}

/// The gamma the main view uses (see [`set_gamma`]).
pub fn gamma() -> f32 {
    f32::from_bits(GAMMA.load(Ordering::Relaxed))
}

/// The exponent of the curve for a gamma: `2^(1 - 2 * gamma)`, so 0.5 gives 1 (the identity), 1 gives 0.5 (brighter)
/// and 0 gives 2 (darker). Clamped to 0 to 1 first.
pub fn exponent(gamma: f32) -> f32 {
    2f32.powf(1.0 - 2.0 * gamma.clamp(0.0, 1.0))
}

/// A colour matrix: the three rows of the 3 x 4 matrix that maps (r, g, b, 1) to the new (r, g, b).
pub type ColourMatrix = [[f32; 4]; 3];

/// The matrix that changes nothing.
pub const IDENTITY: ColourMatrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

/// The matrix of the `da_hsvmatrix` frame buffer effect (`da_hsvmatrix.ffx.xml`: \"color adjustments in rgb space, using
/// color matrix transformations, as seen in sgi.com/grafica/matrix\", material `HSLMatrix` of the `DAEffects` library):
/// the hue rotated about the grey axis (degrees), then the saturation (the luminance weights of that page, 0.3086,
/// 0.6094, 0.0820), the brightness (a scale) and the contrast about 0.5. The order and the weights are the page's (the
/// shader of `HSLMatrix` is a compiled material that is not read: GUESSED). The effect's defaults (0, 1, 1, 1) give the
/// identity.
pub fn hsl_matrix(hue: f32, saturation: f32, brightness: f32, contrast: f32) -> ColourMatrix {
    const LUM: [f32; 3] = [0.3086, 0.6094, 0.0820];
    let (s, c) = hue.to_radians().sin_cos();
    // Rotation about (1, 1, 1): cos on the diagonal, and a third of (1 - cos) plus or minus sin / sqrt(3) off it
    let third = (1.0 - c) / 3.0;
    let root = s / 3f32.sqrt();
    let diagonal = c + third;
    let (up, down) = (third - root, third + root);
    let hue_matrix = [
        [diagonal, up, down],
        [down, diagonal, up],
        [up, down, diagonal],
    ];
    let saturation_matrix: [[f32; 3]; 3] = std::array::from_fn(|row| {
        std::array::from_fn(|col| {
            (1.0 - saturation) * LUM[col] + if row == col { saturation } else { 0.0 }
        })
    });
    let mut out = IDENTITY;
    for row in 0..3 {
        for col in 0..3 {
            // (saturation . hue) scaled by the brightness and the contrast
            let product: f32 = (0..3)
                .map(|k| saturation_matrix[row][k] * hue_matrix[k][col])
                .sum();
            out[row][col] = product * brightness * contrast;
        }
        out[row][3] = 0.5 * (1.0 - contrast);
    }
    out
}

const SHADER: &str = "
struct Params {
    // x: the exponent of the curve.
    curve: vec4<f32>,
    // The colour matrix's rows (r, g, b, offset), applied before the curve.
    m0: vec4<f32>,
    m1: vec4<f32>,
    m2: vec4<f32>,
    lut: array<vec4<f32>, 256>,
}
@group(0) @binding(0) var frame: texture_2d<f32>;
@group(0) @binding(1) var<uniform> p: Params;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_curve(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(frame, vec2<i32>(pos.xy), 0);
    let m = vec3<f32>(
        dot(p.m0.xyz, c.rgb) + p.m0.w,
        dot(p.m1.xyz, c.rgb) + p.m1.w,
        dot(p.m2.xyz, c.rgb) + p.m2.w);
    var colour = max(m, vec3<f32>(0.0));
    if p.curve.y > 0.5 {
        let indices = min(vec3<u32>(min(colour, vec3<f32>(1.0)) * 256.0), vec3<u32>(255u));
        colour = vec3<f32>(p.lut[indices.r].r, p.lut[indices.g].g, p.lut[indices.b].b);
    }
    return vec4<f32>(pow(colour, vec3<f32>(p.curve.x)), c.a);
}
";

const BLEND_SHADER: &str = "
struct Blend {
    // x: the share of the previous frame (`da_motionblur`'s `blend`).
    mix: vec4<f32>,
}
@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var previous: texture_2d<f32>;
@group(0) @binding(2) var<uniform> b: Blend;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_blend(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    return mix(textureLoad(scene, at, 0), textureLoad(previous, at, 0), b.mix.x);
}
";

/// The frame the scene is drawn into before the curve, of one size (made again when the size changes).
struct Frame {
    size: (u32, u32),
    texture: wgpu::Texture,
}

/// The curve pass, with its frame, made when a frame is first drawn with a curve.
pub struct Curve {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    uploaded_curve: RefCell<Option<std::sync::Arc<[[f32; 4]; 256]>>>,
    frame: RefCell<Option<Frame>>,
    /// The frame the curve writes when the panel blur follows it (see [`Curve::graded_view`]).
    graded: RefCell<Option<Frame>>,
    format: wgpu::TextureFormat,
    /// The `da_motionblur` pass: the scene mixed with the last frame it gave (see [`Curve::blend_previous`]).
    blend: BlendPass,
}

/// The motion blur pass and its two frames, written in turn (the one written last is the history).
struct BlendPass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    frames: RefCell<[Option<Frame>; 2]>,
    /// The index of the frame written last, if the history holds a frame of the current size.
    last: std::cell::Cell<Option<usize>>,
}

impl Curve {
    /// The pass, writing frames of `format`.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Curve {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gamma"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gamma"),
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
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gamma"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("gamma"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_curve"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gamma"),
            size: 64 + 256 * 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let blend = BlendPass::new(device, format);
        Curve {
            pipeline,
            layout,
            uniform,
            uploaded_curve: RefCell::new(None),
            frame: RefCell::new(None),
            graded: RefCell::new(None),
            format,
            blend,
        }
    }

    /// The scene frame mixed with the last frame this gave, `share` of the last one (`da_motionblur`: "partially blending
    /// it with the previous one", `blend` 0 to 0.99), as a view for [`Curve::apply`]. The first frame after
    /// [`Curve::forget_history`] has no history and is the scene itself.
    pub fn blend_previous(
        &self,
        gpu: &Gpu,
        scene: &wgpu::TextureView,
        size: (u32, u32),
        share: f32,
    ) -> wgpu::TextureView {
        self.blend.run(gpu, self.format, scene, size, share)
    }

    /// Drop the motion blur history (the effect is off): its next use starts from the scene.
    pub fn forget_history(&self) {
        self.blend.last.set(None);
    }

    /// A view of the frame the scene is drawn into before the curve, of `size` (made again when the size changes).
    pub fn scene_view(&self, device: &wgpu::Device, size: (u32, u32)) -> wgpu::TextureView {
        self.view_of(&self.frame, device, size)
    }

    /// A view of the frame the curve writes when the panel blur takes it on (see `panel_blur.rs`), of `size`.
    pub fn graded_view(&self, device: &wgpu::Device, size: (u32, u32)) -> wgpu::TextureView {
        self.view_of(&self.graded, device, size)
    }

    fn view_of(
        &self,
        slot: &RefCell<Option<Frame>>,
        device: &wgpu::Device,
        size: (u32, u32),
    ) -> wgpu::TextureView {
        let mut frame = slot.borrow_mut();
        if frame.as_ref().is_none_or(|f| f.size != size) {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gamma"),
                size: wgpu::Extent3d {
                    width: size.0.max(1),
                    height: size.1.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            *frame = Some(Frame { size, texture });
        }
        let f = frame.as_ref().expect("made above");
        f.texture
            .create_view(&wgpu::TextureViewDescriptor::default())
    }

    /// Write the scene frame into `out`: apply the colour matrix, sample each channel of the authored
    /// curve when present, then apply the options gamma exponent.
    pub fn apply(
        &self,
        gpu: &Gpu,
        out: &wgpu::TextureView,
        frame: &wgpu::TextureView,
        exponent: f32,
        matrix: ColourMatrix,
        authored_curve: Option<&std::sync::Arc<[[f32; 4]; 256]>>,
    ) {
        let data: [f32; 16] = [
            exponent,
            if authored_curve.is_some() { 1.0 } else { 0.0 },
            0.0,
            0.0,
            matrix[0][0],
            matrix[0][1],
            matrix[0][2],
            matrix[0][3],
            matrix[1][0],
            matrix[1][1],
            matrix[1][2],
            matrix[1][3],
            matrix[2][0],
            matrix[2][1],
            matrix[2][2],
            matrix[2][3],
        ];
        gpu.queue
            .write_buffer(&self.uniform, 0, bytemuck::cast_slice(&data));
        if let Some(curve) = authored_curve {
            let mut uploaded = self.uploaded_curve.borrow_mut();
            if !uploaded
                .as_ref()
                .is_some_and(|old| std::sync::Arc::ptr_eq(old, curve))
            {
                gpu.queue
                    .write_buffer(&self.uniform, 64, bytemuck::cast_slice(curve.as_ref()));
                *uploaded = Some(curve.clone());
            }
        }
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gamma"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(frame),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.uniform.as_entire_binding(),
                },
            ],
        });
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("gamma"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gamma"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: out,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit(Some(encoder.finish()));
    }
}

impl BlendPass {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> BlendPass {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("motion blur"),
            source: wgpu::ShaderSource::Wgsl(BLEND_SHADER.into()),
        });
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("motion blur"),
            entries: &[
                texture(0),
                texture(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("motion blur"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("motion blur"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_blend"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("motion blur"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        BlendPass {
            pipeline,
            layout,
            uniform,
            frames: RefCell::new([None, None]),
            last: std::cell::Cell::new(None),
        }
    }

    fn run(
        &self,
        gpu: &Gpu,
        format: wgpu::TextureFormat,
        scene: &wgpu::TextureView,
        size: (u32, u32),
        share: f32,
    ) -> wgpu::TextureView {
        let mut frames = self.frames.borrow_mut();
        if frames.iter().flatten().any(|f| f.size != size) {
            self.last.set(None);
        }
        for slot in frames.iter_mut() {
            if slot.as_ref().is_none_or(|f| f.size != size) {
                let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("motion blur"),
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
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                *slot = Some(Frame { size, texture });
            }
        }
        let view = |i: usize| {
            frames[i]
                .as_ref()
                .expect("made above")
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let (target, share) = match self.last.get() {
            Some(last) => (1 - last, share.clamp(0.0, 0.99)),
            // no history: the scene is the first frame of the blur
            None => (0, 0.0),
        };
        let history = view(self.last.get().unwrap_or(1));
        let out = view(target);
        gpu.queue.write_buffer(
            &self.uniform,
            0,
            bytemuck::cast_slice(&[share, 0.0, 0.0, 0.0]),
        );
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("motion blur"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(scene),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&history),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.uniform.as_entire_binding(),
                },
            ],
        });
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("motion blur"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("motion blur"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &out,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit(Some(encoder.finish()));
        self.last.set(Some(target));
        out
    }
}

/// The share of the previous frame the motion blur keeps, from the `blend` the track gives: the effect file's range is
/// 0 to 0.99 (`da_motionblur.ffx.xml`), so a value outside it is clamped.
pub fn motion_blur_share(blend: f32) -> f32 {
    blend.clamp(0.0, 0.99)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The motion blur keeps at most 99 percent of the last frame (the effect's range), and none for a negative value.
    #[test]
    fn the_motion_blur_share_stays_in_the_effects_range() {
        assert_eq!(motion_blur_share(0.5), 0.5);
        assert_eq!(motion_blur_share(3.0), 0.99);
        assert_eq!(motion_blur_share(-1.0), 0.0);
    }

    /// The default gamma is the identity, the ends brighten and darken by a factor of two, and the value clamps.
    #[test]
    fn the_default_gamma_is_the_identity_and_the_ends_are_a_factor_of_two() {
        assert_eq!(exponent(DEFAULT_GAMMA), 1.0);
        assert!((exponent(1.0) - 0.5).abs() < 1e-6, "brighter at 1");
        assert!((exponent(0.0) - 2.0).abs() < 1e-6, "darker at 0");
        assert_eq!(exponent(2.0), exponent(1.0), "clamped above");
        assert_eq!(exponent(-1.0), exponent(0.0), "clamped below");
        assert!(
            exponent(0.75) < 1.0 && exponent(0.25) > 1.0,
            "monotonic around the default"
        );
    }

    /// The effect's defaults change nothing; the brightness scales, the contrast moves about 0.5, a saturation of 0 is
    /// the grey of the luminance weights, and a hue of 120 degrees turns red into green.
    #[test]
    fn the_hsv_matrix_adjusts_brightness_contrast_saturation_and_hue() {
        let apply = |m: ColourMatrix, c: [f32; 3]| -> [f32; 3] {
            std::array::from_fn(|i| m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2] + m[i][3])
        };
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4);
        let colour = [0.8, 0.4, 0.2];
        assert!(close(apply(hsl_matrix(0.0, 1.0, 1.0, 1.0), colour), colour));
        assert!(close(
            apply(hsl_matrix(0.0, 1.0, 0.5, 1.0), colour),
            [0.4, 0.2, 0.1]
        ));
        assert!(close(
            apply(hsl_matrix(0.0, 1.0, 1.0, 2.0), [0.5, 0.75, 0.25]),
            [0.5, 1.0, 0.0]
        ));
        let grey = 0.3086 * 0.8 + 0.6094 * 0.4 + 0.0820 * 0.2;
        assert!(close(
            apply(hsl_matrix(0.0, 0.0, 1.0, 1.0), colour),
            [grey; 3]
        ));
        assert!(close(
            apply(hsl_matrix(120.0, 1.0, 1.0, 1.0), [1.0, 0.0, 0.0]),
            [0.0, 1.0, 0.0]
        ));
    }
}
