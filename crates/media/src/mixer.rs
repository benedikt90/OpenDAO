//! Software mixer: voices with preloaded or streamed PCM, resampled, panned and mixed per bus.
//!
//! The mixing core is [`Mixer::render`], a plain function of the voice and bus state that can
//! be driven offline (tests, WAV dumps) or from the audio callback of
//! [`AudioDevice`](crate::sound::AudioDevice). The game thread never touches the mixer
//! directly: it sends [`Command`]s through a [`Commands`] handle, and the audio thread applies
//! them with [`Mixer::drain`] before each block.
//!
//! Gain of a voice is `voice gain * bus gain * master gain`, with 3D attenuation applied to the
//! voice gain when it has an [`Emitter`]. Pan is a linear balance law: at full pan the far
//! channel is silent, at centre both channels play at unity. Pitch and sample-rate conversion
//! share one linear interpolator: a voice advances through its source by
//! `source rate / device rate * pitch` frames per output frame.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use crate::fev::DistanceGain;
use crate::fsb::PcmBuffer;
use crate::reverb::{Reverb, ReverbParams};

/// Upper bound on the playback pitch multiplier.
pub const MAX_PITCH: f32 = 16.0;
/// Frames read from a streaming source per refill.
const STREAM_CHUNK_FRAMES: usize = 4096;
/// Full-scale value of 16-bit PCM.
const I16_SCALE: f32 = 1.0 / 32768.0;

/// Mixer bus. Each bus has its own gain and mute state. The master bus gain applies to all
/// voices on top of their own bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Bus {
    Master = 0,
    Music = 1,
    Sfx = 2,
    Voice = 3,
    Video = 4,
}

impl Bus {
    pub const ALL: [Bus; 5] = [Bus::Master, Bus::Music, Bus::Sfx, Bus::Voice, Bus::Video];

    /// Configuration key of this bus's volume, as read by the C++ SoundManager. The master
    /// volume is `volume`. Area ambience is not a bus: it plays on the SFX bus, as the C++ engine
    /// plays area ambience as sound effects.
    pub fn config_key(self) -> Option<&'static str> {
        match self {
            Bus::Master => Some("volume"),
            Bus::Music => Some("volume_music"),
            Bus::Sfx => Some("volume_sfx"),
            Bus::Voice => Some("volume_voice"),
            Bus::Video => Some("volume_video"),
        }
    }
}

/// Handle of a voice, unique for the lifetime of the command channel that created it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VoiceId(pub u64);

/// The life of a submitted voice, from the command queue through the last mixed frame.
pub struct VoicePlayback {
    pub id: VoiceId,
    lifetime: Arc<()>,
}

impl VoicePlayback {
    /// True while the start is queued or the voice still exists in the mixer.
    pub fn is_playing(&self) -> bool {
        Arc::strong_count(&self.lifetime) > 1
    }
}

/// A source of interleaved 16-bit PCM read sequentially, for long tracks decoded on the fly.
pub trait PcmStream: Send {
    /// Fixed sample rate over the lifetime of the stream.
    fn sample_rate(&self) -> u32;
    /// Fixed channel count over the lifetime of the stream.
    fn channels(&self) -> u16;
    /// Fill the start of `out` with interleaved samples. Returns the number of samples
    /// written, which is 0 at the end of the stream.
    fn read(&mut self, out: &mut [i16]) -> usize;
    /// Go back to the start, for looping. Returns false if the stream cannot seek.
    fn rewind(&mut self) -> bool {
        false
    }
}

/// Where a voice reads its samples from.
pub enum Source {
    /// A decoded buffer, shared with the game thread.
    Buffer(Arc<PcmBuffer>),
    Stream(Box<dyn PcmStream>),
}

/// Playback settings chosen when a voice starts.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayParams {
    pub bus: Bus,
    pub gain: f32,
    /// Authored level of the source. Runtime fades and gain commands scale this level.
    pub source_gain: f32,
    /// Fraction of this source sent into the environmental reverb.
    pub reverb_send: f32,
    /// Static speaker weights for the front left and right outputs.
    pub front_mix: [f32; 2],
    /// -1 is hard left, 0 centre, 1 hard right.
    pub pan: f32,
    pub pitch: f32,
    pub looping: bool,
    /// Loop region in source frames, `start..end`. Only used for buffers when `looping`.
    /// Without it the whole buffer loops. Streams loop by rewinding.
    pub loop_region: Option<(usize, usize)>,
    pub paused: bool,
    pub emitter: Option<Emitter>,
    pub distance_gain: Option<Arc<DistanceGain>>,
}

impl Default for PlayParams {
    fn default() -> Self {
        PlayParams {
            bus: Bus::Sfx,
            gain: 1.0,
            source_gain: 1.0,
            reverb_send: 1.0,
            front_mix: [1.0; 2],
            pan: 0.0,
            pitch: 1.0,
            looping: false,
            loop_region: None,
            paused: false,
            emitter: None,
            distance_gain: None,
        }
    }
}

/// Listener position and orientation for 3D attenuation. Forward and up need not be unit
/// length. Right-handed, with the default `forward = -Z` and `up = +Y` as in OpenAL.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Listener {
    pub position: [f32; 3],
    pub forward: [f32; 3],
    pub up: [f32; 3],
}

impl Default for Listener {
    fn default() -> Self {
        Listener {
            position: [0.0; 3],
            forward: [0.0, 0.0, -1.0],
            up: [0.0, 1.0, 0.0],
        }
    }
}

/// A 3D sound source. Gain falls off linearly from full at `min_distance` to silent at
/// `max_distance`, as with OpenAL's `AL_LINEAR_DISTANCE_CLAMPED` model used by the C++ engine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Emitter {
    pub position: [f32; 3],
    pub min_distance: f32,
    pub max_distance: f32,
    /// A sound object's cone (`ConeInside`, `ConeOutside`, `ConeVolume`); None is omnidirectional.
    pub cone: Option<Cone>,
}

/// A directional emitter, as OpenAL's sound cone: full gain inside `inside_deg` of the axis, `outside_gain` beyond
/// `outside_deg`, a linear blend between. The angles are the full cone angles in degrees (360 is all around).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cone {
    pub axis: [f32; 3],
    pub inside_deg: f32,
    pub outside_deg: f32,
    pub outside_gain: f32,
}

