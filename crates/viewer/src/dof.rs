//! Depth of field: the `da_dof` frame buffer effect (`da_dof.ffx.xml`, "based on the GPU Gems 3 article by H.Earl", material
//! `dof` of the `DAEffects` library), as the shader bytecode (`scripts/shader_ref/sm3.py`) does it, in five passes:
//!
//! 1. `CoCDownsample.psh` into a half-size frame: the colour is the mean of the four full-size pixels, the alpha the largest
//!    near circle of confusion of their depths, `sat((FocusDistance - FocalRadius - z) / NearFade)` (`z` the depth times
//!    `fFocalPlane`, the far distance: the view distance here).
//! 2. `TwoPassBlurCoCHorizontl.psh`: seven taps `WeightBlur` texels apart, weights (0.05, 0.1, 0.2, 0.3, 0.2, 0.1, 0.05), and
//!    the alpha `2 * max(blurred, own) - own`.
//! 3. `TwoPassBlurCoCVertical.psh`: the same down, the own alpha read from the downsampled frame of pass 1.
//! 4. `SmallBlur.psh`: four taps at corners `ArtifactBlur` texels wide, averaged ("to get rid of artifacts").
//! 5. `ComposeDoF.psh` at full size: the far circle `sat((z - FocusDistance - FocalRadius) / FarFade)`, the larger of that
//!    and the blurred alpha, times `MaxBlur`, is the share of the pass 4 colour over the scene (`SRCALPHA, INVSRCALPHA`).
//!
//! The scene is drawn into an intermediate frame, and the passes write it to the target. The parameters are the cutscene's
//! `da_dof` track (see `origins_engine::cutscene_play`). The depth buffer here is the GPU's: the view distance of a pixel is the
//! third row of the view-projection dotted with the unprojected point. The original reads a packed depth texture; that
//! decode is not needed. Pass 4's samples are bilinear and pass 5's point (`composedof.sta.xml`); the port samples pass 4
//! bilinear too. Not ported: `Debug_RenderBlurRadius` (a toolset view).

use std::cell::RefCell;

use glam::Mat4;

use crate::gpu::Gpu;

/// The uniform: the inverse view-projection (16 floats), the third row of the view-projection (4), the focus (focus,
/// focal radius, near fade, far fade), the blur (max blur, weight blur, artifact blur, 0) and the sizes (the target's
/// width and height, the scene's width and height).
const UNIFORM_FLOATS: usize = 32;
/// The passes, in order: coc, horizontal blur, vertical blur, small blur, compose.
const PASSES: usize = 5;

/// One frame's depth of field: the focus and blur, and the size of the frame it applies to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DofParams {
    /// The distance in focus, in metres from the camera.
    pub focus: f32,
    /// How far from the focus a pixel stays sharp, in metres.
    pub focal_radius: f32,
    /// The metres over which the blur grows in front of the focal range.
    pub near_fade: f32,
    /// The metres over which the blur grows behind the focal range.
    pub far_fade: f32,
    /// The blur at the largest circle of confusion, in [0, 1] (the track's `MaxBlur`).
    pub max_blur: f32,
    /// The size of the frame in pixels.
    pub size: (u32, u32),
}

/// The effect file's `WeightBlur` (the step of the circle-of-confusion blur, in half-size texels) and `ArtifactBlur`
/// (the width of the small blur). `conversation_dof_values.gda` has other values per row; which row a shot takes is
/// unread (see `origins_engine::conversation_camera`), so the file's defaults are used.
const WEIGHT_BLUR: f32 = 2.0;
const ARTIFACT_BLUR: f32 = 1.3;

/// The frames of one size: the scene and the four half-size frames (the downsample, the two blurs, the small blur).
struct Targets {
    size: (u32, u32),
    scene: wgpu::Texture,
    half: [wgpu::Texture; 4],
}

/// The depth of field pass, with its frames, made when a frame is first blurred.
pub struct Dof {
    pipelines: [wgpu::RenderPipeline; PASSES],
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: [wgpu::Buffer; PASSES],
    targets: RefCell<Option<Targets>>,
    format: wgpu::TextureFormat,
}

const SHADER: &str = "
struct Params {
    inv_view_proj: mat4x4<f32>,
    row3: vec4<f32>,
    focus: vec4<f32>,
    blur: vec4<f32>,
    size: vec4<f32>,
}
@group(0) @binding(0) var a: texture_2d<f32>;
@group(0) @binding(1) var b: texture_2d<f32>;
@group(0) @binding(2) var linear: sampler;
@group(0) @binding(3) var depth: texture_depth_2d;
@group(0) @binding(4) var<uniform> p: Params;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corners = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(corners[index], 0.0, 1.0);
}

