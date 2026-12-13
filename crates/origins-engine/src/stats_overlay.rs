//! A small on-screen readout. Rasterized at the stats update rate and drawn as one quad.

use viewer::{gpu::Gpu, profile};

const WIDTH: u32 = 212;
const HEIGHT: u32 = 49;
const EXTENT: wgpu::Extent3d = wgpu::Extent3d {
    width: WIDTH,
    height: HEIGHT,
    depth_or_array_layers: 1,
};
const SHADER: &str = "
@group(0) @binding(0) var text: texture_2d<f32>;
struct Out { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
    let p = array(vec2<f32>(0.0, 0.0), vec2<f32>(2.0, 0.0), vec2<f32>(0.0, 2.0))[i];
    return Out(vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0), p);
}
@fragment fn fs(o: Out) -> @location(0) vec4<f32> {
    return textureLoad(text, vec2<i32>(o.uv * vec2<f32>(textureDimensions(text))), 0);
}
";

pub(crate) struct StatsOverlay {
    texture: wgpu::Texture,
    binding: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
    text: String,
}

impl StatsOverlay {
    pub(crate) fn new(gpu: &Gpu, format: wgpu::TextureFormat) -> Self {
        let device = &gpu.device;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("performance panel"),
            size: EXTENT,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("performance panel"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("performance panel"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("performance panel"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(
                    &texture.create_view(&Default::default()),
                ),
            }],
        });
        Self {
            texture,
            binding,
            pipeline,
            text: String::new(),
        }
    }

    pub(crate) fn set_stats(
        &mut self,
        gpu: &Gpu,
        summary: Option<&profile::Summary>,
        size: (u32, u32),
    ) {
        let (draws, skinned) = profile::frame_draws();
        let text = match summary {
            Some(s) => format!(
                "{:.1} FPS  {}X{}\nFRAME {:.1} MS  P95 {:.1}\nCPU   {:.1} MS  P95 {:.1}\nDRAWS {draws}  SKINNED {skinned}",
                s.fps, size.0, size.1, s.interval[0], s.interval[1], s.cpu[0], s.cpu[1],
            ),
            None => "CTRL F3  PERFORMANCE\nSAMPLING...".into(),
        };
        self.set_text(gpu, text);
    }
    pub(crate) fn set_text(&mut self, gpu: &Gpu, text: String) {
        if text == self.text {
            return;
        }
        let mut pixels = [13, 18, 24, 225].repeat((WIDTH * HEIGHT) as usize);
        for (line, text) in text.lines().take(4).enumerate() {
            for (column, byte) in text.bytes().take(34).enumerate() {
                for (y, bits) in glyph(byte).into_iter().enumerate() {
                    for x in 0..5 {
                        if bits & (16 >> x) != 0 {
                            let index =
                                ((6 + line * 10 + y) * WIDTH as usize + 5 + column * 6 + x) * 4;
                            pixels[index..index + 4].copy_from_slice(&[231, 239, 244, 255]);
                        }
                    }
                }
            }
        }
        gpu.queue.write_texture(
            self.texture.as_image_copy(),
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(WIDTH * 4),
                rows_per_image: Some(HEIGHT),
            },
            EXTENT,
        );
        self.text = text;
    }

    pub(crate) fn draw(&self, gpu: &Gpu, target: &wgpu::TextureView, size: (u32, u32), dpi: f64) {
        self.draw_at(gpu, target, size, dpi, false)
    }
    pub(crate) fn draw_orders(
        &self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        size: (u32, u32),
        dpi: f64,
    ) {
        self.draw_at(gpu, target, size, dpi, true)
    }
    fn draw_at(
        &self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        size: (u32, u32),
        dpi: f64,
        orders: bool,
    ) {
        let margin = 8.0;
        let max_scale = ((size.0 as f32 - 2.0 * margin) / WIDTH as f32)
            .min((size.1 as f32 - 2.0 * margin) / HEIGHT as f32);
        if max_scale <= 0.0 {
            return;
        }
        let scale = ((dpi as f32 * 1.6).round().max(1.0)).min(max_scale);
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("performance panel"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("performance panel"),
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
            pass.set_viewport(
                if orders {
                    (size.0 as f32 - WIDTH as f32 * scale) * 0.5
                } else {
                    margin
                },
                if orders {
                    (size.1 as f32 * 0.78 - HEIGHT as f32 * scale).max(0.)
                } else {
                    margin
                },
                WIDTH as f32 * scale,
                HEIGHT as f32 * scale,
                0.0,
                1.0,
            );
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.binding, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit(Some(encoder.finish()));
    }
}

fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'0' => [14, 17, 19, 21, 25, 17, 14],
        b'1' => [4, 12, 4, 4, 4, 4, 14],
        b'2' => [14, 17, 1, 6, 8, 16, 31],
        b'3' => [30, 1, 1, 14, 1, 1, 30],
        b'4' => [2, 6, 10, 18, 31, 2, 2],
        b'5' => [31, 16, 16, 30, 1, 17, 14],
        b'6' => [6, 8, 16, 30, 17, 17, 14],
        b'7' => [31, 1, 2, 4, 8, 8, 8],
        b'8' => [14, 17, 17, 14, 17, 17, 14],
        b'9' => [14, 17, 17, 15, 1, 2, 12],
        b'A' => [14, 17, 17, 31, 17, 17, 17],
        b'C' => [14, 17, 16, 16, 16, 17, 14],
        b'D' => [30, 17, 17, 17, 17, 17, 30],
        b'E' => [31, 16, 16, 30, 16, 16, 31],
        b'F' => [31, 16, 16, 30, 16, 16, 16],
        b'G' => [14, 17, 16, 23, 17, 17, 14],
        b'I' => [14, 4, 4, 4, 4, 4, 14],
        b'K' => [17, 18, 20, 24, 20, 18, 17],
        b'L' => [16, 16, 16, 16, 16, 16, 31],
        b'M' => [17, 27, 21, 21, 17, 17, 17],
        b'N' => [17, 25, 25, 21, 19, 19, 17],
        b'O' => [14, 17, 17, 17, 17, 17, 14],
        b'P' => [30, 17, 17, 30, 16, 16, 16],
        b'R' => [30, 17, 17, 30, 20, 18, 17],
        b'S' => [14, 17, 16, 14, 1, 17, 14],
        b'U' => [17, 17, 17, 17, 17, 17, 14],
        b'W' => [17, 17, 17, 21, 21, 27, 17],
        b'V' => [17, 17, 17, 17, 17, 10, 4],
        b'T' => [31, 4, 4, 4, 4, 4, 4],
        b'>' => [0, 16, 8, 4, 8, 16, 0],
        b'X' => [17, 17, 10, 4, 10, 17, 17],
        b'.' => [0, 0, 0, 0, 0, 6, 6],
        _ => [0; 7],
    }
}