impl Cone {
    /// The gain factor of a listener at direction `to_listener` from the emitter.
    pub fn gain(&self, to_listener: [f32; 3]) -> f32 {
        let dir = normalize(to_listener);
        let axis = normalize(self.axis);
        if dir == [0.0; 3] || axis == [0.0; 3] || self.inside_deg >= 360.0 {
            return 1.0;
        }
        let angle = dot(dir, axis).clamp(-1.0, 1.0).acos().to_degrees();
        let (inside, outside) = (
            self.inside_deg / 2.0,
            self.outside_deg.max(self.inside_deg) / 2.0,
        );
        let floor = self.outside_gain.clamp(0.0, 1.0);
        if angle <= inside {
            1.0
        } else if angle >= outside {
            floor
        } else {
            1.0 + (floor - 1.0) * (angle - inside) / (outside - inside)
        }
    }
}

/// Gain and pan of an emitter as heard by a listener. Pan is in -1..=1.
pub fn spatialize(listener: &Listener, emitter: &Emitter) -> (f32, f32) {
    spatialize_with_distance_gain(listener, emitter, None)
}

fn spatialize_with_distance_gain(
    listener: &Listener,
    emitter: &Emitter,
    curve: Option<&DistanceGain>,
) -> (f32, f32) {
    let d = sub(emitter.position, listener.position);
    let dist = length(d);

    let min = emitter.min_distance.max(0.0);
    let max = emitter.max_distance.max(min);
    let clamped = dist.clamp(min, max);
    let position = if max > min {
        (clamped - min) / (max - min)
    } else if dist <= min {
        0.0
    } else {
        1.0
    };
    let gain = curve.map_or(1.0 - position, |curve| curve.at(position));

    let right = normalize(cross(listener.forward, listener.up));
    let dir = if dist > f32::EPSILON {
        [d[0] / dist, d[1] / dist, d[2] / dist]
    } else {
        [0.0; 3]
    };
    let pan = dot(dir, right).clamp(-1.0, 1.0);
    let cone = emitter.cone.map_or(1.0, |c| c.gain([-d[0], -d[1], -d[2]]));
    ((gain * cone).clamp(0.0, 1.0), pan)
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn length(a: [f32; 3]) -> f32 {
    dot(a, a).sqrt()
}

fn normalize(a: [f32; 3]) -> [f32; 3] {
    let l = length(a);
    if l > f32::EPSILON {
        [a[0] / l, a[1] / l, a[2] / l]
    } else {
        [0.0; 3]
    }
}

/// A change to the mixer, sent from the game thread.
pub enum Command {
    Play {
        id: VoiceId,
        source: Source,
        params: PlayParams,
        lifetime: Option<Arc<()>>,
    },
    Stop(VoiceId),
    Release(VoiceId, u32),
    StopAll,
    Pause(VoiceId, bool),
    SetGain(VoiceId, f32),
    SetPan(VoiceId, f32),
    Path(VoiceId, f32, f32),
    SetPitch(VoiceId, f32),
    SetEmitter(VoiceId, Option<Emitter>),
    SetBusGain(Bus, f32),
    SetBusMuted(Bus, bool),
    SetListener(Listener),
    /// The room reverb the effect and voice buses are sent through; None is off.
    SetReverb(Option<ReverbParams>),
}

/// Game-thread side of the command channel. Clone it freely.
#[derive(Clone)]
pub struct Commands {
    tx: Sender<Command>,
    next_id: Arc<AtomicU64>,
    // Producer-side only. The real-time mixer never locks or queries geometry.
    spatial: Arc<std::sync::Mutex<Vec<(VoiceId, Emitter, std::sync::Weak<()>)>>>,
    track: Arc<std::sync::atomic::AtomicBool>,
}

/// Create a command channel. The receiver goes to [`Mixer::drain`] on the audio thread.
pub fn command_channel() -> (Commands, Receiver<Command>) {
    let (tx, rx) = channel();
    (
        Commands {
            tx,
            next_id: Arc::new(AtomicU64::new(1)),
            spatial: Default::default(),
            track: Default::default(),
        },
        rx,
    )
}

impl Commands {
    /// Start a voice. The returned id is valid even if the audio device is gone; the command
    /// is then silently dropped.
    pub fn play(&self, source: Source, params: PlayParams) -> VoiceId {
        self.submit(source, params, None)
    }

    pub fn play_tracked(&self, source: Source, params: PlayParams) -> VoicePlayback {
        let lifetime = Arc::new(());
        let id = self.submit(source, params, Some(lifetime.clone()));
        VoicePlayback { id, lifetime }
    }

    pub fn track_emitters(&self) {
        self.track.store(true, Ordering::Relaxed);
    }
    pub fn update_paths(&self, mut sample: impl FnMut(Emitter) -> (f32, f32)) {
        let mut sources = self.spatial.lock().unwrap();
        sources.retain(|(_, _, l)| l.strong_count() != 0);
        for &(id, e, _) in sources.iter() {
            let (gain, loss) = sample(e);
            self.send(Command::Path(id, gain.clamp(0., 1.), loss.clamp(0., 1.)));
        }
    }
    fn submit(&self, source: Source, params: PlayParams, lifetime: Option<Arc<()>>) -> VoiceId {
        let id = VoiceId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let mut lifetime = lifetime;
        if self.track.load(Ordering::Relaxed) && matches!(params.bus, Bus::Sfx | Bus::Voice) {
            if let Some(e) = params.emitter {
                let mut entries = self.spatial.lock().unwrap();
                entries.retain(|(_, _, l)| l.strong_count() != 0);
                if entries.len() < 128 {
                    let life = lifetime.get_or_insert_with(|| Arc::new(()));
                    entries.push((id, e, Arc::downgrade(life)));
                }
            }
        }
        self.send(Command::Play {
            id,
            source,
            params,
            lifetime,
        });
        id
    }

    pub fn stop(&self, id: VoiceId) {
        self.send(Command::Stop(id));
    }

    /// Fade a voice out over the specified milliseconds, then remove it.
    pub fn release(&self, id: VoiceId, milliseconds: u32) {
        if milliseconds == 0 {
            self.stop(id);
        } else {
            self.send(Command::Release(id, milliseconds));
        }
    }

    pub fn stop_all(&self) {
        self.send(Command::StopAll);
    }

    pub fn pause(&self, id: VoiceId, paused: bool) {
        self.send(Command::Pause(id, paused));
    }

    pub fn set_gain(&self, id: VoiceId, gain: f32) {
        self.send(Command::SetGain(id, gain));
    }

    pub fn set_pan(&self, id: VoiceId, pan: f32) {
        self.send(Command::SetPan(id, pan));
    }

    pub fn set_pitch(&self, id: VoiceId, pitch: f32) {
        self.send(Command::SetPitch(id, pitch));
    }

    pub fn set_emitter(&self, id: VoiceId, emitter: Option<Emitter>) {
        if self.track.load(Ordering::Relaxed) {
            let mut entries = self.spatial.lock().unwrap();
            if let Some(i) = entries.iter().position(|(v, _, _)| *v == id) {
                if let Some(e) = emitter {
                    entries[i].1 = e;
                } else {
                    entries.swap_remove(i);
                    self.send(Command::Path(id, 1., 0.));
                }
            }
        }
        self.send(Command::SetEmitter(id, emitter));
    }

    pub fn set_bus_gain(&self, bus: Bus, gain: f32) {
        self.send(Command::SetBusGain(bus, gain));
    }

    pub fn set_bus_muted(&self, bus: Bus, muted: bool) {
        self.send(Command::SetBusMuted(bus, muted));
    }

    pub fn set_listener(&self, listener: Listener) {
        self.send(Command::SetListener(listener));
    }

    pub fn set_reverb(&self, params: Option<ReverbParams>) {
        self.send(Command::SetReverb(params));
    }

    fn send(&self, cmd: Command) {
        // A closed receiver means the device was dropped. Nothing is audible then.
        let _ = self.tx.send(cmd);
    }
}

#[derive(Debug, Clone, Copy)]
struct BusState {
    gain: f32,
    muted: bool,
}

impl BusState {
    fn effective(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.gain
        }
    }
}