// The view distance of the full-size pixel: its depth, unprojected to a world point, dotted with the third row of
// the view-projection (which is the view depth for a perspective projection).
fn view_distance(px: vec2<i32>) -> f32 {
    let full = vec2<i32>(p.size.zw);
    let q = clamp(px, vec2<i32>(0), full - vec2<i32>(1));
    let d = textureLoad(depth, q, 0);
    let uv = (vec2<f32>(q) + vec2<f32>(0.5, 0.5)) / p.size.zw;
    let ndc = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    let h = p.inv_view_proj * ndc;
    let world = h.xyz / h.w;
    return dot(p.row3.xyz, world) + p.row3.w;
}

// CoCDownsample.vsh: the near circle (c3 - c4 - z) / max(NearFade, 0.001).
fn near_coc(z: f32) -> f32 {
    return clamp((p.focus.x - p.focus.y - z) / max(p.focus.z, 0.001), 0.0, 1.0);
}

// Pass 1: the half-size frame, the colour the mean of four pixels, the alpha the largest of their near circles.
@fragment
fn fs_coc(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let base = vec2<i32>(pos.xy) * 2;
    let full = vec2<i32>(p.size.zw);
    var sum = vec3<f32>(0.0);
    var coc = 0.0;
    for (var i = 0; i < 4; i = i + 1) {
        let px = clamp(base + vec2<i32>(i & 1, i >> 1), vec2<i32>(0), full - vec2<i32>(1));
        sum = sum + textureLoad(a, px, 0).rgb;
        coc = max(coc, near_coc(view_distance(px)));
    }
    return vec4<f32>(sum * 0.25, coc);
}

fn blur7(src: texture_2d<f32>, uv: vec2<f32>, step: vec2<f32>) -> vec4<f32> {
    var sum = textureSampleLevel(src, linear, uv - step * 3.0, 0.0) * 0.05;
    sum = sum + textureSampleLevel(src, linear, uv - step * 2.0, 0.0) * 0.1;
    sum = sum + textureSampleLevel(src, linear, uv - step, 0.0) * 0.2;
    sum = sum + textureSampleLevel(src, linear, uv, 0.0) * 0.3;
    sum = sum + textureSampleLevel(src, linear, uv + step, 0.0) * 0.2;
    sum = sum + textureSampleLevel(src, linear, uv + step * 2.0, 0.0) * 0.1;
    sum = sum + textureSampleLevel(src, linear, uv + step * 3.0, 0.0) * 0.05;
    return sum;
}

// Passes 2 and 3: the seven-tap blur of `a` along x then y; the alpha keeps the near circle of the downsample `b`
// (`2 * max(blurred, own) - own`).
fn blur_pass(pos: vec4<f32>, along: vec2<f32>) -> vec4<f32> {
    let uv = pos.xy / p.size.xy;
    let sum = blur7(a, uv, along * p.blur.y / p.size.xy);
    let own = textureSampleLevel(b, linear, uv, 0.0).a;
    return vec4<f32>(sum.rgb, clamp(2.0 * max(sum.a, own) - own, 0.0, 1.0));
}

@fragment
fn fs_blur_h(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return blur_pass(pos, vec2<f32>(1.0, 0.0));
}

@fragment
fn fs_blur_v(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return blur_pass(pos, vec2<f32>(0.0, 1.0));
}

// Pass 4: SmallBlur.psh, the four corners half an ArtifactBlur from the pixel.
@fragment
fn fs_small(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = pos.xy / p.size.xy;
    let h = 0.5 * p.blur.z / p.size.xy;
    return (textureSampleLevel(a, linear, uv + vec2<f32>(-h.x, -h.y), 0.0)
        + textureSampleLevel(a, linear, uv + vec2<f32>(h.x, -h.y), 0.0)
        + textureSampleLevel(a, linear, uv + vec2<f32>(-h.x, h.y), 0.0)
        + textureSampleLevel(a, linear, uv + vec2<f32>(h.x, h.y), 0.0)) * 0.25;
}

// Pass 5: ComposeDoF.psh, the far circle and the blurred near alpha, the blurred colour over the scene by their larger.
@fragment
fn fs_compose(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let px = vec2<i32>(pos.xy);
    let z = view_distance(px);
    let far = clamp((z - p.focus.x - p.focus.y) / max(p.focus.w, 0.001), 0.0, 1.0);
    let blurred = textureSampleLevel(b, linear, pos.xy / p.size.xy, 0.0);
    let coc = max(blurred.a, far) * p.blur.x;
    let scene = textureLoad(a, px, 0);
    return vec4<f32>(mix(scene.rgb, blurred.rgb, coc), scene.a);
}
";

