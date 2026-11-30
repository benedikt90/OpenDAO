//! Bink movies in the app. A movie is decoded with `media::bink`, its audio plays on the mixer's
//! Video bus, and each frame is drawn as a letterboxed quad over the scene.
//!
//! Timing: the picture follows the audio. The mixer pulls the movie's audio through a stream that
//! counts the frames it has read, so the video clock is the audio the device has been given. With
//! no audio device, or before the first read, the clock is the time the movie has been running.
//!
//! Skip: Escape or a click ends the current movie, and the next one of a [`Playlist`] starts.
//! Movies mute the music, effects, voice and ambience buses while they play, as the C++ does.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use aurora::filetype;
use aurora::resman::ResMan;
use glam::Vec3;
use media::bink::BinkDecoder;
use media::mixer::{Commands, PcmStream, PlayParams, Source, VoiceId};
use viewer::camera::Camera;
use viewer::gpu::{self, Gpu};
use viewer::scene::Scene;
use viewer::window::{self, FrameTime, Host, Live};
use winit::event::{ElementState, WindowEvent};
use winit::keyboard::{KeyCode, PhysicalKey};

use crate::audio::{category, AppAudio, BusGains, SourceKind};

/// The intro the C++ plays before the main menu. The exe's own list is the settings default table in `FUN_005e7dd0`:
/// entry 0 `dragon_age_ea_logo.bik` (push 0xb01564 at 0x5ec254), entry 1 `dragon_age_main.bik` (0xb0126c at 0x5ec273),
/// entries 2 and up empty (0xadef14), so the order is the logo, then the title movie. Its two other logos (`spike_logo_720`,
/// `edge_logo_withaudio`) are not in the install, and the C++ skips those too.
pub const INTRO: [&str; 2] = ["dragon_age_ea_logo", "dragon_age_main"];

/// Decoded pictures held ahead of the one on screen.
const MAX_AHEAD: usize = 12;
/// Seconds of audio decoded ahead of the mixer.
const AUDIO_AHEAD_SECS: f64 = 0.5;
/// Frames the stream hands the mixer per read. The mixer holds at most one read, so this bounds
/// how far the clock runs ahead of what is heard.
const READ_FRAMES: usize = 1024;

/// Audio shared between the decoder (the game thread) and the mixer's reads (the audio thread).
#[derive(Default)]
struct Shared {
    /// Interleaved samples the mixer has not read yet.
    feed: Mutex<VecDeque<i16>>,
    /// Set when the decoder has no more audio.
    ended: std::sync::atomic::AtomicBool,
    /// Frames the mixer has read, silence included.
    read_frames: AtomicU64,
}

/// The mixer's view of a movie's audio. A read never blocks: when the decoder holds the feed, or
/// has not decoded far enough, the read is silence, so the clock keeps running.
struct FeedStream {
    shared: Arc<Shared>,
    rate: u32,
    channels: u16,
}

impl PcmStream for FeedStream {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn read(&mut self, out: &mut [i16]) -> usize {
        let ch = usize::from(self.channels.max(1));
        let want = out.len().min(READ_FRAMES * ch) / ch * ch;
        let mut written = 0;
        if let Ok(mut feed) = self.shared.feed.try_lock() {
            let n = want.min(feed.len()) / ch * ch;
            for (o, s) in out[..n].iter_mut().zip(feed.drain(..n)) {
                *o = s;
            }
            written = n;
            if n == 0 && self.shared.ended.load(Ordering::Acquire) {
                return 0;
            }
        }
        out[written..want].fill(0);
        self.shared
            .read_frames
            .fetch_add((want / ch) as u64, Ordering::Relaxed);
        want
    }
}

/// The audio a player has started on the mixer.
struct AudioLink {
    shared: Arc<Shared>,
    rate: u32,
    channels: u16,
    commands: Commands,
    voice: VoiceId,
}

/// A decoded picture, as RGBA, at its presentation time in seconds.
struct Picture {
    time: f64,
    rgba: Vec<u8>,
}