/// Decoding cursor over a source. Yields stereo frames, which is all the mixer needs.
enum Reader {
    Buffer {
        data: Arc<PcmBuffer>,
        channels: usize,
        /// Interleaved sample indices, bounded by the last complete frame.
        pos: usize,
        end: usize,
        loop_start: Option<usize>,
    },
    Stream {
        stream: Box<dyn PcmStream>,
        channels: usize,
        looping: bool,
        buf: Vec<i16>,
        pos: usize,
        len: usize,
    },
}

impl Reader {
    fn new(source: Source, params: &PlayParams) -> (Reader, u32, usize) {
        match source {
            Source::Buffer(data) => {
                let rate = data.sample_rate;
                let ch = data.channels as usize;
                let frames = data.samples.len().checked_div(ch).unwrap_or(0);
                let (start, end) = match (params.looping, params.loop_region) {
                    (true, Some((start, end))) => (start, end.min(frames)),
                    _ => (0, frames),
                };
                let loop_start = (params.looping && start < end).then(|| start * ch);
                let reader = Reader::Buffer {
                    data,
                    channels: ch,
                    pos: 0,
                    end: end * ch,
                    loop_start,
                };
                (reader, rate, ch)
            }
            Source::Stream(stream) => {
                let rate = stream.sample_rate();
                let ch = stream.channels() as usize;
                let reader = Reader::Stream {
                    stream,
                    channels: ch,
                    looping: params.looping,
                    buf: vec![0; STREAM_CHUNK_FRAMES * ch.max(1)],
                    pos: 0,
                    len: 0,
                };
                (reader, rate, ch)
            }
        }
    }

    /// Next source frame as stereo, or `None` at the end of a non-looping source.
    fn pull(&mut self) -> Option<[f32; 2]> {
        match self {
            Reader::Buffer {
                data,
                channels,
                pos,
                end,
                loop_start,
            } => {
                if *pos >= *end {
                    *pos = (*loop_start)?;
                }
                let base = *pos;
                *pos += *channels;
                Some(stereo(&data.samples[base..*pos]))
            }
            Reader::Stream {
                stream,
                channels,
                looping,
                buf,
                pos,
                len,
            } => {
                let ch = *channels;
                if ch == 0 {
                    return None;
                }
                let mut rewound = false;
                loop {
                    if *pos + ch <= *len {
                        let frame = stereo(&buf[*pos..*pos + ch]);
                        *pos += ch;
                        return Some(frame);
                    }
                    let n = stream.read(buf);
                    let n = n - n % ch;
                    if n > 0 {
                        *len = n;
                        *pos = 0;
                        continue;
                    }
                    // End of stream. Rewind once per pull, so a stream that yields nothing
                    // after a rewind cannot spin forever.
                    if *looping && !rewound && stream.rewind() {
                        rewound = true;
                        *len = 0;
                        *pos = 0;
                        continue;
                    }
                    return None;
                }
            }
        }
    }
}

/// Downmix one interleaved source frame to stereo. Mono is duplicated; more than two channels
/// are averaged to mono.
fn stereo(frame: &[i16]) -> [f32; 2] {
    match frame.len() {
        1 => {
            let m = frame[0] as f32 * I16_SCALE;
            [m, m]
        }
        2 => [frame[0] as f32 * I16_SCALE, frame[1] as f32 * I16_SCALE],
        n => {
            let sum: f32 = frame.iter().map(|&s| s as f32 * I16_SCALE).sum();
            let m = sum / n as f32;
            [m, m]
        }
    }
}

struct Voice {
    path_gain: f32,
    loss: f32,
    filter: f32,
    low: [f32; 2],
    id: VoiceId,
    _lifetime: Option<Arc<()>>,
    reader: Reader,
    /// Source sample rate, in Hz.
    source_rate: u32,
    bus: Bus,
    gain: f32,
    source_gain: f32,
    reverb_send: f32,
    front_mix: [f32; 2],
    pan: f32,
    pitch: f32,
    paused: bool,
    emitter: Option<Emitter>,
    distance_gain: Option<Arc<DistanceGain>>,
    /// Interpolation state: the frame before the read position, the frame after it, and the
    /// fraction of the way from one to the other.
    prev: [f32; 2],
    next: [f32; 2],
    frac: f64,
    primed: bool,
    /// The reader has no more frames. `next` holds the last one, and the voice ends once the
    /// read position moves past it.
    exhausted: bool,
    finished: bool,
    /// Frames remaining and total frames in an explicit release.
    release: Option<(usize, usize)>,
    /// Left and right gains used by the last block, for ramping to the next one.
    applied: Option<[f32; 2]>,
}

impl Voice {
    fn prime(&mut self) {
        if self.primed {
            return;
        }
        self.primed = true;
        match self.reader.pull() {
            Some(first) => {
                self.prev = first;
                self.fetch_next();
            }
            None => self.finished = true,
        }
    }

    fn fetch_next(&mut self) {
        match self.reader.pull() {
            Some(frame) => self.next = frame,
            None => {
                self.exhausted = true;
                self.next = self.prev;
            }
        }
    }

