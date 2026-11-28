//! The area-authored Fade vision pass. The two masks come from the installed game.
use std::cell::RefCell;

use crate::gpu::{target_view, Gpu};

const SHADER: &str = r#"
struct Params {
    size: vec2<f32>,
    strength: f32,
    time: f32,
}

@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var mask: texture_2d<f32>;
@group(0) @binding(2) var linear: sampler;
@group(0) @binding(3) var<uniform> p: Params;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corners = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(corners[index], 0.0, 1.0);
}

fn rgb(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(scene, linear, uv, 0.0).rgb;
}

@fragment
fn radial(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = position.xy / p.size;
    // The displacement of each corner points toward the centre. Interpolate it
    // across the frame as the full-screen quad does.
    let step = (vec2(0.5) - uv) * (sqrt(2.0) * p.strength) / p.size;
    let weights = array(0.30, 0.25, 0.15, 0.12, 0.08, 0.06, 0.04);
    var colour = vec3(0.0);
    for (var i = 0u; i < 7u; i++) {
        colour += rgb(uv + step * f32(i)) * weights[i];
    }
    let grey = dot(colour, vec3(0.30, 0.59, 0.11));
    let saturation = textureSampleLevel(mask, linear, uv, 0.0).a;
    return vec4(mix(vec3(grey), colour, saturation), 1.0);
}

@fragment
fn ripple(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = position.xy / p.size;
    let phase = fract(uv + p.time * vec2(0.048, 0.042));
    let tau = 6.2831853;
    let slow = (fract(phase * 0.99981135 + 0.5) - 0.5) * tau;
    let fast = (fract(phase * vec2(31.993963, 39.992455) + 0.5) - 0.5) * tau;
    let offset = vec2(
        0.003 * cos(slow.y) + 0.002 * sin(fast.y),
        0.003 * sin(slow.x) + 0.002 * cos(fast.x)
    );
    let amount = 1.0 - textureSampleLevel(mask, linear, uv, 0.0).a;
    return vec4(mix(rgb(uv), rgb(uv + offset * amount), 0.5), 1.0);
}
"#;

pub(crate) struct FadeVision {
    passes: [wgpu::RenderPipeline; 2],
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    format: wgpu::TextureFormat,
    targets: RefCell<Option<((u32, u32), [wgpu::TextureView; 2])>>,
}

impl FadeVision {
    pub(crate) fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Fade vision"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: fragment,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Fade vision"),
            entries: &[
                texture(0),
                texture(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: fragment,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: fragment,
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
            label: Some("Fade vision"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let passes = ["radial", "ripple"].map(|entry| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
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
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fade vision"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            passes,
            layout,
            sampler,
            params,
            format,
            targets: RefCell::new(None),
        }
    }

    pub(crate) fn apply(
        &self,
        gpu: &Gpu,
        scene: &wgpu::TextureView,
        masks: [&wgpu::TextureView; 2],
        size: (u32, u32),
        strength: f32,
        time: f32,
    ) -> wgpu::TextureView {
        let mut cache = self.targets.borrow_mut();
        if cache.as_ref().is_none_or(|(old_size, _)| *old_size != size) {
            *cache = Some((size, std::array::from_fn(|_| self.target(gpu, size))));
        }
        let (_, views) = cache.as_ref().expect("Fade targets created above");
        let data = [size.0 as f32, size.1 as f32, strength, time];
        gpu.queue
            .write_buffer(&self.params, 0, bytemuck::cast_slice(&data));
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Fade vision"),
            });
        for (index, source) in [scene, &views[0]].into_iter().enumerate() {
            let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Fade vision"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(source),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(masks[index]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: self.params.as_entire_binding(),
                    },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Fade vision"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &views[index],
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
            pass.set_pipeline(&self.passes[index]);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit(Some(encoder.finish()));
        views[1].clone()
    }

    fn target(&self, gpu: &Gpu, size: (u32, u32)) -> wgpu::TextureView {
        target_view(
            gpu,
            size,
            self.format,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        )
    }
}
