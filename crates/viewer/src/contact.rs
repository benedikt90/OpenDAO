//! Screen-space contact occlusion, inferred from visible depth geometry.
use crate::gpu::Gpu;
use glam::Mat4;
const SHADER: &str = r#"
struct Params {
    inv: mat4x4<f32>,
    size: vec4<f32>,
}
@group(0) @binding(0) var depth: DEPTH_TYPE;
@group(0) @binding(1) var<uniform> p: Params;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let v = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(v[i], 0.0, 1.0);
}

fn world(px: vec2<i32>, d: f32) -> vec3<f32> {
    let uv = (vec2<f32>(px) + vec2<f32>(0.5)) / p.size.xy;
    let h = p.inv * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    return h.xyz / h.w;
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let px = vec2<i32>(pos.xy);
    let d = textureLoad(depth, px, 0);
    let center = world(px, d);
    var dx = dpdx(center);
    var dy = dpdy(center);
    if (d >= 0.99999) { return vec4<f32>(0.0); }
    // Derivatives across a silhouette alternate with the 2x2 quad alignment.
    // Choose the neighbour on the same surface for each axis instead.
    if (p.size.z > 0.5) {
        let edge = vec2<i32>(p.size.xy)-1;
        let x = vec2<i32>(1,0);
        let y = vec2<i32>(0,1);
        let l = textureLoad(depth,max(px-x,vec2<i32>(0)),0);
        let r = textureLoad(depth,min(px+x,edge),0);
        let u = textureLoad(depth,max(px-y,vec2<i32>(0)),0);
        let b = textureLoad(depth,min(px+y,edge),0);
        let left = abs(l-d) < abs(r-d);
        let up = abs(u-d) < abs(b-d);
        dx = select(1.0,-1.0,left)*(world(select(px+x,px-x,left),select(r,l,left))-center);
        dy = select(1.0,-1.0,up)*(world(select(px+y,px-y,up),select(b,u,up))-center);
    }
    var n = normalize(cross(dx, dy));
    let near = world(px, 0.0);
    if (dot(n, near - center) < 0.0) { n = -n; }
    // Measure the projected footprint at constant depth. A depth jump at a
    // hair or leaf edge is not a change in pixel size.
    let pixel = length(world(px + vec2<i32>(1, 0), d) - center);
    let radius = clamp(0.25 / max(pixel, 0.0001), 2.0, 32.0);
    let span = radius * pixel;
    // The screen-space cap can reduce the sampled disc to millimetres in
    // close-ups. Limit its depth extent too, so distant foreground detail
    // cannot stamp moving silhouettes on the surface behind it.
    let reach = clamp(span / 0.25, 0.02, 1.0);
    let dirs = array<vec2<f32>, 8>(
        vec2<f32>(1.0, 0.0), vec2<f32>(0.707, 0.707),
        vec2<f32>(0.0, 1.0), vec2<f32>(-0.707, 0.707),
        vec2<f32>(-1.0, 0.0), vec2<f32>(-0.707, -0.707),
        vec2<f32>(0.0, -1.0), vec2<f32>(0.707, -0.707));
    if (p.size.z > 0.5) {
        // Integrate visibility in four view-aligned slices. Project the normal
        // onto each slice and bound its visible arc by both depth horizons.
        let eye = normalize(near-center);
        let peak_weight=smoothstep(0.02,0.14,span);
        var visible = 0.0;
        var projected = 0.0;
        for (var i=0; i<4; i++) {
            let dir=dirs[i];
            let axis=normalize(dx*dir.x+dy*dir.y);
            let side=normalize(axis-eye*dot(eye,axis));
            let pn=vec2<f32>(dot(eye,n),dot(side,n));
            let norm=length(pn);
            let angle=atan2(pn.y,max(pn.x,1e-5));
            var arc=0.0;
            for (var half=0;half<2;half++) {
                let sign_x=select(-1.0,1.0,half==1);
                var horizon=-1.0;
                // An isolated high sample (a strand of hair, a leaf or a fence)
                // must not cast a solid copy of its silhouette at each tap.
                var runner_up=-1.0;
                for (var j=1;j<=3;j++) {
                    let r=max(1.0,radius*f32(j*j)/9.0);
                    let q=px+vec2<i32>(round(sign_x*r*dir));
                    if (any(q<vec2<i32>(0)) || any(q>=vec2<i32>(p.size.xy))) {continue;}
                    let sd=textureLoad(depth,q,0);
                    if (sd>=0.99999) {continue;}
                    let delta=world(q,sd)-center;
                    let dist=length(delta);
                    let cosine=dot(delta,eye)/max(dist,1e-5);
                    let tap=mix(cosine-0.04,-1.0,smoothstep(0.05*reach,0.38*reach,dist));
                    runner_up=max(runner_up,min(horizon,tap));
                    horizon=max(horizon,tap);
                }
                // Limit the influence of a lone peak when the whole kernel
                // spans just a few centimetres, as on a face in close-up.
                let support=max(runner_up, -sign_x*sin(angle));
                horizon=mix(min(horizon,support+0.06),horizon,peak_weight);
                let h=angle+clamp(sign_x*acos(clamp(horizon,-1.0,1.0))-angle,-1.5707963,1.5707963);
                arc+=0.25*(cos(angle)+2.0*h*sin(angle)-cos(2.0*h-angle));
            }
            visible+=norm*arc;
            projected+=norm*(cos(angle)+angle*sin(angle));
        }
        let obscured=1.0-visible/max(projected,1e-5);
        return vec4<f32>(0.0,0.0,0.0,clamp(obscured*0.63,0.0,0.42));
    }
    var occ = 0.0;
    for (var i = 0; i < 8; i++) {
        {
            let scale = select(0.5, 1.0, (i & 1) == 1);
            let q = clamp(px + vec2<i32>(round(dirs[i] * radius * scale)),
                vec2<i32>(0), vec2<i32>(p.size.xy) - vec2<i32>(1));
            let sd = textureLoad(depth, q, 0);
            if (sd < 0.99999) {
                let v = world(q, sd) - center;
                let dist = length(v);
                occ += smoothstep(0.015, 0.09, dot(n, v)) * (1.0 - smoothstep(0.12*reach, 0.35*reach, dist));
            }
        }
    }
    return vec4<f32>(0.0, 0.0, 0.0, clamp(occ * 0.11, 0.0, 0.45));
}
"#;
pub struct Contact {
    pipelines: [wgpu::RenderPipeline; 2],
    layouts: [wgpu::BindGroupLayout; 2],
    uniform: wgpu::Buffer,
    timing: Option<crate::gpu::GpuTiming>,
}
impl Contact {
    pub fn new(gpu: &Gpu, format: wgpu::TextureFormat) -> Self {
        let device = &gpu.device;
        let make = |multi: bool| {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("contact occlusion"),
                source: wgpu::ShaderSource::Wgsl(
                    SHADER
                        .replace(
                            "DEPTH_TYPE",
                            if multi {
                                "texture_depth_multisampled_2d"
                            } else {
                                "texture_depth_2d"
                            },
                        )
                        .into(),
                ),
            });
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("contact occlusion"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Depth,
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: multi,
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
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("contact occlusion"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("contact occlusion"),
                layout: Some(&pl),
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
                        write_mask: wgpu::ColorWrites::COLOR,
                    })],
                }),
                multiview: None,
                cache: None,
            });
            (pipeline, layout)
        };
        let (a, la) = make(false);
        let (b, lb) = make(true);
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("contact occlusion"),
            size: 80,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipelines: [a, b],
            layouts: [la, lb],
            uniform,
            timing: crate::gpu::gpu_timing_wanted()
                .then(|| crate::gpu::GpuTiming::new(gpu))
                .flatten(),
        }
    }
    pub fn apply(
        &self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        view_proj: Mat4,
        size: (u32, u32),
        multi: bool,
    ) {
        let mut data = [0.0f32; 20];
        // Remove the eye translation before conversion back to f32. Subtracting two
        // reconstructed world positions in the shader loses precision in large areas.
        let inv = view_proj.as_dmat4().inverse();
        let origin = if inv.z_axis.w.abs() > 1e-12 {
            inv.z_axis.truncate() / inv.z_axis.w
        } else {
            glam::DVec3::ZERO
        };
        let mut columns = inv.to_cols_array_2d();
        for column in &mut columns {
            for i in 0..3 {
                column[i] -= origin[i] * column[3];
            }
        }
        let relative = glam::DMat4::from_cols_array_2d(&columns).as_mat4();
        data[..16].copy_from_slice(&relative.to_cols_array());
        data[16] = size.0 as f32;
        data[17] = size.1 as f32;
        data[18] = f32::from(crate::features::GTAO.on());
        gpu.queue
            .write_buffer(&self.uniform, 0, bytemuck::cast_slice(&data));
        let i = usize::from(multi);
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("contact occlusion"),
            layout: &self.layouts[i],
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(depth),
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
                label: Some("contact occlusion"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("contact occlusion"),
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
                timestamp_writes: self.timing.as_ref().map(crate::gpu::GpuTiming::main),
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipelines[i]);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit(Some(encoder.finish()));
        if let Some((ms, _, _, _)) = self
            .timing
            .as_ref()
            .and_then(|timing| timing.read(gpu, false))
        {
            crate::profile::add(
                "gpu contact",
                std::time::Duration::from_secs_f64(ms / 1000.0),
            );
        }
    }
}