    /// Step through the source by `step` frames, pulling what is needed.
    fn advance(&mut self, step: f64) {
        self.frac += step;
        while self.frac >= 1.0 {
            if self.exhausted {
                self.finished = true;
                return;
            }
            self.frac -= 1.0;
            self.prev = self.next;
            self.fetch_next();
        }
    }

    fn current(&self) -> [f32; 2] {
        let f = self.frac as f32;
        [
            self.prev[0] + (self.next[0] - self.prev[0]) * f,
            self.prev[1] + (self.next[1] - self.prev[1]) * f,
        ]
    }
}

/// The software mixer. Owned by the audio thread, or by an offline driver.
pub struct Mixer {
    sample_rate: u32,
    channels: usize,
    voices: Vec<Voice>,
    buses: [BusState; 5],
    listener: Listener,
    clipped: u64,
    reverb: Reverb,
    /// Reused across callbacks. Only the active block is cleared and mixed.
    reverb_send: Vec<[f32; 2]>,
}

impl Mixer {
    /// A mixer producing `channels` interleaved channels at `sample_rate` Hz.
    pub fn new(sample_rate: u32, channels: u16) -> Mixer {
        Mixer {
            sample_rate: sample_rate.max(1),
            channels: channels.max(1) as usize,
            voices: Vec::new(),
            buses: [BusState {
                gain: 1.0,
                muted: false,
            }; 5],
            listener: Listener::default(),
            clipped: 0,
            reverb: Reverb::new(sample_rate.max(1)),
            reverb_send: Vec::new(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels as u16
    }

    /// Number of voices that have not finished yet, paused ones included.
    pub fn active_voices(&self) -> usize {
        self.voices.len()
    }

    /// The reverb the effect and voice buses are sent through now, None when it is off.
    pub fn reverb(&self) -> Option<ReverbParams> {
        self.reverb.params()
    }

    /// Samples that exceeded full scale before being clamped, since the mixer was created.
    pub fn clipped_samples(&self) -> u64 {
        self.clipped
    }

    /// Apply every command waiting on `rx`. Call this on the audio thread before rendering.
    pub fn drain(&mut self, rx: &Receiver<Command>) {
        while let Ok(cmd) = rx.try_recv() {
            self.apply(cmd);
        }
    }

    /// Apply one command.
    pub fn apply(&mut self, cmd: Command) {
        match cmd {
            Command::Play {
                id,
                source,
                params,
                lifetime,
            } => {
                self.start(id, source, params, lifetime);
            }
            Command::StopAll => {
                self.voices.clear();
                self.reverb.clear_history();
            }
            Command::Stop(id) => self.voices.retain(|v| v.id != id),
            Command::Release(id, milliseconds) => {
                let frames = (self.sample_rate as u64 * milliseconds as u64 / 1000).max(1) as usize;
                self.with_voice(id, |v| {
                    v.release.get_or_insert((frames, frames));
                });
            }
            Command::Pause(id, paused) => self.with_voice(id, |v| v.paused = paused),
            Command::SetGain(id, gain) => self.with_voice(id, |v| v.gain = gain.max(0.0)),
            Command::Path(id, gain, loss) => self.with_voice(id, |v| {
                v.path_gain = gain;
                v.loss = loss;
            }),
            Command::SetPan(id, pan) => self.with_voice(id, |v| v.pan = pan.clamp(-1.0, 1.0)),
            Command::SetPitch(id, pitch) => {
                self.with_voice(id, |v| v.pitch = pitch.clamp(1.0 / MAX_PITCH, MAX_PITCH))
            }
            Command::SetEmitter(id, emitter) => self.with_voice(id, |v| v.emitter = emitter),
            Command::SetBusGain(bus, gain) => {
                self.update_bus(bus, |state| state.gain = gain.max(0.0));
            }
            Command::SetBusMuted(bus, muted) => {
                self.update_bus(bus, |state| state.muted = muted);
            }
            Command::SetListener(listener) => self.listener = listener,
            Command::SetReverb(params) => self.reverb.set(params),
        }
    }

    fn start(
        &mut self,
        id: VoiceId,
        source: Source,
        params: PlayParams,
        lifetime: Option<Arc<()>>,
    ) {
        let (reader, source_rate, source_channels) = Reader::new(source, &params);
        let voice = Voice {
            id,
            _lifetime: lifetime,
            reader,
            source_rate: source_rate.max(1),
            bus: params.bus,
            gain: params.gain.max(0.0),
            path_gain: 1.,
            loss: 0.,
            filter: 0.,
            low: [0.; 2],
            source_gain: params.source_gain.max(0.0),
            reverb_send: params.reverb_send.clamp(0.0, 1.0),
            front_mix: params.front_mix,
            pan: params.pan.clamp(-1.0, 1.0),
            pitch: params.pitch.clamp(1.0 / MAX_PITCH, MAX_PITCH),
            paused: params.paused,
            emitter: params.emitter,
            distance_gain: params.distance_gain,
            prev: [0.0; 2],
            next: [0.0; 2],
            frac: 0.0,
            primed: false,
            exhausted: false,
            finished: source_channels == 0,
            release: None,
            applied: None,
        };
        self.voices.push(voice);
    }

    fn with_voice(&mut self, id: VoiceId, f: impl FnOnce(&mut Voice)) {
        if let Some(v) = self.voices.iter_mut().find(|v| v.id == id) {
            f(v);
        }
    }

    fn reverb_audible(&self) -> bool {
        self.buses[Bus::Master as usize].effective() > 0.0
            && [Bus::Sfx, Bus::Voice]
                .iter()
                .any(|&bus| self.buses[bus as usize].effective() > 0.0)
    }

    fn update_bus(&mut self, bus: Bus, update: impl FnOnce(&mut BusState)) {
        let audible = self.reverb_audible();
        update(&mut self.buses[bus as usize]);
        if audible && !self.reverb_audible() {
            self.reverb.clear_history();
        }
    }

    /// Left and right gain a voice should have now, from its gain, bus, pan and emitter.
    fn target_gains(&self, v: &Voice) -> [f32; 2] {
        let mut gain =
            v.path_gain * v.source_gain * v.gain * self.buses[Bus::Master as usize].effective();
        if v.bus != Bus::Master {
            gain *= self.buses[v.bus as usize].effective();
        }
        let mut pan = v.pan;
        if let Some(e) = &v.emitter {
            let (g, p) =
                spatialize_with_distance_gain(&self.listener, e, v.distance_gain.as_deref());
            gain *= g;
            pan = (pan + p).clamp(-1.0, 1.0);
        }
        [
            v.front_mix[0] * gain * (1.0 - pan).min(1.0),
            v.front_mix[1] * gain * (1.0 + pan).min(1.0),
        ]
    }

    /// Mix the next `out.len() / channels` frames into `out`, replacing its contents.
    ///
    /// Samples are clamped to -1..=1 after mixing. [`Mixer::clipped_samples`] counts how often
    /// that happened.
    pub fn render(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        let ch = self.channels;
        let frames = out.len() / ch;
        if frames == 0 {
            return;
        }

        let device_rate = self.sample_rate as f64;
        // The send of the reverb: what the effect and voice buses play (not the music and the movies)
        let mut send = std::mem::take(&mut self.reverb_send);
        send.clear();
        if self.reverb_audible() && self.reverb.active() {
            send.resize(frames, [0.0; 2]);
        }
        let mut voices = std::mem::take(&mut self.voices);
        for v in voices.iter_mut() {
            if v.paused || v.finished {
                continue;
            }
            v.prime();
            if v.finished {
                continue;
            }

            let full_gain = self.target_gains(v);
            let start = v.applied.unwrap_or(full_gain);
            let (end, mix_frames) = if let Some((remaining, total)) = &mut v.release {
                let mix_frames = frames.min(*remaining);
                *remaining -= mix_frames;
                let scale = *remaining as f32 / *total as f32;
                (full_gain.map(|gain| gain * scale), mix_frames)
            } else {
                (full_gain, frames)
            };
            v.applied = Some(end);
            let step = v.source_rate as f64 / device_rate * v.pitch as f64;
            let send_reverb = !send.is_empty() && matches!(v.bus, Bus::Sfx | Bus::Voice);

            for i in 0..mix_frames {
                if v.finished {
                    break;
                }
                let t = i as f32 / mix_frames as f32;
                let gl = start[0] + (end[0] - start[0]) * t;
                let gr = start[1] + (end[1] - start[1]) * t;
                let mut sample = v.current();
                if v.loss > 0. || v.filter > 0.0001 {
                    v.filter += (v.loss - v.filter) * 0.004;
                    for (s, low) in sample.iter_mut().zip(&mut v.low) {
                        *low += (*s - *low) * (1. - 0.92 * v.filter);
                        *s = *low;
                    }
                } else {
                    v.low = sample;
                }
                let [l, r] = sample;
                let (l, r) = (l * gl, r * gr);
                if send_reverb {
                    send[i][0] += l * v.reverb_send;
                    send[i][1] += r * v.reverb_send;
                }
                let out_frame = &mut out[i * ch..(i + 1) * ch];
                if ch == 1 {
                    out_frame[0] += 0.5 * (l + r);
                } else {
                    out_frame[0] += l;
                    out_frame[1] += r;
                    let mono = 0.5 * (l + r);
                    for s in &mut out_frame[2..] {
                        *s += mono;
                    }
                }
                v.advance(step);
            }
            v.finished |= matches!(v.release, Some((0, _)));
        }
        voices.retain(|v| !v.finished);
        self.voices = voices;

        if !send.is_empty() {
            for (i, frame) in send.iter().enumerate() {
                let wet = self.reverb.tick(*frame);
                let out_frame = &mut out[i * ch..(i + 1) * ch];
                out_frame[0] += wet[0];
                if ch > 1 {
                    out_frame[1] += wet[1];
                }
            }
        }
        self.reverb_send = send;

        for s in out.iter_mut() {
            if s.abs() > 1.0 {
                self.clipped += 1;
            }
            *s = s.clamp(-1.0, 1.0);
        }
    }

    /// [`Mixer::render`] into 16-bit samples, for devices and tools that want integers.
    pub fn render_i16(&mut self, out: &mut [i16]) {
        let mut f = vec![0.0f32; out.len()];
        self.render(&mut f);
        for (o, s) in out.iter_mut().zip(f) {
            *o = (s * 32767.0).round() as i16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV_RATE: u32 = 44100;

    fn mono(rate: u32, samples: &[i16]) -> Arc<PcmBuffer> {
        Arc::new(PcmBuffer {
            sample_rate: rate,
            channels: 1,
            samples: samples.to_vec(),
        })
    }

    fn setup(channels: u16) -> (Mixer, Commands, Receiver<Command>) {
        let (cmds, rx) = command_channel();
        (Mixer::new(DEV_RATE, channels), cmds, rx)
    }

    /// Render `frames` frames of `channels`-interleaved output.
    fn render_frames(mixer: &mut Mixer, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames * mixer.channels];
        mixer.render(&mut out);
        out
    }

    fn play_buffer(cmds: &Commands, buf: Arc<PcmBuffer>, params: PlayParams) -> VoiceId {
        cmds.play(Source::Buffer(buf), params)
    }

    #[test]
    fn obstruction_filters_high_frequencies_and_releases_finished_sources() {
        let (mut mixer, commands, rx)=setup(1);
        commands.track_emitters();
        let samples=(0..8192).map(|i|if i%2==0{12000}else{-12000}).collect::<Vec<_>>();
        let emitter=Emitter{position:[0.;3], min_distance:1.,max_distance:12.,cone:None};
        let params=PlayParams{bus:Bus::Sfx,emitter:Some(emitter),..Default::default()};
        play_buffer(&commands,mono(DEV_RATE,&samples),params);
        mixer.drain(&rx);
        let open=render_frames(&mut mixer,1024);
        commands.update_paths(|_|(1.,0.86));
        mixer.drain(&rx);
        let muffled=render_frames(&mut mixer,4096);
        assert!(open[900].abs()>0.2);
        assert!(muffled[4000].abs()<open[900].abs()*0.25);
        render_frames(&mut mixer,4096);
        commands.update_paths(|_|panic!("finished source retained"));
    }

    /// The room reverb takes the sound-effect bus and leaves a tail after the voice ended; the music bus is not sent.
    #[test]
    fn the_reverb_rings_on_after_an_effect_and_skips_the_music_bus() {
        let tail = |bus: Bus, reverb: bool, reverb_send: f32| {
            let (mut mixer, cmds, rx) = setup(2);
            if reverb {
                cmds.set_reverb(Some(crate::reverb::ReverbParams::from_eax(3.0, 0.8, 0, 0)));
            }
            mixer.drain(&rx);
            assert_eq!(mixer.reverb().is_some(), reverb);
            // let the return fade in, then play a click
            render_frames(&mut mixer, DEV_RATE as usize);
            play_buffer(
                &cmds,
                mono(DEV_RATE, &[16384; 50]),
                PlayParams {
                    bus,
                    reverb_send,
                    ..Default::default()
                },
            );
            mixer.drain(&rx);
            render_frames(&mut mixer, 100);
            assert_eq!(mixer.active_voices(), 0, "the click is over");
            render_frames(&mut mixer, 4000)
                .iter()
                .map(|s| s * s)
                .sum::<f32>()
        };
        assert!(tail(Bus::Sfx, true, 1.0) > 0.01, "the tail rings");
        assert_eq!(tail(Bus::Sfx, false, 1.0), 0.0);
        assert_eq!(tail(Bus::Music, true, 1.0), 0.0);
        let full = tail(Bus::Voice, true, 1.0);
        let dialogue = tail(Bus::Voice, true, 0.5);
        assert!((dialogue / full - 0.25).abs() < 1e-5);
        assert_eq!(tail(Bus::Voice, true, 0.0), 0.0);
    }

    #[test]
    fn stopping_all_voices_or_muting_the_mix_discards_old_reverb() {
        let silence: [fn(&Commands); 4] = [
            Commands::stop_all,
            |cmds| cmds.set_bus_muted(Bus::Master, true),
            |cmds| {
                cmds.set_bus_muted(Bus::Sfx, true);
                cmds.set_bus_muted(Bus::Voice, true);
            },
            |cmds| cmds.set_bus_gain(Bus::Master, 0.0),
        ];
        for silence in silence {
            let (mut mixer, cmds, rx) = setup(2);
            let params = crate::reverb::ReverbParams::from_eax(3.0, 0.8, 0, 0);
            cmds.set_reverb(Some(params));
            mixer.drain(&rx);
            render_frames(&mut mixer, DEV_RATE as usize);
            let click = mono(DEV_RATE, &[16384; 50]);
            play_buffer(&cmds, click.clone(), PlayParams::default());
            mixer.drain(&rx);
            render_frames(&mut mixer, 100);
            assert_eq!(mixer.active_voices(), 0);

            silence(&cmds);
            mixer.drain(&rx);
            assert!(render_frames(&mut mixer, 4000)
                .iter()
                .all(|&sample| sample == 0.0));
            cmds.set_bus_gain(Bus::Master, 1.0);
            for bus in [Bus::Master, Bus::Sfx, Bus::Voice] {
                cmds.set_bus_muted(bus, false);
            }
            mixer.drain(&rx);
            assert!(render_frames(&mut mixer, 4000)
                .iter()
                .all(|&sample| sample == 0.0));

            assert_eq!(mixer.reverb(), Some(params));
            play_buffer(&cmds, click, PlayParams::default());
            mixer.drain(&rx);
            render_frames(&mut mixer, 100);
            assert!(render_frames(&mut mixer, 4000)
                .iter()
                .any(|&sample| sample != 0.0));
        }
    }

    #[test]
    fn gain_scales_output() {
        let (mut mixer, cmds, rx) = setup(2);
        let buf = mono(DEV_RATE, &[16384; 100]); // 0.5 full scale
        let params = PlayParams {
            gain: 0.5,
            ..Default::default()
        };
        play_buffer(&cmds, buf, params);
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 10);
        for s in out {
            assert!((s - 0.25).abs() < 1e-4, "got {s}");
        }
    }

    #[test]
    fn pan_is_a_linear_balance() {
        let (mut mixer, cmds, rx) = setup(2);
        let buf = mono(DEV_RATE, &[16384; 100]);
        let left = PlayParams {
            pan: -1.0,
            ..Default::default()
        };
        play_buffer(&cmds, buf.clone(), left);
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 4);
        for f in out.chunks(2) {
            assert!((f[0] - 0.5).abs() < 1e-4);
            assert!(f[1].abs() < 1e-6);
        }

        let (mut mixer, cmds, rx) = setup(2);
        let right = PlayParams {
            pan: 1.0,
            ..Default::default()
        };
        play_buffer(&cmds, buf, right);
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 4);
        for f in out.chunks(2) {
            assert!(f[0].abs() < 1e-6);
            assert!((f[1] - 0.5).abs() < 1e-4);
        }
    }

