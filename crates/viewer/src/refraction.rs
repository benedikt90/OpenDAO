//! Screen displacement from Origins' DistortionGeom and Distortion passes.
use crate::gpu::{Gpu, DEPTH_FORMAT};
use crate::particles::{ParticleBlend, ParticleVertex, PreparedBatch};

pub(crate) struct Refraction {
    size: (u32, u32),
    samples: u32,
    pub scene: wgpu::TextureView,
    field: wgpu::TextureView,
    multisampled_field: Option<wgpu::TextureView>,
    vectors: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
    inputs: wgpu::BindGroup,
}

impl Refraction {
    pub fn matches(&self, size: (u32, u32), samples: u32) -> bool {
        self.size == size && self.samples == samples
    }

    pub fn new(
        gpu: &Gpu,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        samples: u32,
        camera: &wgpu::BindGroupLayout,
        material: &wgpu::BindGroupLayout,
    ) -> Self {
        let device = &gpu.device;
        let target = |format, count| {
            let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
                | if count == 1 {
                    wgpu::TextureUsages::TEXTURE_BINDING
                } else {
                    wgpu::TextureUsages::empty()
                };
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("refraction frame"),
                    size: wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: count,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let scene = target(format, 1);
        let field_format = wgpu::TextureFormat::Rgba8Unorm;
        let field = target(field_format, 1);
        let multisampled_field = (samples > 1).then(|| target(field_format, samples));
        let shader = |code: &'static str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("refraction"),
                source: wgpu::ShaderSource::Wgsl(code.into()),
            })
        };
        let mask = shader(include_str!("refraction.wgsl"));
        let compose = shader(include_str!("refraction_composite.wgsl"));
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("distortion mask layout"),
            bind_group_layouts: &[camera, material],
            push_constant_ranges: &[],
        });
        let attributes = wgpu::vertex_attr_array![0 => Float32x3,1 => Float32x2,2 => Float32x4];
        let buffers = [wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<ParticleVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &attributes,
        }];
        let pipeline = |label,
                        layout,
                        shader: &wgpu::ShaderModule,
                        vs,
                        fs,
                        buffers: &[wgpu::VertexBufferLayout],
                        depth_stencil,
                        count,
                        format,
                        blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout,
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers,
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: Default::default(),
                depth_stencil,
                multisample: wgpu::MultisampleState {
                    count,
                    ..Default::default()
                },
                multiview: None,
                cache: None,
            })
        };
        let blend = |dst_factor| wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::DstAlpha,
            dst_factor,
            operation: wgpu::BlendOperation::Add,
        };
        let vectors = pipeline(
            "distortion vectors",
            Some(&layout),
            &mask,
            "mask_vs",
            "mask_fs",
            &buffers,
            Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            samples,
            field_format,
            Some(wgpu::BlendState {
                color: blend(wgpu::BlendFactor::OneMinusDstAlpha),
                alpha: blend(wgpu::BlendFactor::Zero),
            }),
        );
        let composite = pipeline(
            "apply distortion",
            None,
            &compose,
            "vs",
            "fs",
            &[],
            None,
            1,
            format,
            None,
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let inputs = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("refraction inputs"),
            layout: &composite.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&scene),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&field),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        Self {
            size,
            samples,
            scene,
            field,
            multisampled_field,
            vectors,
            composite,
            inputs,
        }
    }

    pub fn apply(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        camera: &wgpu::BindGroup,
        depth: &wgpu::TextureView,
        out: &wgpu::TextureView,
        batches: &[PreparedBatch],
        timing: Option<&crate::gpu::GpuTiming>,
    ) {
        {
            let ms = self.multisampled_field.as_ref();
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("distortion field"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: ms.unwrap_or(&self.field),
                    resolve_target: ms.map(|_| &self.field),
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 127.0 / 255.0,
                            g: 127.0 / 255.0,
                            b: 0.,
                            a: 1.,
                        }),
                        store: if ms.is_some() {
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
                timestamp_writes: timing.map(|t| t.refraction(true)),
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.vectors);
            pass.set_bind_group(0, camera, &[]);
            for batch in batches {
                if !matches!(batch.blend, ParticleBlend::Distortion(_)) {
                    continue;
                }
                pass.set_bind_group(1, &batch.group, &[]);
                pass.set_vertex_buffer(0, batch.vertices.slice(batch.range.clone()));
                pass.draw(0..batch.count, 0..1);
            }
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("composite refraction"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: out,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timing.map(|t| t.refraction(false)),
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.composite);
        pass.set_bind_group(0, &self.inputs, &[]);
        pass.draw(0..3, 0..1);
    }
}