fn frame_texture(
    device: &wgpu::Device,
    size: (u32, u32),
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("depth of field"),
        size: wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

/// The half-size frames' size for a scene of `size`.
fn half_size(size: (u32, u32)) -> (u32, u32) {
    (size.0.div_ceil(2).max(1), size.1.div_ceil(2).max(1))
}

impl Dof {
    /// The pass, writing frames of `format`.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Dof {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("depth of field"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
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
            label: Some("depth of field"),
            entries: &[
                texture(0),
                texture(1),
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
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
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
            label: Some("depth of field"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let make = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("depth of field"),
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
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview: None,
                cache: None,
            })
        };
        let pipelines = [
            make("fs_coc"),
            make("fs_blur_h"),
            make("fs_blur_v"),
            make("fs_small"),
            make("fs_compose"),
        ];
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("depth of field"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let uniform = || {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("depth of field"),
                size: (UNIFORM_FLOATS * 4) as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Dof {
            pipelines,
            layout,
            sampler,
            uniforms: std::array::from_fn(|_| uniform()),
            targets: RefCell::new(None),
            format,
        }
    }

    fn ensure(&self, device: &wgpu::Device, size: (u32, u32)) {
        let mut targets = self.targets.borrow_mut();
        if targets.as_ref().is_none_or(|t| t.size != size) {
            let half = half_size(size);
            *targets = Some(Targets {
                size,
                scene: frame_texture(device, size, self.format),
                half: std::array::from_fn(|_| frame_texture(device, half, self.format)),
            });
        }
    }

    /// A view of the frame the scene is drawn into before the pass, of `size` (made again when the size
    /// changes). The depth buffer the scene is drawn with must be sampleable (see `gpu`).
    pub fn scene_view(&self, device: &wgpu::Device, size: (u32, u32)) -> wgpu::TextureView {
        self.ensure(device, size);
        let targets = self.targets.borrow();
        let targets = targets.as_ref().expect("made above");
        targets
            .scene
            .create_view(&wgpu::TextureViewDescriptor::default())
    }

    /// Blur the scene frame (see [`Dof::scene_view`]) into `out`, by the depth in `depth`, with the camera
    /// `view_proj` the scene was drawn with.
    pub fn apply(
        &self,
        gpu: &Gpu,
        out: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        view_proj: Mat4,
        params: DofParams,
    ) {
        let targets = self.targets.borrow();
        let Some(targets) = targets.as_ref().filter(|t| t.size == params.size) else {
            return;
        };
        let view = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
        let scene = view(&targets.scene);
        let [coc, blur_h, blur_v, small] = [
            view(&targets.half[0]),
            view(&targets.half[1]),
            view(&targets.half[2]),
            view(&targets.half[3]),
        ];
        let full = (params.size.0.max(1) as f32, params.size.1.max(1) as f32);
        let half = half_size(params.size);
        let half = (half.0 as f32, half.1 as f32);
        // Per pass: the textures bound at 0 and 1, the target, and the target's size
        let passes: [(
            &wgpu::TextureView,
            &wgpu::TextureView,
            &wgpu::TextureView,
            (f32, f32),
        ); PASSES] = [
            (&scene, &scene, &coc, half),
            (&coc, &coc, &blur_h, half),
            (&blur_h, &coc, &blur_v, half),
            (&blur_v, &blur_v, &small, half),
            (&scene, &small, out, full),
        ];
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("depth of field"),
            });
        for (i, (a, b, target, size)) in passes.into_iter().enumerate() {
            let mut data = [0.0f32; UNIFORM_FLOATS];
            data[..16].copy_from_slice(&view_proj.inverse().to_cols_array());
            data[16..20].copy_from_slice(&view_proj.row(3).to_array());
            data[20..24].copy_from_slice(&[
                params.focus,
                params.focal_radius,
                params.near_fade,
                params.far_fade,
            ]);
            data[24..28].copy_from_slice(&[params.max_blur, WEIGHT_BLUR, ARTIFACT_BLUR, 0.0]);
            data[28..32].copy_from_slice(&[size.0, size.1, full.0, full.1]);
            gpu.queue
                .write_buffer(&self.uniforms[i], 0, bytemuck::cast_slice(&data));
            let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("depth of field"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(a),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(b),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(depth),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: self.uniforms[i].as_entire_binding(),
                    },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("depth of field"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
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
            pass.set_pipeline(&self.pipelines[i]);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit(Some(encoder.finish()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_half_frames_round_up() {
        assert_eq!(half_size((1024, 768)), (512, 384));
        assert_eq!(half_size((1025, 3)), (513, 2));
    }
}
