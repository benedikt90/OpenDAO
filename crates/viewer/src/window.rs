//! Interactive window with a fly camera, using the same renderer as the offscreen path.
//!
//! Controls: W/A/S/D move, Q/E go down and up, hold Shift to move faster, left-drag looks
//! around, the mouse wheel moves forward and back, and Escape quits.
//!
//! What a frame shows is decided by a [`Host`]: it sees the time, the CPU scene, the camera
//! (which it may move) and a [`Live`] handle to update poses and transforms on the GPU. A host
//! is also driven offscreen, with the same calls, by whoever renders the frames.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use glam::{Mat4, Vec3};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorIcon, CustomCursor, Window, WindowId};

use crate::camera::{Camera, MAX_PITCH, UP};
use crate::gpu::{self, Gpu, GpuScene, Renderer};
use crate::particles::Layers;
use crate::profile;
use crate::scene::Texture;
use crate::scene::{Animation, Scene};

/// Radians per pixel of drag.
const LOOK_SENSITIVITY: f32 = 0.005;

/// Time since the previous frame, and since the first one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameTime {
    pub dt: f32,
    pub elapsed: f32,
}

/// The uploaded scene, for a [`Host`] to update before a frame is drawn.
pub struct Live<'a> {
    pub gpu: &'a Gpu,
    pub renderer: &'a Renderer,
    pub scene: &'a GpuScene,
}

impl Live<'_> {
    /// Replace the scene palette (see [`Renderer::set_palette`]).
    pub fn set_palette(&self, palette: &[Mat4]) -> Result<()> {
        self.renderer.set_palette(self.gpu, self.scene, palette)
    }

    /// Put a remote material on draw `index`, or take it off (see [`Renderer::set_remote_material`]).
    pub fn set_remote_material(&self, index: usize, remote: Option<crate::gpu::RemoteMaterial>) {
        self.renderer
            .set_remote_material(self.gpu, self.scene, index, remote);
    }

    /// Tag draw `index` with the object it belongs to (see [`Renderer::set_light_tag`]).
    pub fn set_light_tag(&self, index: usize, tag: u32) {
        self.renderer
            .set_light_tag(self.gpu, self.scene, index, tag);
    }

    /// Move draw `index` to `transform` (see [`Renderer::set_transform`]).
    pub fn set_transform(&self, index: usize, transform: Mat4) {
        self.renderer
            .set_transform(self.gpu, self.scene, index, transform);
    }

    /// Replace palette matrices from `first` on, leaving the rest (see [`Renderer::write_palette`]).
    pub fn write_palette(&self, first: usize, matrices: &[[f32; 16]]) -> Result<()> {
        self.renderer
            .write_palette(self.gpu, self.scene, first, matrices)
    }

    /// Hide or show draw `index` (see [`Renderer::set_hidden`]).
    pub fn set_hidden(&self, index: usize, hidden: bool) {
        self.renderer.set_hidden(self.scene, index, hidden);
    }

    /// Replace the particles and the effects' point lights drawn from the next frame on (see
    /// [`Renderer::set_layers`]).
    pub fn set_layers(&self, layers: Layers) {
        self.renderer.set_layers(layers);
    }

    /// Upload a texture for particles, returning its index (see [`Renderer::effect_texture`]).
    pub fn effect_texture(&self, texture: &Texture) -> usize {
        self.renderer.effect_texture(self.gpu, texture)
    }
}