/// One movie, playing. Call [`VideoPlayer::update`] once a frame, then draw it.
pub struct VideoPlayer {
    decoder: BinkDecoder,
    width: u32,
    height: u32,
    fps: f64,
    /// Decoding has reached the end of the movie.
    decoded_end: bool,
    /// Decoded pictures not yet on screen, in order.
    ahead: VecDeque<Picture>,
    /// The picture on screen, and whether the GPU has not seen it yet.
    shown: Option<Picture>,
    dirty: bool,
    /// When the last decoded picture ends.
    end_secs: f64,
    /// Seconds since the movie started, by the frames the caller advanced it.
    wall: f64,
    audio: Option<AudioLink>,
    surface: Option<VideoSurface>,
}

/// The time covered by a movie on an authored cutscene timeline.
pub(crate) fn duration(rm: &ResMan, name: &str) -> Option<f32> {
    let ty = filetype::from_extension("bik")?;
    let decoder = BinkDecoder::open(rm.get(name, ty).ok()?).ok()?;
    let info = decoder.info();
    let seconds = (f64::from(info.frame_count) / info.fps()) as f32;
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

impl VideoPlayer {
    /// Open movie `name` from the game data. Its audio plays through `audio` when given.
    pub fn open(rm: &ResMan, name: &str, audio: Option<Commands>) -> Result<VideoPlayer> {
        let ty = filetype::from_extension("bik").context("no Bink file type")?;
        let data = rm
            .get(name, ty)
            .with_context(|| format!("movie {name:?}"))?;
        let decoder = BinkDecoder::open(data).with_context(|| format!("movie {name:?}"))?;
        let info = decoder.info().clone();
        let audio = match (audio, info.audio_tracks.first()) {
            (Some(commands), Some(track)) => {
                let shared = Arc::new(Shared::default());
                let channels = u16::from(track.channels.max(1));
                let stream = FeedStream {
                    shared: shared.clone(),
                    rate: track.sample_rate,
                    channels,
                };
                let voice = commands.play(
                    Source::Stream(Box::new(stream)),
                    PlayParams {
                        bus: category(SourceKind::Video),
                        ..Default::default()
                    },
                );
                Some(AudioLink {
                    shared,
                    rate: track.sample_rate.max(1),
                    channels,
                    commands,
                    voice,
                })
            }
            _ => None,
        };
        Ok(VideoPlayer {
            width: info.width,
            height: info.height,
            fps: info.fps(),
            decoder,
            decoded_end: false,
            ahead: VecDeque::new(),
            shown: None,
            dirty: false,
            end_secs: 0.0,
            wall: 0.0,
            audio,
            surface: None,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn fps(&self) -> f64 {
        self.fps
    }

    /// Presentation time of the picture on screen, in seconds.
    pub fn shown_time(&self) -> Option<f64> {
        self.shown.as_ref().map(|p| p.time)
    }

    /// Advance by `dt` seconds: decode ahead, and put on screen the picture due by now.
    pub fn update(&mut self, dt: f32) {
        self.wall += f64::from(dt);
        self.decode_ahead();
        let now = self.now();
        while self.ahead.front().is_some_and(|p| p.time <= now) {
            self.shown = self.ahead.pop_front();
            self.dirty = true;
        }
    }

    /// True once the movie has played out: its last picture is due, and its audio is drained.
    pub fn finished(&self) -> bool {
        // Without the audio clock moving (no device, or it stalled) the wall clock decides.
        let audio_done = self.audio_ahead_secs() <= 0.0 || self.wall >= self.end_secs + 1.0;
        self.decoded_end && self.ahead.is_empty() && self.now() >= self.end_secs && audio_done
    }

    fn now(&self) -> f64 {
        match &self.audio {
            Some(link) => {
                let read = link.shared.read_frames.load(Ordering::Relaxed);
                if read == 0 {
                    self.wall
                } else {
                    let heard = read.saturating_sub((READ_FRAMES / 2) as u64);
                    heard as f64 / f64::from(link.rate)
                }
            }
            None => self.wall,
        }
    }

    /// Audio decoded but not yet read by the mixer, in seconds.
    fn audio_ahead_secs(&self) -> f64 {
        match &self.audio {
            Some(link) => {
                let queued = link.shared.feed.lock().map(|f| f.len()).unwrap_or(0);
                queued as f64 / (f64::from(link.channels) * f64::from(link.rate))
            }
            None => 0.0,
        }
    }

    fn decode_ahead(&mut self) {
        while !self.decoded_end
            && self.ahead.len() < MAX_AHEAD
            && self.audio_ahead_secs() < AUDIO_AHEAD_SECS
        {
            let frame = match self.decoder.next_frame() {
                Ok(Some(frame)) => frame,
                Ok(None) => {
                    self.finish_decoding();
                    break;
                }
                Err(e) => {
                    eprintln!("video: {e:#}");
                    self.finish_decoding();
                    break;
                }
            };
            let time = frame.pts.as_secs_f64();
            if self.audio.is_some() {
                let index = frame.index as usize;
                let pcm = self.decoder.audio_for_frame(index).unwrap_or_else(|e| {
                    eprintln!("video: audio of frame {index}: {e:#}");
                    Vec::new()
                });
                if let Some(link) = &self.audio {
                    if let Ok(mut feed) = link.shared.feed.lock() {
                        feed.extend(pcm);
                    }
                }
            }
            self.end_secs = time + 1.0 / self.fps;
            self.ahead.push_back(Picture {
                time,
                rgba: frame.to_rgba(),
            });
        }
    }

    fn finish_decoding(&mut self) {
        self.decoded_end = true;
        if let Some(link) = &self.audio {
            link.shared.ended.store(true, Ordering::Release);
        }
    }

    /// Draw the picture on screen into `target` (`size` pixels), letterboxed on black.
    fn draw(
        &mut self,
        gpu: &Gpu,
        renderer: &VideoRenderer,
        target: &wgpu::TextureView,
        size: (u32, u32),
    ) {
        let (width, height) = (self.width, self.height);
        let Some(picture) = self.shown.as_ref() else {
            return;
        };
        if self.dirty {
            let surface = self
                .surface
                .get_or_insert_with(|| renderer.surface(gpu, width, height));
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &surface.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &picture.rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * width),
                    rows_per_image: Some(height),
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
            self.dirty = false;
        }
        if let Some(surface) = &self.surface {
            renderer.draw(gpu, surface, (width, height), target, size);
        }
    }

    fn stop_audio(&mut self) {
        if let Some(link) = self.audio.take() {
            link.commands.stop(link.voice);
        }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.stop_audio();
    }
}

/// The last picture of a stopped movie, held while the next scene is prepared.
pub(crate) struct FrozenPicture {
    player: VideoPlayer,
    renderer: Option<VideoRenderer>,
}

impl FrozenPicture {
    pub(crate) fn draw(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) {
        let renderer = self
            .renderer
            .get_or_insert_with(|| VideoRenderer::new(gpu, format));
        self.player.draw(gpu, renderer, target, size);
    }
}

/// `--skip-videos`: the playlists made from now on log their movies instead of playing them. Set once at
/// start, so a cutscene's movie (track 42) skips like the intro does.
static SKIP_BY_DEFAULT: AtomicBool = AtomicBool::new(false);

/// Set whether the playlists made from now on skip their movies (see `--skip-videos`).
pub fn skip_by_default(skip: bool) {
    SKIP_BY_DEFAULT.store(skip, Ordering::Relaxed);
}

/// Movies played one after another. Drawn over the scene while one plays.
pub struct Playlist {
    rm: Arc<ResMan>,
    queue: VecDeque<String>,
    current: Option<VideoPlayer>,
    audio: Option<Commands>,
    renderer: Option<VideoRenderer>,
    /// Log each movie instead of playing it (`--skip-videos`).
    skip: bool,
}

impl Playlist {
    /// A playlist of `names`. Movies play through `audio` when given.
    pub fn new(rm: Arc<ResMan>, names: &[&str], audio: Option<Commands>) -> Playlist {
        Playlist {
            rm,
            queue: names.iter().map(|n| n.to_string()).collect(),
            current: None,
            audio,
            renderer: None,
            skip: SKIP_BY_DEFAULT.load(Ordering::Relaxed),
        }
    }

    /// With `skip`, the movies are logged as skipped and never decoded or shown.
    pub fn skipping(mut self, skip: bool) -> Playlist {
        self.skip = skip;
        self
    }

    /// True while a movie plays, or one is queued.
    pub fn is_active(&self) -> bool {
        self.current.is_some() || !self.queue.is_empty()
    }

    /// Advance by `dt` seconds. A movie that has played out gives way to the next one, and a
    /// movie that cannot be opened is reported and skipped.
    pub fn update(&mut self, dt: f32) {
        self.advance(dt);
    }

    /// Advance, retaining the outgoing picture if no other movie replaces it.
    pub(crate) fn update_retaining_picture(&mut self, dt: f32) -> Option<FrozenPicture> {
        let player = self.advance(dt)?;
        self.freeze(player)
    }

    /// Stop playback immediately and retain its last picture for the handoff.
    pub(crate) fn stop_with_picture(&mut self) -> Option<FrozenPicture> {
        let player = self.current.take()?;
        self.freeze(player)
    }

    fn freeze(&mut self, mut player: VideoPlayer) -> Option<FrozenPicture> {
        player.shown.as_ref()?;
        player.stop_audio();
        Some(FrozenPicture {
            player,
            renderer: self.renderer.take(),
        })
    }

    fn advance(&mut self, dt: f32) -> Option<VideoPlayer> {
        if let Some(player) = self.current.as_mut() {
            player.update(dt);
            if !player.finished() {
                return None;
            }
        }
        let previous = self.current.take();
        while let Some(name) = self.queue.pop_front() {
            if self.skip {
                println!("video skipped: {name}");
                continue;
            }
            match VideoPlayer::open(&self.rm, &name, self.audio.clone()) {
                Ok(mut player) => {
                    println!("video playing: {name}");
                    player.update(0.0);
                    self.current = Some(player);
                    return None;
                }
                Err(e) => eprintln!("video: {e:#}"),
            }
        }
        previous
    }

    pub(crate) fn has_picture(&self) -> bool {
        self.current.as_ref().is_some_and(|player| player.shown.is_some())
    }

    /// Draw the current movie into `target`, which is `size` pixels in `format`.
    pub fn draw(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) {
        let Some(player) = self.current.as_mut() else {
            return;
        };
        let renderer = self
            .renderer
            .get_or_insert_with(|| VideoRenderer::new(gpu, format));
        player.draw(gpu, renderer, target, size);
    }

    /// Escape or a click ends the current movie. True when the event was used that way.
    pub fn handle_event(&mut self, event: &WindowEvent) -> bool {
        if self.is_active() && skip_requested(event) {
            self.current = None;
            return true;
        }
        false
    }
}

/// Escape pressed, or a mouse button pressed.
fn skip_requested(event: &WindowEvent) -> bool {
    match event {
        WindowEvent::KeyboardInput { event, .. } => {
            event.state == ElementState::Pressed
                && event.physical_key == PhysicalKey::Code(KeyCode::Escape)
        }
        WindowEvent::MouseInput { state, .. } => *state == ElementState::Pressed,
        _ => false,
    }
}

/// The NDC rectangle `[left, bottom, right, top]` that shows a picture of `picture` pixels at its
/// own aspect ratio, centred in a target of `target` pixels.
pub fn fit_rect(picture: (u32, u32), target: (u32, u32)) -> [f32; 4] {
    let (pw, ph) = (picture.0.max(1) as f32, picture.1.max(1) as f32);
    let (tw, th) = (target.0.max(1) as f32, target.1.max(1) as f32);
    let scale = (tw / pw).min(th / ph);
    let (w, h) = (pw * scale / tw, ph * scale / th);
    [-w, -h, w, h]
}

const SHADER: &str = "
struct Rect { rect: vec4<f32> };
@group(0) @binding(0) var<uniform> r: Rect;
@group(0) @binding(1) var frame: texture_2d<f32>;
@group(0) @binding(2) var frame_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VsOut {
    // Two triangles covering the rectangle. The picture's top row is at the top of the screen.
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let c = corners[i];
    var out: VsOut;
    let x = mix(r.rect.x, r.rect.z, c.x);
    let y = mix(r.rect.y, r.rect.w, c.y);
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(c.x, 1.0 - c.y);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(frame, frame_sampler, in.uv);
}
";

/// The pipeline that draws a movie picture, and the uniform that places it.
pub struct VideoRenderer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    rect: wgpu::Buffer,
}

/// A texture a picture is uploaded to, and the bind group that samples it.
struct VideoSurface {
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
}

impl VideoRenderer {
    /// The pipeline for colour target `format`.
    pub fn new(gpu: &Gpu, format: wgpu::TextureFormat) -> VideoRenderer {
        let device = &gpu.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("video"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video"),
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
                entry_point: Some("fs_main"),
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
            label: Some("video"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let rect = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video rect"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        VideoRenderer {
            pipeline,
            layout,
            sampler,
            rect,
        }
    }

    fn surface(&self, gpu: &Gpu, width: u32, height: u32) -> VideoSurface {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("video picture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.rect.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        VideoSurface { texture, bind }
    }

    fn draw(
        &self,
        gpu: &Gpu,
        surface: &VideoSurface,
        picture: (u32, u32),
        target: &wgpu::TextureView,
        size: (u32, u32),
    ) {
        let mut bytes = [0u8; 16];
        for (i, v) in fit_rect(picture, size).iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        gpu.queue.write_buffer(&self.rect, 0, &bytes);

        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("video"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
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
            pass.set_bind_group(0, &surface.bind, &[]);
            pass.draw(0..6, 0..1);
        }
        gpu.queue.submit(Some(encoder.finish()));
    }
}

/// The window of `origins-engine --video`: plays one movie, then closes.
struct VideoHost {
    playlist: Playlist,
}

impl Host for VideoHost {
    fn update(&mut self, time: FrameTime, _scene: &Scene, _camera: &mut Camera, _live: &Live<'_>) {
        self.playlist.update(time.dt);
    }

    fn overlay(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) {
        self.playlist.draw(gpu, target, format, size);
    }

    fn on_event(&mut self, event: &WindowEvent) -> bool {
        self.playlist.handle_event(event)
    }

    fn done(&self) -> bool {
        !self.playlist.is_active()
    }
}

/// Play movie `name` in a window, with sound through the default output.
pub fn play_window(
    rm: Arc<ResMan>,
    names: Arc<Vec<(String, u16)>>,
    gains: BusGains,
    name: &str,
) -> Result<()> {
    // Open once here, so a movie that does not exist is an error and not an empty window.
    VideoPlayer::open(&rm, name, None)?;
    let audio = AppAudio::open(rm.clone(), names, gains);
    let playlist = Playlist::new(rm, &[name], audio.output_commands());
    let camera = Camera {
        eye: Vec3::ZERO,
        yaw: 0.0,
        pitch: 0.0,
        roll: 0.0,
        near: 0.1,
        far: 1000.0,
        projection: viewer::camera::Projection::Perspective,
        fov_y: viewer::camera::FOV_Y,
    };
    window::run_host(
        Scene::new(Vec::new(), Vec::new()),
        camera,
        format!("OpenDAO: {name}"),
        Box::new(VideoHost { playlist }),
    )
}

/// Decode `frames` frames of movie `name` at its own rate, with no sound and no window, and
/// write the last picture to `out` as a PNG.
pub fn capture(rm: &ResMan, name: &str, frames: u32, out: &Path) -> Result<()> {
    let mut player = VideoPlayer::open(rm, name, None)?;
    let (width, height) = player.size();
    let dt = (1.0 / player.fps()) as f32;
    for _ in 0..frames {
        player.update(dt);
    }
    let time = player.shown_time().context("no picture was decoded")?;

    let gpu = gpu::headless()?;
    let renderer = VideoRenderer::new(&gpu, gpu::OFFSCREEN_FORMAT);
    let target = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("video capture"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: gpu::OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    player.draw(&gpu, &renderer, &view, (width, height));
    let pixels = read_back(&gpu, &target, width, height)?;
    let image = image::RgbaImage::from_raw(width, height, pixels).context("building the image")?;
    image
        .save(out)
        .with_context(|| format!("writing {}", out.display()))?;
    println!(
        "wrote {} (movie {name}, picture at {time:.3}s, {width}x{height}, {frames} frames)",
        out.display()
    );
    Ok(())
}

/// Copy a texture to the CPU as tightly packed RGBA8.
fn read_back(gpu: &Gpu, texture: &wgpu::Texture, width: u32, height: u32) -> Result<Vec<u8>> {
    let unpadded = 4 * width;
    let padded =
        unpadded.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("video readback"),
        size: u64::from(padded) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("video readback"),
        });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit(Some(encoder.finish()));

    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    gpu.device
        .poll(wgpu::PollType::wait())
        .context("waiting for the GPU")?;
    rx.recv()
        .context("readback channel closed")?
        .context("mapping the readback buffer")?;
    let mapped = slice.get_mapped_range();
    let mut pixels = Vec::with_capacity((unpadded * height) as usize);
    for row in mapped.chunks_exact(padded as usize).take(height as usize) {
        pixels.extend_from_slice(&row[..unpadded as usize]);
    }
    drop(mapped);
    buffer.unmap();
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(channels: u16) -> (FeedStream, Arc<Shared>) {
        let shared = Arc::new(Shared::default());
        let stream = FeedStream {
            shared: shared.clone(),
            rate: 22050,
            channels,
        };
        (stream, shared)
    }

    #[test]
    fn feed_reads_in_order_and_pads_underruns_with_silence() {
        let (mut s, shared) = stream(2);
        shared.feed.lock().unwrap().extend([1, 2, 3, 4]);
        let mut out = [9i16; 8];
        let n = s.read(&mut out);
        assert_eq!(
            n, 8,
            "an underrun reads as silence, so the clock keeps going"
        );
        assert_eq!(out, [1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(shared.read_frames.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn feed_ends_only_when_the_decoder_has_ended() {
        let (mut s, shared) = stream(1);
        let mut out = [0i16; 4];
        assert_eq!(s.read(&mut out), 4, "not ended: silence, not the end");
        shared.feed.lock().unwrap().extend([5, 6]);
        shared.ended.store(true, Ordering::Release);
        assert_eq!(s.read(&mut out), 4);
        assert_eq!(&out[..2], &[5, 6]);
        assert_eq!(s.read(&mut out), 0, "ended and drained");
    }

    #[test]
    fn the_intro_plays_the_exes_two_movies_in_its_order() {
        assert_eq!(INTRO, ["dragon_age_ea_logo", "dragon_age_main"]);
    }

    #[test]
    fn feed_reads_at_most_one_block_ahead() {
        let (mut s, shared) = stream(2);
        shared
            .feed
            .lock()
            .unwrap()
            .extend(std::iter::repeat_n(7, 3 * READ_FRAMES * 2));
        let mut out = vec![0i16; 8 * READ_FRAMES * 2];
        assert_eq!(s.read(&mut out), READ_FRAMES * 2);
    }

    #[test]
    fn picture_fits_the_target_and_keeps_its_aspect() {
        // 4:3 picture in a 16:9 window: pillarboxed, full height, centred. The picture is 3/4 of
        // the width, so its right edge is at 0.75 in NDC's half-width units.
        let [l, b, r, t] = fit_rect((640, 480), (1920, 1080));
        assert!((t - 1.0).abs() < 1e-6 && (b + 1.0).abs() < 1e-6);
        assert!((r - 0.75).abs() < 1e-6, "right edge {r}");
        assert!((l + r).abs() < 1e-6, "centred");
        // The same shape fills the target exactly.
        assert_eq!(fit_rect((16, 9), (1600, 900)), [-1.0, -1.0, 1.0, 1.0]);
    }
}

#[cfg(test)]
mod real_data {
    //! Needs a Dragon Age: Origins install in `DAO_PATH`. Run with `cargo test -- --ignored`.
    use super::*;

    #[test]
    #[ignore]
    fn captures_movie_frames_from_the_install() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set; skipping");
            return;
        };
        let (rm, _) =
            aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).expect("index game data");
        for (name, frames) in [("dragon_age_ea_logo", 30), ("dragon_age_main", 60)] {
            let out = std::env::temp_dir().join(format!("origins_engine_movie_{name}.png"));
            capture(&rm, name, frames, &out).expect("capture a frame");
            let image = image::open(&out).expect("read the PNG back").to_rgba8();
            let lit = image
                .pixels()
                .filter(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 30)
                .count();
            eprintln!(
                "{name}: {} of {} pixels lit",
                lit,
                image.width() * image.height()
            );
            assert!(lit > 0, "{name} has a picture");
        }
    }
}
