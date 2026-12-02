//! GPU object picking: an object-id pass that says which object is under a pixel.
//!
//! The scene is drawn once more into an `R32Uint` target, with the same depth test as the picture.
//! Each draw writes its object id (see `Renderer::set_pick_id`), so the id that lands on a pixel is
//! that of the nearest object there, and 0 where a draw has no id. Only the pixel under the cursor
//! is copied back, and only the draws whose bounds meet that pixel's column and row of the view are
//! drawn (see [`pixel_map`]), into that pixel alone.
//!
//! A pick is read back without waiting: [`Picker::submit`] starts it, and [`Picker::poll`] returns
//! its id on a later frame, once the GPU has finished it. [`Picker::pick`] waits, for a click that
//! needs the answer now.

use std::sync::mpsc;

use anyhow::{bail, Context, Result};
use glam::{Mat4, Vec4};

use crate::camera::Frustum;
use crate::gpu::{self, Gpu, GpuScene, Renderer};

/// Format of the id target.
const ID_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Uint;
/// Bytes per row of a buffer copy from a texture must be a multiple of this.
const COPY_ALIGN: u32 = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;

/// The id target and its depth buffer, sized for one view.
struct Targets {
    size: (u32, u32),
    id: wgpu::Texture,
    depth: wgpu::TextureView,
}

/// What a pick draws: a view of `size` pixels drawn with `view_proj`, and the pixel `at` of it.
#[derive(Clone, Copy)]
struct Shot {
    view_proj: Mat4,
    size: (u32, u32),
    at: (u32, u32),
    /// Whether the draws are narrowed to the pixel (see [`pixel_map`]). Off draws the whole view.
    narrow: bool,
}

impl Shot {
    /// Whether the pixel is in the view.
    fn inside(&self) -> bool {
        self.at.0 < self.size.0 && self.at.1 < self.size.1
    }
}

/// A pick whose pixel is being read back (see [`Picker::submit`]).
struct Pending {
    /// Receives the outcome of the buffer mapping, which runs once the GPU has finished the pick.
    mapped: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    /// Set by [`Picker::forget`]: the id is not returned when the pick lands.
    forgotten: bool,
}

/// Draws object ids and reads one pixel of them back.
pub struct Picker {
    pipeline: wgpu::RenderPipeline,
    skinned_pipeline: wgpu::RenderPipeline,
    targets: Option<Targets>,
    readback: wgpu::Buffer,
    /// The pick in flight, if any. The readback buffer holds one pixel, so there is at most one.
    pending: Option<Pending>,
}