/// What a frame contains. Called once per frame, before the frame is drawn.
pub trait Host {
    /// Advance the host by one frame. The camera is the fly camera (or the offscreen camera),
    /// and the host may move it.
    fn update(&mut self, time: FrameTime, scene: &Scene, camera: &mut Camera, live: &Live<'_>);

    /// Draw over the finished scene, before the frame is presented. `target` is the frame's
    /// colour view, in `format`, `size` pixels. Nothing by default.
    fn overlay(
        &mut self,
        _gpu: &Gpu,
        _target: &wgpu::TextureView,
        _format: wgpu::TextureFormat,
        _size: (u32, u32),
    ) {
    }

    /// See a window event before the window does. Return true to consume it, so Escape or a
    /// click does not reach the window. False by default.
    fn on_event(&mut self, _event: &WindowEvent) -> bool {
        false
    }

    /// True when the window should close, checked between frames. False by default.
    fn done(&self) -> bool {
        false
    }

    /// A new scene to show from this frame on, taken once after each update. The window uploads
    /// it and draws it in the same frame. None by default.
    fn take_scene(&mut self) -> Option<Scene> {
        None
    }

    /// Called right after the scene [`Host::take_scene`] gave has been uploaded (`live` is the new scene), before
    /// the frame is drawn: the host puts what it set in the old scene (transforms, poses, hidden draws) into the
    /// new one, so the new scene's first picture is not its built state. Nothing by default.
    fn scene_replaced(&mut self, _scene: &Scene, _camera: &mut Camera, _live: &Live<'_>) {}

    /// The cursor images the window can show, built once when it opens. [`Host::cursor`] picks one by index, and an
    /// image that is None (not in the install) keeps its index with no cursor.
    fn cursor_images(&self) -> Vec<Option<CursorImage>> {
        Vec::new()
    }

    /// The cursor to show over the window, set each frame: an index of [`Host::cursor_images`]. None for the default
    /// arrow, and for an index whose image did not build.
    fn cursor(&self) -> Option<usize> {
        None
    }

    /// The size of the view in pixels, when the window opens and each time it is resized.
    fn set_size(&mut self, _size: (u32, u32)) {}
}

/// Poses one skinned animation, looped from the start of the run.
pub struct AnimationHost {
    pub animation: Animation,
}

impl Host for AnimationHost {
    fn update(&mut self, time: FrameTime, _scene: &Scene, _camera: &mut Camera, live: &Live<'_>) {
        if let Err(e) = live.set_palette(&self.animation.palette(time.elapsed)) {
            eprintln!("error: {e:#}");
        }
    }
}

/// A cursor image for [`Host::cursor_images`]: RGBA pixels, their size, and the hotspot the pointer is at.
pub struct CursorImage {
    pub rgba: Vec<u8>,
    pub size: (u16, u16),
    pub hotspot: (u16, u16),
}

/// Everything that exists once the window and surface do.
struct Running {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    gpu: Gpu,
    renderer: Renderer,
    scene: GpuScene,
    depth: wgpu::TextureView,
    /// The cursors of [`Host::cursor_images`], None where the image did not build, and the one shown.
    cursors: Vec<Option<CustomCursor>>,
    cursor_shown: Option<usize>,
}

struct App {
    instance: wgpu::Instance,
    /// The CPU scene. It is uploaded when the window opens, and read by the host each frame.
    scene: Scene,
    host: Box<dyn Host>,
    started: Instant,
    title: String,
    camera: Camera,
    /// Movement speed in world units per second.
    speed: f32,
    keys: HashSet<KeyCode>,
    dragging: bool,
    last_cursor: Option<PhysicalPosition<f64>>,
    last_frame: Instant,
    running: Option<Running>,
    error: Option<anyhow::Error>,
}

/// Open a window showing `scene`, starting from `camera`, and run until it is closed. An
/// `animation` poses the skinned meshes of `scene` each frame.
pub fn run(
    scene: Scene,
    camera: Camera,
    title: String,
    animation: Option<Animation>,
) -> Result<()> {
    match animation {
        Some(animation) => run_host(scene, camera, title, Box::new(AnimationHost { animation })),
        None => run_host(scene, camera, title, Box::new(Still)),
    }
}

/// A host that changes nothing.
struct Still;

impl Host for Still {
    fn update(&mut self, _: FrameTime, _: &Scene, _: &mut Camera, _: &Live<'_>) {}
}

/// Open a window showing `scene` and run `host` each frame until the window is closed.
pub fn run_host(scene: Scene, camera: Camera, title: String, host: Box<dyn Host>) -> Result<()> {
    let event_loop = EventLoop::new().context("creating the event loop")?;
    let radius = scene.bounds.radius().max(0.01);
    let mut app = App {
        instance: wgpu::Instance::new(&wgpu::InstanceDescriptor::from_env_or_default()),
        scene,
        host,
        started: Instant::now(),
        title,
        camera,
        speed: radius * 0.5,
        keys: HashSet::new(),
        dragging: false,
        last_cursor: None,
        last_frame: Instant::now(),
        running: None,
        error: None,
    };
    event_loop
        .run_app(&mut app)
        .context("running the event loop")?;
    match app.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn depth_view(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("window depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

impl App {
    fn start(&mut self, event_loop: &ActiveEventLoop) -> Result<Running> {
        let attributes = Window::default_attributes()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(1024.0, 768.0));
        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .context("creating the window")?,
        );
        let surface = self
            .instance
            .create_surface(window.clone())
            .context("creating a surface")?;
        let gpu = Gpu::new(&self.instance, Some(&surface))?;

        // A non-sRGB format, so the output matches the offscreen PNGs.
        let caps = surface.get_capabilities(&gpu.adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .or_else(|| caps.formats.first().copied())
            .ok_or_else(|| anyhow!("the surface has no formats"))?;
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        surface.configure(&gpu.device, &config);

        let renderer = Renderer::new_msaa(&gpu, format, gpu::MAIN_SAMPLES);
        let scene = renderer.upload(&gpu, &self.scene);
        let depth = depth_view(&gpu.device, config.width, config.height);
        let cursors = self
            .host
            .cursor_images()
            .into_iter()
            .map(|image| {
                let image = image?;
                let (w, h) = image.size;
                let (x, y) = image.hotspot;
                CustomCursor::from_rgba(image.rgba, w, h, x, y)
                    .ok()
                    .map(|source| event_loop.create_custom_cursor(source))
            })
            .collect();
        Ok(Running {
            window,
            surface,
            config,
            gpu,
            renderer,
            scene,
            depth,
            cursors,
            cursor_shown: None,
        })
    }

    /// Move the camera for the keys held, then update the host and draw one frame.
    fn frame(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;

        // Walk on the horizontal plane, in the direction the camera faces.
        let (sy, cy) = self.camera.yaw.sin_cos();
        let flat_forward = Vec3::new(cy, sy, 0.0);
        let right = flat_forward.cross(UP);
        let mut direction = Vec3::ZERO;
        let held = |code| self.keys.contains(&code);
        if held(KeyCode::KeyW) {
            direction += flat_forward;
        }
        if held(KeyCode::KeyS) {
            direction -= flat_forward;
        }
        if held(KeyCode::KeyD) {
            direction += right;
        }
        if held(KeyCode::KeyA) {
            direction -= right;
        }
        if held(KeyCode::KeyE) {
            direction += UP;
        }
        if held(KeyCode::KeyQ) {
            direction -= UP;
        }
        let boost = if held(KeyCode::ShiftLeft) || held(KeyCode::ShiftRight) {
            3.0
        } else {
            1.0
        };
        if direction != Vec3::ZERO {
            self.camera.eye += direction.normalize() * self.speed * boost * dt;
        }

        let Some(running) = self.running.as_mut() else {
            return;
        };
        let time = FrameTime {
            dt,
            elapsed: self.started.elapsed().as_secs_f32(),
        };
        let live = Live {
            gpu: &running.gpu,
            renderer: &running.renderer,
            scene: &running.scene,
        };
        profile::time("host update", || {
            self.host.update(time, &self.scene, &mut self.camera, &live);
        });
        if let Some(scene) = self.host.take_scene() {
            self.scene = scene;
            running.scene = profile::time("area upload", || {
                running.renderer.upload(&running.gpu, &self.scene)
            });
            let live = Live {
                gpu: &running.gpu,
                renderer: &running.renderer,
                scene: &running.scene,
            };
            self.host
                .scene_replaced(&self.scene, &mut self.camera, &live);
        }
        let wanted = self.host.cursor();
        if wanted != running.cursor_shown {
            running.cursor_shown = wanted;
            let custom = wanted
                .and_then(|i| running.cursors.get(i))
                .and_then(Option::clone);
            match custom {
                Some(custom) => running.window.set_cursor(custom),
                None => running.window.set_cursor(CursorIcon::Default),
            }
        }

        let aspect = running.config.width as f32 / running.config.height as f32;
        let view_proj = self.camera.view_proj(aspect);
        let frame = match profile::time("acquire", || running.surface.get_current_texture()) {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                running
                    .surface
                    .configure(&running.gpu.device, &running.config);
                return;
            }
            Err(_) => return,
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        profile::time("world draw", || {
            running.renderer.draw(
                &running.gpu,
                &running.scene,
                &view,
                &running.depth,
                view_proj,
                (running.config.width, running.config.height),
            )
        });
        let size = (running.config.width, running.config.height);
        profile::time("host overlay", || {
            self.host
                .overlay(&running.gpu, &view, running.config.format, size)
        });
        profile::time("present", || frame.present());
    }

    /// The frame's stats (see `profile::frame_end`): stderr with `ORIGINS_FRAME_LOG`, and the
    /// window's title while F3 shows them.
    fn frame_stats(&self, begun: Instant) {
        let Some(summary) = profile::frame_end(begun) else {
            return;
        };
        let phases = profile::take_report(summary.frames);
        if profile::logging() {
            eprintln!("{}", summary.log(&phases));
        }
        if let Some(running) = self.running.as_ref().filter(|_| profile::shown()) {
            running.window.set_title(&summary.title());
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        let Some(running) = self.running.as_mut() else {
            return;
        };
        running.config.width = width.max(1);
        running.config.height = height.max(1);
        running
            .surface
            .configure(&running.gpu.device, &running.config);
        running.depth = depth_view(
            &running.gpu.device,
            running.config.width,
            running.config.height,
        );
        self.host
            .set_size((running.config.width, running.config.height));
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.running.is_some() || self.error.is_some() {
            return;
        }
        match self.start(event_loop) {
            Ok(running) => {
                self.host
                    .set_size((running.config.width, running.config.height));
                self.running = Some(running);
            }
            Err(e) => {
                self.error = Some(e);
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if self.host.on_event(&event) {
            return;
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => self.resize(size.width, size.height),
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    if event.state == ElementState::Pressed {
                        if code == KeyCode::Escape {
                            event_loop.exit();
                        }
                        // F3 shows the frame rate and the frame times in the title
                        if code == KeyCode::F3 && !event.repeat {
                            profile::toggle_shown();
                            if let Some(running) = self.running.as_ref() {
                                running.window.set_title(&self.title);
                            }
                        }
                        self.keys.insert(code);
                    } else {
                        self.keys.remove(&code);
                    }
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                self.dragging = state == ElementState::Pressed;
                self.last_cursor = None;
            }
            WindowEvent::CursorMoved { position, .. } => {
                if self.dragging {
                    if let Some(last) = self.last_cursor {
                        let dx = (position.x - last.x) as f32;
                        let dy = (position.y - last.y) as f32;
                        self.camera.yaw -= dx * LOOK_SENSITIVITY;
                        self.camera.pitch = (self.camera.pitch - dy * LOOK_SENSITIVITY)
                            .clamp(-MAX_PITCH, MAX_PITCH);
                    }
                }
                self.last_cursor = Some(position);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
                };
                self.camera.eye += self.camera.forward() * steps * self.speed * 0.5;
            }
            WindowEvent::RedrawRequested => {
                let begun = profile::frame_begin();
                self.frame();
                self.frame_stats(begun);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.host.done() {
            event_loop.exit();
            return;
        }
        if let Some(running) = &self.running {
            running.window.request_redraw();
        }
    }
}