    #[test]
    fn stereo_source_keeps_channels_at_centre() {
        let (mut mixer, cmds, rx) = setup(2);
        let buf = Arc::new(PcmBuffer {
            sample_rate: DEV_RATE,
            channels: 2,
            samples: vec![8192, -8192, 8192, -8192],
        });
        play_buffer(&cmds, buf, PlayParams::default());
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 2);
        assert!((out[0] - 0.25).abs() < 1e-4);
        assert!((out[1] + 0.25).abs() < 1e-4);
    }

    #[test]
    fn mono_output_downmixes() {
        let (mut mixer, cmds, rx) = setup(1);
        play_buffer(&cmds, mono(DEV_RATE, &[16384; 8]), PlayParams::default());
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 8);
        for s in out {
            assert!((s - 0.5).abs() < 1e-4);
        }
    }

    #[test]
    fn loop_repeats_the_buffer() {
        let (mut mixer, cmds, rx) = setup(1);
        let values = [1000i16, 2000, 3000, 4000];
        let params = PlayParams {
            looping: true,
            ..Default::default()
        };
        play_buffer(&cmds, mono(DEV_RATE, &values), params);
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 10);
        for (k, s) in out.iter().enumerate() {
            let want = values[k % 4] as f32 / 32768.0;
            assert!((s - want).abs() < 1e-5, "frame {k}: {s} != {want}");
        }
        assert_eq!(mixer.active_voices(), 1, "looping voice keeps playing");
    }

    #[test]
    fn loop_region_wraps_inside_the_region() {
        let (mut mixer, cmds, rx) = setup(1);
        let values = [1000i16, 2000, 3000, 4000, 5000, 6000];
        let params = PlayParams {
            looping: true,
            loop_region: Some((2, 5)),
            ..Default::default()
        };
        play_buffer(&cmds, mono(DEV_RATE, &values), params);
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 9);
        let idx = [0usize, 1, 2, 3, 4, 2, 3, 4, 2];
        for (k, s) in out.iter().enumerate() {
            let want = values[idx[k]] as f32 / 32768.0;
            assert!((s - want).abs() < 1e-5, "frame {k}");
        }
    }

    #[test]
    fn non_looping_voice_ends_and_is_removed() {
        let (mut mixer, cmds, rx) = setup(1);
        play_buffer(&cmds, mono(DEV_RATE, &[16384; 5]), PlayParams::default());
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 20);
        assert_eq!(mixer.active_voices(), 0);
        assert!(out[5..].iter().all(|&s| s == 0.0));
        assert!(out[..5].iter().all(|&s| (s - 0.5).abs() < 1e-4));
    }

    #[test]
    fn resample_length_matches_rate_ratio() {
        // 1000 frames at 22050 Hz on a 44100 Hz device: 2000 output frames.
        let (mut mixer, cmds, rx) = setup(1);
        play_buffer(&cmds, mono(22050, &[100; 1000]), PlayParams::default());
        mixer.drain(&rx);
        let mut frames = 0usize;
        let mut one = [0.0f32; 1];
        while mixer.active_voices() > 0 {
            mixer.render(&mut one);
            frames += 1;
            assert!(frames < 10_000);
        }
        assert!((frames as i64 - 2000).abs() <= 2, "frames {frames}");
    }

    #[test]
    fn pitch_changes_playback_length() {
        // Pitch 2 at matching rates plays twice as fast: half the frames.
        let (mut mixer, cmds, rx) = setup(1);
        let params = PlayParams {
            pitch: 2.0,
            ..Default::default()
        };
        play_buffer(&cmds, mono(DEV_RATE, &[100; 1000]), params);
        mixer.drain(&rx);
        let mut frames = 0usize;
        let mut one = [0.0f32; 1];
        while mixer.active_voices() > 0 {
            mixer.render(&mut one);
            frames += 1;
        }
        assert!((frames as i64 - 500).abs() <= 2, "frames {frames}");
    }

    #[test]
    fn linear_interpolation_between_frames() {
        // Upsampling 2x: the output halfway between two source frames is their average.
        let (mut mixer, cmds, rx) = setup(1);
        play_buffer(
            &cmds,
            mono(DEV_RATE / 2, &[0, 20000, 0]),
            PlayParams::default(),
        );
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 4);
        let want = [0.0, 10000.0 / 32768.0, 20000.0 / 32768.0, 10000.0 / 32768.0];
        for (s, w) in out.iter().zip(want) {
            assert!((s - w).abs() < 1e-4, "{s} != {w}");
        }
    }

    #[test]
    fn bus_mute_silences_and_unmute_restores() {
        let (mut mixer, cmds, rx) = setup(1);
        play_buffer(&cmds, mono(DEV_RATE, &[16384; 1000]), PlayParams::default());
        cmds.set_bus_muted(Bus::Sfx, true);
        mixer.drain(&rx);
        assert!(render_frames(&mut mixer, 4).iter().all(|&s| s == 0.0));
        cmds.set_bus_muted(Bus::Sfx, false);
        mixer.drain(&rx);
        // Gain ramps up over the first block after the change, then settles.
        render_frames(&mut mixer, 4);
        let out = render_frames(&mut mixer, 4);
        assert!((out[0] - 0.5).abs() < 1e-4);
    }

    #[test]
    fn bus_gain_only_affects_its_bus() {
        let (mut mixer, cmds, rx) = setup(1);
        let music = PlayParams {
            bus: Bus::Music,
            ..Default::default()
        };
        play_buffer(&cmds, mono(DEV_RATE, &[16384; 1000]), music);
        play_buffer(&cmds, mono(DEV_RATE, &[16384; 1000]), PlayParams::default());
        cmds.set_bus_gain(Bus::Music, 0.5);
        mixer.drain(&rx);
        // Music (0.25 after bus gain) plus SFX (0.5).
        let out = render_frames(&mut mixer, 2);
        assert!((out[0] - 0.75).abs() < 1e-4, "got {}", out[0]);
    }

    #[test]
    fn master_gain_applies_to_every_bus() {
        let (mut mixer, cmds, rx) = setup(1);
        play_buffer(&cmds, mono(DEV_RATE, &[16384; 100]), PlayParams::default());
        cmds.set_bus_gain(Bus::Master, 0.5);
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 2);
        assert!((out[0] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn pause_holds_position_and_resume_continues() {
        let (mut mixer, cmds, rx) = setup(1);
        let id = play_buffer(
            &cmds,
            mono(DEV_RATE, &[1000, 2000, 3000, 4000]),
            PlayParams::default(),
        );
        mixer.drain(&rx);
        let first = render_frames(&mut mixer, 1);
        cmds.pause(id, true);
        mixer.drain(&rx);
        assert!(render_frames(&mut mixer, 3).iter().all(|&s| s == 0.0));
        cmds.pause(id, false);
        mixer.drain(&rx);
        let rest = render_frames(&mut mixer, 3);
        assert!((first[0] - 1000.0 / 32768.0).abs() < 1e-5);
        assert!((rest[0] - 2000.0 / 32768.0).abs() < 1e-5);
        assert!((rest[2] - 4000.0 / 32768.0).abs() < 1e-5);
    }

    #[test]
    fn stop_removes_the_voice() {
        let (mut mixer, cmds, rx) = setup(1);
        let id = play_buffer(&cmds, mono(DEV_RATE, &[16384; 1000]), PlayParams::default());
        cmds.stop(id);
        mixer.drain(&rx);
        assert_eq!(mixer.active_voices(), 0);
    }

    #[test]
    fn set_gain_command_takes_effect_with_a_ramp() {
        let (mut mixer, cmds, rx) = setup(1);
        let id = play_buffer(
            &cmds,
            mono(DEV_RATE, &[16384; 10000]),
            PlayParams::default(),
        );
        mixer.drain(&rx);
        render_frames(&mut mixer, 10);
        cmds.set_gain(id, 0.0);
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 100);
        assert!(
            out[0].abs() > 0.4,
            "first frame of the block still has the old gain"
        );
        assert!(
            out[99].abs() < out[0].abs() * 0.05,
            "ramped down over the block"
        );
        assert!(render_frames(&mut mixer, 4).iter().all(|&s| s.abs() < 1e-6));
    }

    /// Stream that yields `total` frames of a constant value and can rewind.
    struct CountingStream {
        total: usize,
        emitted: usize,
        value: i16,
        chunk: usize,
    }

    impl PcmStream for CountingStream {
        fn sample_rate(&self) -> u32 {
            DEV_RATE
        }
        fn channels(&self) -> u16 {
            1
        }
        fn read(&mut self, out: &mut [i16]) -> usize {
            let n = (self.total - self.emitted).min(self.chunk).min(out.len());
            out[..n].fill(self.value);
            self.emitted += n;
            n
        }
        fn rewind(&mut self) -> bool {
            self.emitted = 0;
            true
        }
    }

    #[test]
    fn stream_source_plays_all_chunks() {
        let (mut mixer, cmds, rx) = setup(1);
        let stream = CountingStream {
            total: 10_000,
            emitted: 0,
            value: 8192,
            chunk: 300,
        };
        cmds.play(Source::Stream(Box::new(stream)), PlayParams::default());
        mixer.drain(&rx);
        let mut frames = 0usize;
        let mut one = [0.0f32; 1];
        while mixer.active_voices() > 0 {
            mixer.render(&mut one);
            assert!(frames < 20_000);
            frames += 1;
        }
        assert_eq!(frames, 10_000);
    }

    #[test]
    fn stream_loops_by_rewinding() {
        let (mut mixer, cmds, rx) = setup(1);
        let stream = CountingStream {
            total: 50,
            emitted: 0,
            value: 4096,
            chunk: 7,
        };
        let params = PlayParams {
            looping: true,
            ..Default::default()
        };
        cmds.play(Source::Stream(Box::new(stream)), params);
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 500);
        assert_eq!(mixer.active_voices(), 1);
        assert!(out.iter().all(|&s| (s - 0.125).abs() < 1e-4));
    }

    #[test]
    fn clipping_is_counted_and_clamped() {
        let (mut mixer, cmds, rx) = setup(1);
        for _ in 0..3 {
            play_buffer(
                &cmds,
                mono(DEV_RATE, &[i16::MAX; 10]),
                PlayParams::default(),
            );
        }
        mixer.drain(&rx);
        let out = render_frames(&mut mixer, 5);
        assert!(out.iter().all(|&s| s <= 1.0));
        assert!(mixer.clipped_samples() > 0);
    }

    #[test]
    fn spatialize_falls_off_linearly_with_distance() {
        let listener = Listener::default();
        let at = |x: f32| {
            spatialize(
                &listener,
                &Emitter {
                    position: [x, 0.0, 0.0],
                    min_distance: 2.0,
                    max_distance: 12.0,
                    cone: None,
                },
            )
        };
        assert!((at(1.0).0 - 1.0).abs() < 1e-6, "inside min distance");
        assert!((at(7.0).0 - 0.5).abs() < 1e-6, "halfway");
        assert!(at(12.0).0.abs() < 1e-6, "at max distance");
        assert!(at(30.0).0.abs() < 1e-6, "beyond max distance");
    }

    #[test]
    fn a_cone_quiets_a_listener_behind_the_emitter() {
        // The emitter at the origin faces +X (a 60 degree inside cone, 120 outside, a fifth of the gain beyond)
        let cone = Cone {
            axis: [1.0, 0.0, 0.0],
            inside_deg: 60.0,
            outside_deg: 120.0,
            outside_gain: 0.2,
        };
        let emitter = Emitter {
            position: [0.0, 0.0, 0.0],
            min_distance: 100.0,
            max_distance: 200.0,
            cone: Some(cone),
        };
        let listener = |x: f32| Listener {
            position: [x, 0.0, 0.0],
            ..Listener::default()
        };
        assert!(
            (spatialize(&listener(5.0), &emitter).0 - 1.0).abs() < 1e-6,
            "in front"
        );
        assert!(
            (spatialize(&listener(-5.0), &emitter).0 - 0.2).abs() < 1e-6,
            "behind"
        );
        let round = Emitter {
            cone: None,
            ..emitter
        };
        assert!(
            (spatialize(&listener(-5.0), &round).0 - 1.0).abs() < 1e-6,
            "no cone, no change"
        );
    }

    #[test]
    fn spatialize_pans_by_direction() {
        // Facing -Z with +Y up, the listener's right is +X.
        let listener = Listener::default();
        let e = |x: f32, z: f32| Emitter {
            position: [x, 0.0, z],
            min_distance: 1.0,
            max_distance: 100.0,
            cone: None,
        };
        assert!((spatialize(&listener, &e(5.0, 0.0)).1 - 1.0).abs() < 1e-6);
        assert!((spatialize(&listener, &e(-5.0, 0.0)).1 + 1.0).abs() < 1e-6);
        assert!(
            spatialize(&listener, &e(0.0, -5.0)).1.abs() < 1e-6,
            "straight ahead"
        );
        assert!(
            spatialize(&listener, &e(0.0, 5.0)).1.abs() < 1e-6,
            "straight behind"
        );
    }

    #[test]
    fn listener_orientation_moves_the_pan() {
        // Turned to face +X, the listener's right is +Z.
        let listener = Listener {
            position: [0.0; 3],
            forward: [1.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
        };
        let e = |z: f32| Emitter {
            position: [0.0, 0.0, z],
            min_distance: 1.0,
            max_distance: 100.0,
            cone: None,
        };
        assert!((spatialize(&listener, &e(5.0)).1 - 1.0).abs() < 1e-6);
        assert!((spatialize(&listener, &e(-5.0)).1 + 1.0).abs() < 1e-6);
    }

    #[test]
    fn emitter_attenuates_and_pans_in_the_mixer() {
        let (mut mixer, cmds, rx) = setup(2);
        let params = PlayParams {
            emitter: Some(Emitter {
                position: [6.0, 0.0, 0.0],
                min_distance: 1.0,
                max_distance: 11.0,
                cone: None,
            }),
            ..Default::default()
        };
        play_buffer(&cmds, mono(DEV_RATE, &[16384; 100]), params);
        mixer.drain(&rx);
        // Distance 6 with range 1..11 gives gain 0.5. Hard right, so only the right channel.
        let out = render_frames(&mut mixer, 3);
        assert!(out[0].abs() < 1e-6);
        assert!((out[1] - 0.25).abs() < 1e-4, "got {}", out[1]);
    }

    #[test]
    fn commands_for_unknown_voices_are_ignored() {
        let (mut mixer, cmds, rx) = setup(1);
        cmds.set_gain(VoiceId(9999), 0.0);
        cmds.stop(VoiceId(9999));
        mixer.drain(&rx);
        assert_eq!(mixer.active_voices(), 0);
    }

    #[test]
    fn render_i16_matches_render() {
        let (mut mixer, cmds, rx) = setup(1);
        play_buffer(&cmds, mono(DEV_RATE, &[16384; 4]), PlayParams::default());
        mixer.drain(&rx);
        let mut out = [0i16; 2];
        mixer.render_i16(&mut out);
        assert_eq!(out[0], 16384);
    }
}