impl Picker {
    /// A picker for scenes drawn by `renderer`.
    pub fn new(gpu: &Gpu, renderer: &Renderer) -> Picker {
        let device = &gpu.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("viewer pick"),
            source: wgpu::ShaderSource::Wgsl(gpu::SHADER.into()),
        });
        let static_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pick"),
            bind_group_layouts: &[&renderer.camera_layout, &renderer.object_layout],
            push_constant_ranges: &[],
        });
        let skinned_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pick skinned"),
            bind_group_layouts: &[
                &renderer.camera_layout,
                &renderer.object_layout,
                &renderer.palette_layout,
            ],
            push_constant_ranges: &[],
        });
        let vertex = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<crate::scene::Vertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &gpu::VERTEX_ATTRIBUTES,
        };
        let influence = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<crate::scene::Influence>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &gpu::SKIN_ATTRIBUTES,
        };
        let pipeline = gpu::make_pipeline(
            device,
            &shader,
            gpu::Pipeline {
                label: "pick",
                layout: &static_layout,
                vertex: "vs_main",
                fragment: "fs_pick",
                format: ID_FORMAT,
                samples: 1,
            },
            std::slice::from_ref(&vertex),
        );
        let skinned_pipeline = gpu::make_pipeline(
            device,
            &shader,
            gpu::Pipeline {
                label: "pick skinned",
                layout: &skinned_layout,
                vertex: "vs_skinned",
                fragment: "fs_pick",
                format: ID_FORMAT,
                samples: 1,
            },
            &[vertex, influence],
        );

        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pick readback"),
            size: u64::from(COPY_ALIGN),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Picker {
            pipeline,
            skinned_pipeline,
            targets: None,
            readback,
            pending: None,
        }
    }

    /// Start the pick of the object under pixel `at` of a view of `size` pixels, drawn with
    /// `view_proj`, and return without waiting: [`Picker::poll`] returns the id once the GPU has
    /// finished. Returns false, and starts nothing, while a pick is in flight or `at` is outside
    /// the view (which has no object).
    pub fn submit(
        &mut self,
        gpu: &Gpu,
        renderer: &Renderer,
        scene: &GpuScene,
        view_proj: Mat4,
        size: (u32, u32),
        at: (u32, u32),
    ) -> Result<bool> {
        let shot = Shot {
            view_proj,
            size,
            at,
            narrow: true,
        };
        if self.pending.is_some() || !shot.inside() {
            return Ok(false);
        }
        self.start(gpu, renderer, scene, shot)?;
        Ok(true)
    }

    /// The id of the pick in flight, once the GPU has finished it. Never waits: None while the
    /// pick is in flight, when there is none, and for one that was forgotten.
    pub fn poll(&mut self, gpu: &Gpu) -> Result<Option<u32>> {
        self.land(gpu, false)
    }

    /// Drop the pick in flight, if any: [`Picker::poll`] returns nothing for it. It still lands,
    /// which frees the readback for the next pick.
    pub fn forget(&mut self) {
        if let Some(pending) = self.pending.as_mut() {
            pending.forgotten = true;
        }
    }

    /// The object id under pixel `at` of a view of `size` pixels, drawn with `view_proj`. 0 if no
    /// object is there, or the pixel is outside the view. Waits for the GPU; a pick in flight lands
    /// first and its id is dropped.
    pub fn pick(
        &mut self,
        gpu: &Gpu,
        renderer: &Renderer,
        scene: &GpuScene,
        view_proj: Mat4,
        size: (u32, u32),
        at: (u32, u32),
    ) -> Result<u32> {
        self.pick_shot(
            gpu,
            renderer,
            scene,
            Shot {
                view_proj,
                size,
                at,
                narrow: true,
            },
        )
    }

    /// [`Picker::pick`] for a [`Shot`], which may draw the whole view (the tests compare the two).
    fn pick_shot(
        &mut self,
        gpu: &Gpu,
        renderer: &Renderer,
        scene: &GpuScene,
        shot: Shot,
    ) -> Result<u32> {
        if !shot.inside() {
            return Ok(0);
        }
        self.land(gpu, true)?;
        self.start(gpu, renderer, scene, shot)?;
        self.land(gpu, true)?.context("the pick landed")
    }

    /// Draw the pick and start reading its pixel back. There must be no pick in flight: the
    /// readback buffer is only free once the pick before it has landed.
    fn start(
        &mut self,
        gpu: &Gpu,
        renderer: &Renderer,
        scene: &GpuScene,
        shot: Shot,
    ) -> Result<()> {
        self.ensure_targets(gpu, shot.size);
        scene.update_terrain_lod(&shot.view_proj);
        renderer.write_camera(gpu, scene, shot.view_proj);
        let targets = self.targets.as_ref().context("the id target exists")?;
        let id_view = targets
            .id
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pick"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pick"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &id_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &targets.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, &renderer.camera_group, &[]);
            pass.set_bind_group(2, &scene.palette_group, &[]);
            // Narrowed, only the draws the pixel's column and row meet are drawn, and only the
            // pixel is rasterized. The draws are culled with the same frustum test as the picture.
            let frustum = if shot.narrow {
                pass.set_scissor_rect(shot.at.0, shot.at.1, 1, 1);
                Frustum::new(pixel_map(shot.size, shot.at) * shot.view_proj)
            } else {
                Frustum::new(shot.view_proj)
            };
            let posed = scene.posed.borrow();
            for draw in &scene.draws {
                if !draw.drawn(&frustum, &posed) {
                    continue;
                }
                match &draw.influences {
                    None => pass.set_pipeline(&self.pipeline),
                    Some(influences) => {
                        pass.set_pipeline(&self.skinned_pipeline);
                        pass.set_vertex_buffer(1, influences.slice(..));
                    }
                }
                pass.set_bind_group(1, Some(&*draw.group), &[draw.uniform_offset]);
                pass.set_vertex_buffer(0, draw.vertices.slice(..));
                pass.set_index_buffer(draw.indices.slice(..), wgpu::IndexFormat::Uint16);
                pass.draw_indexed(0..draw.index_count, 0, 0..1);
            }
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &targets.id,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: shot.at.0,
                    y: shot.at.1,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(COPY_ALIGN),
                    rows_per_image: Some(1),
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        gpu.queue.submit(Some(encoder.finish()));

        let (tx, rx) = mpsc::channel();
        self.readback
            .slice(..4)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        self.pending = Some(Pending {
            mapped: rx,
            forgotten: false,
        });
        Ok(())
    }

    /// The id of the pick in flight, once it has landed: its pixel is read and the buffer
    /// unmapped. With `block`, waits for the GPU; without, looks once. None while the pick is in
    /// flight, when there is none, and for a pick that was forgotten.
    fn land(&mut self, gpu: &Gpu, block: bool) -> Result<Option<u32>> {
        let Some(pending) = self.pending.take() else {
            return Ok(None);
        };
        let outcome = if block {
            gpu.device
                .poll(wgpu::PollType::wait())
                .context("waiting for the GPU")?;
            pending.mapped.recv().context("readback channel closed")?
        } else {
            gpu.device
                .poll(wgpu::PollType::Poll)
                .context("polling the GPU")?;
            match pending.mapped.try_recv() {
                Ok(outcome) => outcome,
                Err(mpsc::TryRecvError::Empty) => {
                    self.pending = Some(pending);
                    return Ok(None);
                }
                Err(mpsc::TryRecvError::Disconnected) => bail!("readback channel closed"),
            }
        };
        outcome.context("mapping the pick readback")?;
        let id = {
            let slice = self.readback.slice(..4);
            let mapped = slice.get_mapped_range();
            u32::from_le_bytes([mapped[0], mapped[1], mapped[2], mapped[3]])
        };
        self.readback.unmap();
        Ok((!pending.forgotten).then_some(id))
    }

    /// Make the id and depth targets match `size`, creating them if the view changed.
    fn ensure_targets(&mut self, gpu: &Gpu, size: (u32, u32)) {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let extent = wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: 1,
        };
        let id = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pick ids"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: ID_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let depth = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pick depth"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: gpu::DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        self.targets = Some(Targets {
            size,
            id,
            depth: depth.create_view(&wgpu::TextureViewDescriptor::default()),
        });
    }
}

