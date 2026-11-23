//! `da_blurdesaturate` (`postprocesseffects.erf`; layer 15, "blur and desaturate the 3D scene when the in game GUI panel is
//! brought up (inventory, character, journal, etc)"): the scene behind a panel is faded to a blurred, less saturated picture
//! over `TimeToFade` (0.25 s) and back. The effect file gives `Saturation` 0.5 and a two-pass Gaussian of `HBlurWidth` 3.
//!
//! Two passes write the scene frame to the target: across into a scratch frame, then down, the second also taking the
//! colour towards its luminance. `amount` (0 to 1, the fade) scales both. The taps (nine, Gaussian weights of sigma 1.5
//! steps, each step `HBlurWidth` pixels times the amount) and the luminance weights are GUESSED: the effect's shader is a
//! compiled material that is not read. The frontend sets the amount from the open screens (see `origins_engine::frontend`).

use std::cell::RefCell;

use crate::gpu::Gpu;

/// The effect file's `TimeToFade`, in seconds.
pub const FADE_SECONDS: f32 = 0.25;
/// The effect file's `HBlurWidth` (the step of the taps, in pixels, at a full fade) and `Saturation` (the colour kept).
const BLUR_WIDTH: f32 = 3.0;
const SATURATION: f32 = 0.5;

const SHADER: &str = "
struct Params {
    // xy: the tap step in pixels (one axis is 0). zw: the target's size. 
    step: vec4<f32>,
    // x: the share of the saturation lost (0 for the first pass).
    grey: vec4<f32>,
}
@group(0) @binding(0) var a: texture_2d<f32>;
@group(0) @binding(1) var linear: sampler;
@group(0) @binding(2) var<uniform> p: Params;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corners = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(corners[index], 0.0, 1.0);
}

@fragment
fn fs_blur(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = pos.xy / p.step.zw;
    let step = p.step.xy / p.step.zw;
    var sum = vec3<f32>(0.0);
    var total = 0.0;
    for (var k = -4; k <= 4; k = k + 1) {
        let w = exp(-f32(k * k) / 4.5);
        sum = sum + textureSampleLevel(a, linear, uv + step * f32(k), 0.0).rgb * w;
        total = total + w;
    }
    let c = sum / total;
    let grey = dot(c, vec3<f32>(0.2125, 0.7154, 0.0721));
    return vec4<f32>(mix(c, vec3<f32>(grey), p.grey.x), 1.0);
}
";

/// The pass with its scratch frame, made when a panel first opens.
pub struct PanelBlur {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: [wgpu::Buffer; 2],
    scratch: RefCell<Option<((u32, u32), wgpu::Texture)>>,
    format: wgpu::TextureFormat,
}

impl PanelBlur {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> PanelBlur {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("panel blur"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("panel blur"),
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
            label: Some("panel blur"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("panel blur"),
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
                entry_point: Some("fs_blur"),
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
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let uniform = || {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("panel blur"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        PanelBlur {
            pipeline,
            layout,
            sampler,
            uniforms: [uniform(), uniform()],
            scratch: RefCell::new(None),
            format,
        }
    }

    /// Write the scene `frame` to `out`, blurred and desaturated by `amount` (0 to 1).
    pub fn apply(
        &self,
        gpu: &Gpu,
        out: &wgpu::TextureView,
        frame: &wgpu::TextureView,
        size: (u32, u32),
        amount: f32,
    ) {
        let mut scratch = self.scratch.borrow_mut();
        if scratch.as_ref().is_none_or(|(s, _)| *s != size) {
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("panel blur"),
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
            *scratch = Some((size, texture));
        }
        let mid = scratch
            .as_ref()
            .expect("made above")
            .1
            .create_view(&wgpu::TextureViewDescriptor::default());
        let amount = amount.clamp(0.0, 1.0);
        let step = BLUR_WIDTH * amount;
        let (w, h) = (size.0.max(1) as f32, size.1.max(1) as f32);
        let passes = [
            (frame, &mid, [step, 0.0, w, h], 0.0),
            (&mid, out, [0.0, step, w, h], (1.0 - SATURATION) * amount),
        ];
        for (i, (from, to, step, grey)) in passes.iter().enumerate() {
            let data: [f32; 8] = [step[0], step[1], step[2], step[3], *grey, 0.0, 0.0, 0.0];
            gpu.queue
                .write_buffer(&self.uniforms[i], 0, bytemuck::cast_slice(&data));
            let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("panel blur"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(from),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.uniforms[i].as_entire_binding(),
                    },
                ],
            });
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("panel blur"),
                });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("panel blur"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: to,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_effect_file_values() {
        // da_blurdesaturate.ffx.xml: TimeToFade 0.25, Saturation 0.5, HBlurWidth 3
        assert_eq!((FADE_SECONDS, SATURATION, BLUR_WIDTH), (0.25, 0.5, 3.0));
    }
}
