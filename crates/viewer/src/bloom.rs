//! Bloom: the area's `da_bloom` frame buffer effect (`da_bloom.ffx.xml`, material `dabloom.mat.xml`).
//! The scene is drawn into an intermediate frame, and four passes write it to the target:
//!
//! 1. `IlluminationMaskMult.psh` into a half-size mask: `c * (lum(c) + Brightness) * (1 + Contrast)`, with
//!    `lum = (0.2125, 0.7154, 0.0721) . c` (the A8R8G8B8 target clamps to [0, 1]).
//! 2. and 3. `TwoPassBlurBloom7.psh` across, then down: seven taps `k * BlurWidth / WindowWidth` apart in
//!    texture space (k = 0, +-1, +-2, +-3), averaged; a pixel whose alpha is at least the average keeps its
//!    own value (`cmp` on `centre.a - 0.142857 * sum.a`).
//! 4. `BloomBlend.psh` with `BloomBlend.sta` (SRCALPHA, ONE): the frame plus `mask.rgb * mask.a * GlowIntensity`.
//!
//! The values are each area's (`EnvAreaFrameBufEffectList`, 156 of 158 ARLs list `da_bloom`), over the
//! effect file's defaults. Checked against the original's frames with frame buffer effects on and off
//! (Slot_7, the werewolves' lair): on the static wall the model is within one level of 255.

use std::cell::RefCell;

use crate::gpu::Gpu;

/// The `da_bloom` parameters of an area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BloomParams {
    pub brightness: f32,
    pub contrast: f32,
    pub glow_intensity: f32,
    pub h_blur_width: f32,
    pub v_blur_width: f32,
}

impl Default for BloomParams {
    /// The values of `da_bloom.ffx.xml`.
    fn default() -> Self {
        BloomParams {
            brightness: 0.5,
            contrast: 0.5,
            glow_intensity: 0.25,
            h_blur_width: 2.0,
            v_blur_width: 2.0,
        }
    }
}

const MASK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

const SHADER: &str = "
struct Params {
    // x: brightness, y: contrast, z: glow intensity.
    effect: vec4<f32>,
    // xy: the blur's step in texture space. zw: the size of the target in pixels.
    step: vec4<f32>,
}
@group(0) @binding(0) var a: texture_2d<f32>;
@group(0) @binding(1) var b: texture_2d<f32>;
@group(0) @binding(2) var linear: sampler;
@group(0) @binding(3) var<uniform> p: Params;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corners = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(corners[index], 0.0, 1.0);
}

@fragment
fn fs_mask(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureSampleLevel(a, linear, pos.xy / p.step.zw, 0.0);
    let k = (dot(c.rgb, vec3<f32>(0.2125, 0.7154, 0.0721)) + p.effect.x) * (1.0 + p.effect.y);
    // ponytail: the frame's alpha is taken as 1 (the port's scene writes no glow alpha).
    return clamp(vec4<f32>(c.rgb, 1.0) * k, vec4<f32>(0.0), vec4<f32>(1.0));
}

@fragment
fn fs_blur(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = pos.xy / p.step.zw;
    let centre = textureSampleLevel(a, linear, uv, 0.0);
    var sum = centre;
    for (var k = 1; k <= 3; k = k + 1) {
        let o = p.step.xy * f32(k);
        sum = sum + textureSampleLevel(a, linear, uv + o, 0.0) + textureSampleLevel(a, linear, uv - o, 0.0);
    }
    let average = sum * 0.142857;
    return select(average, centre, centre.a - average.a >= 0.0);
}

@fragment
fn fs_pyramid(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv=pos.xy/p.step.zw;
    let d=p.step.xy;
    let e=vec2<f32>(d.x,-d.y);
    let c=0.25*(textureSampleLevel(a,linear,uv+d,0.0)+textureSampleLevel(a,linear,uv-d,0.0)
        +textureSampleLevel(a,linear,uv+e,0.0)+textureSampleLevel(a,linear,uv-e,0.0));
    return c;
}
@fragment
fn fs_recombine(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv=pos.xy/p.step.zw;
    return mix(textureSampleLevel(a,linear,uv,0.0),textureSampleLevel(b,linear,uv,0.0),0.36);
}

@fragment
fn fs_blend(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let frame = textureLoad(a, vec2<i32>(pos.xy), 0);
    let mask = textureSampleLevel(b, linear, pos.xy / p.step.zw, 0.0);
    var rgb = frame.rgb + mask.rgb * (mask.a * p.effect.z);
    if (p.effect.w > 0.5) {
        // The assets are already display-referred. Retain their toe and midtones,
        // then roll highlights into a hue-preserving shoulder after bloom.
        rgb = max(vec3<f32>(0.0),rgb);
        let peak = max(rgb.r, max(rgb.g,rgb.b));
        let above = max(peak - 0.68,0.0);
        let roll = 0.68 + above/(1.0 + above/0.32);
        rgb *= min(1.0,roll/max(peak,1e-5));
    }
    return vec4<f32>(rgb, select(1.0,frame.a,p.effect.z==0.0));
}
";

/// The pass's targets for one frame size: the scene frame and the two half-size masks.
struct Targets {
    size: (u32, u32),
    frame: wgpu::Texture,
    mask: [wgpu::Texture; 2],
    coarse: Option<[wgpu::Texture; 3]>,
}

/// The bloom pass, with its targets, made when a frame is first drawn with bloom.
pub struct Bloom {
    mask: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    pyramid: Option<[wgpu::RenderPipeline; 2]>,
    blend: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// One uniform per pass: mask, across, down, blend.
    uniforms: [wgpu::Buffer; 8],
    targets: RefCell<Option<Targets>>,
    format: wgpu::TextureFormat,
}

fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn texture(device: &wgpu::Device, size: (u32, u32), format: wgpu::TextureFormat) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("bloom"),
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

impl Bloom {
    /// The pass, writing frames of `format`.
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        scene: wgpu::TextureFormat,
    ) -> Bloom {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bloom"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bloom"),
            entries: &[
                texture_entry(0),
                texture_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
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
            label: Some("bloom"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = |entry: &str, format: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("bloom"),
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
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("bloom"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform = || {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("bloom"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Bloom {
            mask: pipeline("fs_mask", MASK_FORMAT),
            blur: pipeline("fs_blur", MASK_FORMAT),
            blend: pipeline("fs_blend", format),
            layout,
            sampler,
            uniforms: std::array::from_fn(|_| uniform()),
            pyramid: crate::features::MULTISCALE_BLOOM.on().then(|| {
                [
                    pipeline("fs_pyramid", MASK_FORMAT),
                    pipeline("fs_recombine", MASK_FORMAT),
                ]
            }),
            targets: RefCell::new(None),
            format: scene,
        }
    }

    /// A view of the frame the scene is drawn into before the pass, of `size` (made again when the size
    /// changes).
    pub fn scene_view(&self, device: &wgpu::Device, size: (u32, u32)) -> wgpu::TextureView {
        let mut targets = self.targets.borrow_mut();
        if targets.as_ref().is_none_or(|t| t.size != size) {
            let half = (size.0 / 2, size.1 / 2);
            *targets = Some(Targets {
                size,
                frame: texture(device, size, self.format),
                coarse: self.pyramid.is_some().then(|| {
                    [4, 8, 4].map(|scale| {
                        texture(
                            device,
                            ((size.0 / scale).max(1), (size.1 / scale).max(1)),
                            MASK_FORMAT,
                        )
                    })
                }),
                mask: [
                    texture(device, half, MASK_FORMAT),
                    texture(device, half, MASK_FORMAT),
                ],
            });
        }
        let t = targets.as_ref().expect("made above");
        t.frame.create_view(&wgpu::TextureViewDescriptor::default())
    }

    /// Write the scene frame (see [`Bloom::scene_view`]) with the bloom of `params` into `out`.
    pub fn apply(&self, gpu: &Gpu, out: &wgpu::TextureView, params: BloomParams) {
        let guard = self.targets.borrow();
        let Some(t) = guard.as_ref() else {
            return;
        };
        let view =
            |texture: &wgpu::Texture| texture.create_view(&wgpu::TextureViewDescriptor::default());
        let (frame, mask_a, mask_b) = (view(&t.frame), view(&t.mask[0]), view(&t.mask[1]));
        let (w, h) = (t.size.0.max(1) as f32, t.size.1.max(1) as f32);
        let (hw, hh) = ((t.size.0 / 2).max(1) as f32, (t.size.1 / 2).max(1) as f32);
        let effect = [
            params.brightness,
            params.contrast,
            params.glow_intensity,
            f32::from(self.format == wgpu::TextureFormat::Rgba16Float),
        ];
        let steps = [
            [0.0, 0.0, hw, hh],
            [params.h_blur_width / w, 0.0, hw, hh],
            [0.0, params.v_blur_width / h, hw, hh],
            [0.0, 0.0, w, h],
            [
                0.8 / hw,
                0.8 / hh,
                (hw / 2.).floor().max(1.),
                (hh / 2.).floor().max(1.),
            ],
            [
                1.6 / hw,
                1.6 / hh,
                (hw / 4.).floor().max(1.),
                (hh / 4.).floor().max(1.),
            ],
            [0., 0., (hw / 2.).floor().max(1.), (hh / 2.).floor().max(1.)],
            [0., 0., hw, hh],
        ];
        for (buffer, step) in self
            .uniforms
            .iter()
            .take(if self.pyramid.is_some() { 8 } else { 4 })
            .zip(steps)
        {
            let data: [f32; 8] = [
                effect[0], effect[1], effect[2], effect[3], step[0], step[1], step[2], step[3],
            ];
            gpu.queue
                .write_buffer(buffer, 0, bytemuck::cast_slice(&data));
        }
        let bind = |a: &wgpu::TextureView, b: &wgpu::TextureView, uniform: &wgpu::Buffer| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bloom"),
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
                        resource: uniform.as_entire_binding(),
                    },
                ],
            })
        };
        let coarse = t.coarse.as_ref().map(|all| all.each_ref().map(view));
        let mut passes = vec![
            (&self.mask, bind(&frame, &frame, &self.uniforms[0]), &mask_a),
            (
                &self.blur,
                bind(&mask_a, &mask_a, &self.uniforms[1]),
                &mask_b,
            ),
            (
                &self.blur,
                bind(&mask_b, &mask_b, &self.uniforms[2]),
                &mask_a,
            ),
        ];
        let mut mask = &mask_a;
        if params.glow_intensity == 0. {
            passes.clear();
            mask = &frame;
        } else if let (Some([down, up]), Some([q, e, q2])) = (&self.pyramid, &coarse) {
            passes.extend([
                (down, bind(&mask_a, &mask_a, &self.uniforms[4]), q),
                (down, bind(q, q, &self.uniforms[5]), e),
                (up, bind(q, e, &self.uniforms[6]), q2),
                (up, bind(&mask_a, q2, &self.uniforms[7]), &mask_b),
            ]);
            mask = &mask_b;
        }
        passes.push((&self.blend, bind(&frame, mask, &self.uniforms[3]), out));
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bloom"),
            });
        for (pipeline, bind, target) in &passes {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bloom"),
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
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit(Some(encoder.finish()));
    }
}