/// The clip-space map that keeps only pixel `at` of a view of `size` pixels: the pixel's column
/// and row span all of clip space, so the frustum of `pixel_map(..) * view_proj` is the pixel's
/// column and row, and a draw is kept exactly when its bounds may reach that pixel's ray. Scaling
/// x and y by the view's size, and shifting them by the pixel's centre, leaves depth as it was.
fn pixel_map(size: (u32, u32), at: (u32, u32)) -> Mat4 {
    let (w, h) = (size.0 as f32, size.1 as f32);
    // The pixel's centre in normalised device coordinates (y up, as the window's rows run down).
    let cx = 2.0 * (at.0 as f32 + 0.5) / w - 1.0;
    let cy = 1.0 - 2.0 * (at.1 as f32 + 0.5) / h;
    Mat4::from_cols(
        Vec4::new(w, 0.0, 0.0, 0.0),
        Vec4::new(0.0, h, 0.0, 0.0),
        Vec4::new(0.0, 0.0, 1.0, 0.0),
        Vec4::new(-w * cx, -h * cy, 0.0, 1.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Camera;
    use crate::gpu::{headless, OFFSCREEN_FORMAT};
    use crate::scene::{Draw, Scene, Surface, Texture, Vertex, WaterParams, WHITE_TEXTURE};
    use glam::Vec3;
    use std::time::Duration;

    const SIZE: (u32, u32) = (64, 64);

    /// The same fallback layout as the loader: magenta, then white.
    fn fallback_textures() -> Vec<Texture> {
        let texel = |name: &str, rgba: [u8; 4]| Texture {
            name: name.into(),
            width: 1,
            height: 1,
            rgba: rgba.to_vec(),
            compressed: None,
        };
        vec![
            texel("missing", [255, 0, 255, 255]),
            texel("white", [255, 255, 255, 255]),
        ]
    }

    /// A square in the plane x = `x`, from `y0` to `y1` and `z0` to `z1`, facing the camera at -X
    /// (which looks along +X, screen right is -Y and screen up is +Z).
    fn square(x: f32, (y0, y1): (f32, f32), (z0, z1): (f32, f32)) -> Draw {
        let p = |y: f32, z: f32| Vertex {
            position: [x, y, z],
            tangent: [0.0; 4],
            ..Vertex::default()
        };
        Draw {
            transform: Mat4::IDENTITY,
            vertices: vec![p(y0, z0), p(y1, z0), p(y1, z1), p(y0, z1)],
            // Counter-clockwise on the screen, so front-facing.
            indices: vec![0, 2, 1, 0, 3, 2],
            diffuse: WHITE_TEXTURE,
            lightmap: None,
            lit: false,
            material: "test".into(),
            influences: None,
            cutout: false,
            fade: false,
            keep_near: false,
            plant_wind: [0.0; 4],
            terrain: false,
            terrain_blend: None,
            surface: Surface::Opaque,
            water: WaterParams::default(),
            eye: [0.0; 4],
            falloff: crate::scene::DEFAULT_FALLOFF,
            reflection: crate::scene::DEFAULT_REFLECTION,
            cast_shadow: true,
            receive_shadow: true,
            normal: None,
            specular: None,
            relief: None,
            emissive: None,
        }
    }

    /// Three squares: a wide one at the back, a small one in front of its middle, and one to the
    /// side that overlaps the wide one's edge. Their ids are 1, 2 and 3 (see [`uploaded`]).
    fn three_objects() -> Scene {
        Scene::new(
            fallback_textures(),
            vec![
                square(0.5, (-0.9, 0.9), (-0.9, 0.9)),
                square(-0.5, (-0.25, 0.25), (-0.25, 0.25)),
                square(0.0, (0.3, 0.6), (-0.2, 0.2)),
            ],
        )
    }

    /// The scene uploaded, each draw with its object id (1 for the first, and so on).
    fn uploaded(gpu: &Gpu, renderer: &Renderer) -> GpuScene {
        let gpu_scene = renderer.upload(gpu, &three_objects());
        for index in 0..3 {
            renderer.set_pick_id(gpu, &gpu_scene, index, index as u32 + 1);
        }
        gpu_scene
    }

    #[test]
    fn the_pixel_map_keeps_exactly_the_pixel() {
        let (w, h) = (64.0f32, 48.0f32);
        let map = pixel_map((64, 48), (10, 7));
        let clip = |x: f32, y: f32| map * Vec4::new(x, y, 0.5, 1.0);
        // The pixel's edges, in normalised device coordinates (y up).
        let left = 2.0 * 10.0 / w - 1.0;
        let right = 2.0 * 11.0 / w - 1.0;
        let top = 1.0 - 2.0 * 7.0 / h;
        let bottom = 1.0 - 2.0 * 8.0 / h;
        let centre = clip(0.5 * (left + right), 0.5 * (top + bottom));
        assert!(centre.x.abs() < 1e-4 && centre.y.abs() < 1e-4, "{centre:?}");
        let (a, b) = (clip(left, top), clip(right, bottom));
        assert!(
            (a.x + 1.0).abs() < 1e-4 && (a.y - 1.0).abs() < 1e-4,
            "{a:?}"
        );
        assert!(
            (b.x - 1.0).abs() < 1e-4 && (b.y + 1.0).abs() < 1e-4,
            "{b:?}"
        );
        // The next pixel to the right is outside the narrowed frustum.
        assert!(clip(right + 1.0 / w, 0.5 * (top + bottom)).x > 1.0);
    }

    #[test]
    fn the_narrowed_pick_is_the_whole_view_pick() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let scene = uploaded(&gpu, &renderer);
        let view_proj = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0).view_proj(1.0);
        let mut picker = Picker::new(&gpu, &renderer);
        let mut ids = Vec::new();
        for at in [(32, 32), (20, 32), (44, 20), (32, 46), (4, 4), (60, 60)] {
            let shot = |narrow| Shot {
                view_proj,
                size: SIZE,
                at,
                narrow,
            };
            let whole = picker
                .pick_shot(&gpu, &renderer, &scene, shot(false))
                .expect("whole pick");
            let narrow = picker
                .pick_shot(&gpu, &renderer, &scene, shot(true))
                .expect("narrowed pick");
            assert_eq!(narrow, whole, "pixel {at:?}");
            ids.push(narrow);
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(
            ids,
            [0, 1, 2, 3],
            "the points should reach all three objects and the sky"
        );
    }

    #[test]
    fn a_submitted_pick_lands_with_the_blocking_id() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let scene = uploaded(&gpu, &renderer);
        let view_proj = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0).view_proj(1.0);
        let at = (32, 32);
        let mut picker = Picker::new(&gpu, &renderer);
        let submit = |picker: &mut Picker| {
            picker
                .submit(&gpu, &renderer, &scene, view_proj, SIZE, at)
                .expect("submit")
        };
        assert!(submit(&mut picker));
        assert!(
            !submit(&mut picker),
            "a pick is refused while one is in flight"
        );
        let mut landed = None;
        for _ in 0..5000 {
            if let Some(id) = picker.poll(&gpu).expect("poll") {
                landed = Some(id);
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let blocking = picker
            .pick(&gpu, &renderer, &scene, view_proj, SIZE, at)
            .expect("pick");
        assert_eq!(landed, Some(blocking));
        assert_ne!(blocking, 0, "the centre pixel is on an object");
        // Outside the view there is no object, and nothing is started.
        let outside = picker
            .submit(&gpu, &renderer, &scene, view_proj, SIZE, (64, 0))
            .expect("submit");
        assert!(!outside);
    }

    #[test]
    fn a_forgotten_pick_returns_no_id_and_frees_the_readback() {
        let Ok(gpu) = headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
        let scene = uploaded(&gpu, &renderer);
        let view_proj = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 3.0, 1.0).view_proj(1.0);
        let at = (32, 32);
        let mut picker = Picker::new(&gpu, &renderer);
        assert!(picker
            .submit(&gpu, &renderer, &scene, view_proj, SIZE, at)
            .expect("submit"));
        picker.forget();
        let mut resubmitted = false;
        for _ in 0..5000 {
            assert_eq!(picker.poll(&gpu).expect("poll"), None, "a forgotten id");
            if picker
                .submit(&gpu, &renderer, &scene, view_proj, SIZE, at)
                .expect("submit")
            {
                resubmitted = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            resubmitted,
            "the forgotten pick landed and freed the readback"
        );
        picker
            .pick(&gpu, &renderer, &scene, view_proj, SIZE, at)
            .expect("the last pick is landed by a blocking pick");
    }
}
