//! Audio output and sound playback: the default cpal device driving the [`Mixer`], and a
//! [`SoundBank`] that plays FSB samples by (bank, name) and FEV events by name.
//!
//! Replaces the OpenAL `SoundManager` of `src/sound/sound.cpp`. Long tracks are decoded up
//! front: `FsbBank::decode` returns the whole sample, and [`SoundBank::decoded_bytes`] reports
//! the cost. Streaming is available through [`PcmStream`] for other sources, such as Bink audio
//! decoded frame by frame.

use std::collections::HashMap;
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::fev::WaveRef;
use crate::fsb::{FsbBank, FsbSample, FsbTable, PcmBuffer};
use aurora::resman::ResourceReader;
use crate::mixer::{
    command_channel, Command, Commands, Mixer, PlayParams, Source, VoiceId, VoicePlayback,
};

/// Errors from opening the device and playing sounds.
#[derive(Debug, thiserror::Error)]
pub enum SoundError {
    #[error("no audio output device")]
    NoDevice,
    #[error("audio device: {0}")]
    Device(String),
    #[error("unsupported audio sample format {0:?}")]
    SampleFormat(cpal::SampleFormat),
    #[error("no FSB bank named \"{0}\" is loaded")]
    NoBank(String),
    #[error("no sample named \"{sample}\" in bank \"{bank}\"")]
    NoSample { bank: String, sample: String },
    #[error("FEV event \"{0}\" has no waveform links")]
    UnlinkedEvent(String),
    #[error(transparent)]
    Media(#[from] aurora::Error),
}

/// The default output device, running a [`Mixer`] on its callback thread.
///
/// Dropping the device stops the output. Its [`Commands`] stay valid, and the commands are
/// then dropped without effect.
pub struct AudioDevice {
    _stream: cpal::Stream,
    commands: Commands,
    sample_rate: u32,
    channels: u16,
}

impl AudioDevice {
    /// Open the default output device at its default configuration.
    ///
    /// Fails, without panicking, when there is no device or it cannot run the stream. The
    /// caller can then carry on without sound.
    pub fn open() -> Result<AudioDevice, SoundError> {
        Self::open_with(false)
    }

    /// [`AudioDevice::open`], with `force_stereo` (the `UseStereoSound` option) asking for two channels on a device whose
    /// default is more (a 5.1 or 7.1 setup): the mixer then pans in plain stereo and does not spread a mono sum over
    /// the other channels. GUESSED: what the exe's option does is the same switch (it defaults to off, which keeps the
    /// device's own layout), not decoded.
    pub fn open_with(force_stereo: bool) -> Result<AudioDevice, SoundError> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(SoundError::NoDevice)?;
        let supported = device
            .default_output_config()
            .map_err(|e| SoundError::Device(e.to_string()))?;
        let format = supported.sample_format();
        let mut config = supported.config();
        if force_stereo && config.channels > 2 {
            config.channels = 2;
        }
        let sample_rate = config.sample_rate.0;
        let channels = config.channels;

        let (commands, rx) = command_channel();
        let mixer = Mixer::new(sample_rate, channels);
        let stream = match format {
            cpal::SampleFormat::F32 => build_stream::<f32>(&device, &config, mixer, rx)?,
            cpal::SampleFormat::I16 => build_stream::<i16>(&device, &config, mixer, rx)?,
            other => return Err(SoundError::SampleFormat(other)),
        };
        stream
            .play()
            .map_err(|e| SoundError::Device(e.to_string()))?;

        Ok(AudioDevice {
            _stream: stream,
            commands,
            sample_rate,
            channels,
        })
    }

    /// A handle for sending commands to the mixer.
    pub fn commands(&self) -> Commands {
        self.commands.clone()
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut mixer: Mixer,
    rx: Receiver<Command>,
) -> Result<cpal::Stream, SoundError>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let mut scratch: Vec<f32> = Vec::new();
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                mixer.drain(&rx);
                scratch.resize(data.len(), 0.0);
                mixer.render(&mut scratch);
                for (d, s) in data.iter_mut().zip(&scratch) {
                    *d = T::from_sample(*s);
                }
            },
            |_err| {},
            None,
        )
        .map_err(|e| SoundError::Device(e.to_string()))
}

/// How an event with several waveforms picks one to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    /// Cycle through the waveforms in order.
    Sequence,
    /// Pick one at random.
    Random,
}

/// The waveforms an event plays.
#[derive(Debug, Clone)]
pub struct EventLink {
    pub waves: Vec<WaveRef>,
    pub selection: Selection,
    next: usize,
}

/// Choose a waveform index for an event, advancing the sequence or the random state.
fn pick_wave(link: &mut EventLink, rng: &mut u64) -> usize {
    let n = link.waves.len();
    match link.selection {
        Selection::Sequence => {
            let i = link.next % n;
            link.next = (i + 1) % n;
            i
        }
        Selection::Random => {
            *rng ^= *rng << 13;
            *rng ^= *rng >> 7;
            *rng ^= *rng << 17;
            (*rng % n as u64) as usize
        }
    }
}

/// Loaded FSB banks, their decoded samples, and the event links that play them.
///
/// Event links are not decoded from FEV files yet: the event-to-waveform tables are not read
/// (see the module docs of [`crate::fev`]). Callers link an event with [`SoundBank::link_event`]
/// and play it with [`SoundBank::play_event`].
pub struct SoundBank {
    commands: Commands,
    banks: HashMap<String, Bank>,
    decoded: HashMap<(String, usize), Decoded>,
    decoded_bytes: usize,
    /// The decoded samples' use counter: each use takes the next value.
    clock: u64,
    events: HashMap<String, EventLink>,
    rng: u64,
}

type OpenBank = dyn Fn() -> aurora::Result<Box<dyn ResourceReader>> + Send + Sync;

enum Bank {
    Buffered(FsbBank),
    Seekable { table: FsbTable, open: Box<OpenBank> },
}

impl Bank {
    fn samples(&self) -> &[FsbSample] {
        match self {
            Self::Buffered(bank) => bank.samples(),
            Self::Seekable { table, .. } => table.samples(),
        }
    }

    fn find(&self, name: &str) -> Option<usize> {
        self.samples().iter().position(|s| s.name == name)
    }

    fn decode(&self, index: usize) -> aurora::Result<PcmBuffer> {
        match self {
            Self::Buffered(bank) => bank.decode(index),
            Self::Seekable { table, open } => table.decode_from(open()?.as_mut(), index),
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Buffered(bank) => bank.payload_bytes(),
            Self::Seekable { table, .. } => table.metadata_bytes(),
        }
    }
}

/// Decoded samples kept for replaying, in bytes. Past this, the least recently played are dropped
/// and decoded again on their next play: a music track decoded whole is tens of MiB, and a session
/// plays many tracks.
pub const DECODED_BUDGET: usize = 96 * 1024 * 1024;

/// A decoded sample, and the use it was last played at.
struct Decoded {
    pcm: Arc<PcmBuffer>,
    used: u64,
}

impl SoundBank {
    pub fn new(commands: Commands) -> SoundBank {
        SoundBank {
            commands,
            banks: HashMap::new(),
            decoded: HashMap::new(),
            decoded_bytes: 0,
            clock: 0,
            events: HashMap::new(),
            rng: 0x9E37_79B9_7F4A_7C15,
        }
    }

    /// Keep `pcm` as the decoded sample `key`, dropping the least recently played samples while
    /// the kept ones are over [`DECODED_BUDGET`].
    fn cache_decoded(&mut self, key: (String, usize), pcm: Arc<PcmBuffer>) {
        let bytes = pcm.samples.len() * 2;
        while self.decoded_bytes() + bytes > DECODED_BUDGET {
            let oldest = self
                .decoded
                .iter()
                .min_by_key(|(_, d)| d.used)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest.and_then(|key| self.decoded.remove(&key)) else {
                break;
            };
            self.decoded_bytes -= oldest.pcm.samples.len() * 2;
        }
        self.clock += 1;
        let used = self.clock;
        self.decoded_bytes += bytes;
        if let Some(previous) = self.decoded.insert(key, Decoded { pcm, used }) {
            self.decoded_bytes -= previous.pcm.samples.len() * 2;
        }
    }

    /// Drop the bank `name` and its decoded samples. A bank is read again when it is next played
    /// from.
    pub fn unload_bank(&mut self, name: &str) {
        self.banks.remove(name);
        self.decoded.retain(|(b, _), decoded| {
            let keep = b != name;
            if !keep {
                self.decoded_bytes -= decoded.pcm.samples.len() * 2;
            }
            keep
        });
    }

    /// Bytes held by the loaded banks' payloads or seekable sample tables.
    pub fn bank_bytes(&self) -> usize {
        self.banks.values().map(Bank::bytes).sum()
    }

    /// Parse an FSB4 bank (the bytes of an `.fsb` resource from ResMan) under `name`. Replaces
    /// a bank of the same name and drops its decoded samples.
    pub fn load_fsb(&mut self, name: &str, data: &[u8]) -> Result<(), SoundError> {
        let bank = FsbBank::parse(data)?;
        self.unload_bank(name);
        self.banks.insert(name.to_string(), Bank::Buffered(bank));
        Ok(())
    }

    /// Read a bank's table now, reopening the source only when a sample is first decoded.
    /// The opener must resolve to the same bank for the lifetime of the entry.
    pub fn load_seekable_fsb(
        &mut self,
        name: &str,
        open: impl Fn() -> aurora::Result<Box<dyn ResourceReader>> + Send + Sync + 'static,
    ) -> Result<(), SoundError> {
        let table = FsbTable::read_from(open()?.as_mut())?;
        self.unload_bank(name);
        self.banks.insert(name.to_string(), Bank::Seekable { table, open: Box::new(open) });
        Ok(())
    }

    /// Names of the sample in a loaded bank, in table order.
    pub fn sample_names(&self, bank: &str) -> Option<Vec<&str>> {
        self.banks
            .get(bank)
            .map(|b| b.samples().iter().map(|s| s.name.as_str()).collect())
    }

    /// Length in seconds of sample `sample` of bank `bank`, from its header (nothing is decoded).
    /// None when the bank or the sample is not loaded.
    pub fn sample_seconds(&self, bank: &str, sample: &str) -> Option<f32> {
        let fsb = self.banks.get(bank)?;
        let header = &fsb.samples()[fsb.find(sample)?];
        Some(header.length as f32 / header.frequency.max(1) as f32)
    }

    /// Play sample `sample` of bank `bank`, decoding it on first use.
    ///
    /// When `params.looping` is set and the sample has loop points, the loop region comes from
    /// the sample header. The loop points are read as frame offsets.
    pub fn play_sample(
        &mut self,
        bank: &str,
        sample: &str,
        mut params: PlayParams,
    ) -> Result<VoiceId, SoundError> {
        let source = self.sample_source(bank, sample, &mut params)?;
        Ok(self.commands.play(source, params))
    }

    pub fn play_tracked_sample(
        &mut self,
        bank: &str,
        sample: &str,
        mut params: PlayParams,
    ) -> Result<VoicePlayback, SoundError> {
        let source = self.sample_source(bank, sample, &mut params)?;
        Ok(self.commands.play_tracked(source, params))
    }

    fn sample_source(
        &mut self,
        bank: &str,
        sample: &str,
        params: &mut PlayParams,
    ) -> Result<Source, SoundError> {
        let fsb = self
            .banks
            .get(bank)
            .ok_or_else(|| SoundError::NoBank(bank.to_string()))?;
        let index = fsb.find(sample).ok_or_else(|| SoundError::NoSample {
            bank: bank.to_string(),
            sample: sample.to_string(),
        })?;
        let header = &fsb.samples()[index];
        if params.looping && params.loop_region.is_none() && header.loop_end > header.loop_start {
            params.loop_region = Some((header.loop_start as usize, header.loop_end as usize));
        }

        let key = (bank.to_string(), index);
        self.clock += 1;
        let used = self.clock;
        let pcm = match self.decoded.get_mut(&key) {
            Some(decoded) => {
                decoded.used = used;
                decoded.pcm.clone()
            }
            None => {
                let pcm = Arc::new(fsb.decode(index)?);
                self.cache_decoded(key, pcm.clone());
                pcm
            }
        };
        Ok(Source::Buffer(pcm))
    }

    /// Bytes held by decoded samples. Long music tracks are decoded whole, so this is the cost
    /// of keeping them.
    pub fn decoded_bytes(&self) -> usize {
        self.decoded_bytes
    }

    /// Drop all decoded samples. They are decoded again on the next play.
    pub fn clear_cache(&mut self) {
        self.decoded.clear();
        self.decoded_bytes = 0;
    }

    /// Set the waveforms an event plays. Replaces any earlier link of the same name.
    pub fn link_event(&mut self, event: &str, waves: Vec<WaveRef>, selection: Selection) {
        self.events.insert(
            event.to_string(),
            EventLink {
                waves,
                selection,
                next: 0,
            },
        );
    }

    /// Play an event through its linked waveform, picked by its selection mode.
    pub fn play_event(&mut self, event: &str, params: PlayParams) -> Result<VoiceId, SoundError> {
        let link = self
            .events
            .get_mut(event)
            .filter(|l| !l.waves.is_empty())
            .ok_or_else(|| SoundError::UnlinkedEvent(event.to_string()))?;
        let index = pick_wave(link, &mut self.rng);
        let wave = link.waves[index].clone();
        self.play_sample(&wave.bank, &wave.wave, params)
    }

    /// The command handle this bank plays through.
    pub fn commands(&self) -> &Commands {
        &self.commands
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(name: &str) -> WaveRef {
        WaveRef {
            bank: "bank".to_string(),
            wave: name.to_string(),
        }
    }

    #[test]
    fn sequence_selection_cycles() {
        let mut link = EventLink {
            waves: vec![wave("a"), wave("b"), wave("c")],
            selection: Selection::Sequence,
            next: 0,
        };
        let mut rng = 1;
        let picks: Vec<usize> = (0..7).map(|_| pick_wave(&mut link, &mut rng)).collect();
        assert_eq!(picks, [0, 1, 2, 0, 1, 2, 0]);
    }

    #[test]
    fn random_selection_stays_in_range_and_varies() {
        let mut link = EventLink {
            waves: vec![wave("a"), wave("b"), wave("c")],
            selection: Selection::Random,
            next: 0,
        };
        let mut rng = 0x1234_5678;
        let mut seen = [false; 3];
        for _ in 0..200 {
            let i = pick_wave(&mut link, &mut rng);
            assert!(i < 3);
            seen[i] = true;
        }
        assert!(seen.iter().all(|&s| s), "all three waveforms are picked");
    }

    #[test]
    fn playing_without_banks_or_links_fails_cleanly() {
        let (cmds, _rx) = command_channel();
        let mut bank = SoundBank::new(cmds);
        assert!(matches!(
            bank.play_sample("missing", "x", PlayParams::default()),
            Err(SoundError::NoBank(_))
        ));
        assert!(matches!(
            bank.play_event("nothing", PlayParams::default()),
            Err(SoundError::UnlinkedEvent(_))
        ));
        bank.link_event("empty", Vec::new(), Selection::Random);
        assert!(matches!(
            bank.play_event("empty", PlayParams::default()),
            Err(SoundError::UnlinkedEvent(_))
        ));
        assert!(bank.load_fsb("junk", b"not an fsb").is_err());
    }
}

#[cfg(test)]
mod real_data {
    //! Needs a Dragon Age: Origins install in `DAO_PATH`. Run with `cargo test -- --ignored`.

    use std::path::PathBuf;

    use super::*;
    use crate::bink::BinkDecoder;
    use crate::mixer::Bus;

    const FSB_TYPE: u16 = 22027;
    const BIK_TYPE: u16 = 2063;
    const RATE: u32 = 44100;
    const CHANNELS: u16 = 2;

    fn game_dir() -> Option<PathBuf> {
        let dir = std::env::var_os("DAO_PATH").map(PathBuf::from);
        if dir.is_none() {
            eprintln!("DAO_PATH is not set; skipping");
        }
        dir
    }

    fn write_wav(name: &str, samples: &[f32], rate: u32, channels: u16) -> PathBuf {
        let path = std::env::temp_dir().join(name);
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&path, spec).expect("create WAV");
        for &s in samples {
            w.write_sample((s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
                .expect("write sample");
        }
        w.finalize().expect("finish WAV");
        path
    }

    /// Peak and RMS of a rendered mix, and the number of samples at full scale.
    fn stats(samples: &[f32]) -> (f32, f32, usize) {
        let peak = samples.iter().fold(0.0f32, |p, &s| p.max(s.abs()));
        let rms = (samples.iter().map(|&s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
        let full = samples.iter().filter(|&&s| s.abs() >= 0.999).count();
        (peak, rms, full)
    }

    /// Render `seconds` of audio in 1024-frame blocks, calling `tick(second)` before each
    /// block so the caller can start sounds at given times.
    fn render_seconds(
        mixer: &mut Mixer,
        rx: &Receiver<Command>,
        seconds: usize,
        mut tick: impl FnMut(usize),
    ) -> Vec<f32> {
        const BLOCK: usize = 1024;
        let mut out = Vec::new();
        let mut block = vec![0.0f32; BLOCK * CHANNELS as usize];
        for b in 0..(RATE as usize * seconds / BLOCK) {
            tick(b * BLOCK / RATE as usize);
            mixer.drain(rx);
            mixer.render(&mut block);
            out.extend_from_slice(&block);
        }
        out
    }

    #[test]
    #[ignore]
    fn mixes_music_and_sfx_from_game_data() {
        let Some(dir) = game_dir() else { return };
        let rm = aurora::dao::index_dao(&dir).expect("index game data");

        let (cmds, rx) = command_channel();
        let mut mixer = Mixer::new(RATE, CHANNELS);
        let mut bank = SoundBank::new(cmds);

        let music = rm
            .get("music_bank_strm_new", FSB_TYPE)
            .expect("music FSB in game data");
        bank.load_fsb("music_bank_strm_new", &music)
            .expect("parse music FSB");
        let music_names = bank.sample_names("music_bank_strm_new").unwrap();
        eprintln!("music samples: {music_names:?}");
        let track = music_names[0].to_string();

        let sfx = rm
            .get("vfx_spells", FSB_TYPE)
            .expect("SFX FSB in game data");
        bank.load_fsb("vfx_spells", &sfx).expect("parse SFX FSB");
        let sfx_names: Vec<String> = bank
            .sample_names("vfx_spells")
            .unwrap()
            .iter()
            .take(3)
            .map(|s| s.to_string())
            .collect();
        eprintln!("sfx samples: {sfx_names:?}");

        let music_params = PlayParams {
            bus: Bus::Music,
            gain: 0.5,
            looping: true,
            ..Default::default()
        };
        bank.play_sample("music_bank_strm_new", &track, music_params)
            .expect("play music");
        eprintln!(
            "decoded after music: {:.1} MiB",
            bank.decoded_bytes() as f64 / (1024.0 * 1024.0)
        );

        // One effect every two seconds, panned across the stereo field.
        let mut next_sfx = 0;
        let samples = render_seconds(&mut mixer, &rx, 10, |second| {
            while next_sfx < sfx_names.len() && second > 2 * next_sfx {
                let params = PlayParams {
                    bus: Bus::Sfx,
                    gain: 0.5,
                    pan: -0.5 + next_sfx as f32 * 0.5,
                    ..Default::default()
                };
                bank.play_sample("vfx_spells", &sfx_names[next_sfx], params)
                    .expect("play effect");
                next_sfx += 1;
            }
        });
        let (peak, rms, full) = stats(&samples);
        eprintln!("peak {peak:.3}, rms {rms:.4}, full-scale samples {full}");
        let path = write_wav("origins_engine_mix_music_sfx.wav", &samples, RATE, CHANNELS);
        eprintln!("wrote {}", path.display());

        assert!(rms > 0.001, "mix is not silent");
        assert!(
            (full as f64) < samples.len() as f64 * 0.001,
            "mix is not clipping: {full} full-scale samples"
        );
    }

    #[test]
    #[ignore]
    fn plays_bink_audio_track_offline() {
        let Some(dir) = game_dir() else { return };
        let rm = aurora::dao::index_dao(&dir).expect("index game data");

        // Movies in order of preference. The first one with audible sound is used.
        let mut played = None;
        for name in ["game_introduction", "dragon_age_main", "game_intro_head2"] {
            let data = rm.get(name, BIK_TYPE).expect("Bink movie in game data");
            let mut video = BinkDecoder::open(data).expect("open Bink");
            let info = video.info().clone();
            let Some(track) = info.audio_tracks.first().copied() else {
                eprintln!("{name}: no audio track");
                continue;
            };
            eprintln!(
                "{name}: {}x{}, {} frames, audio {track:?}",
                info.width, info.height, info.frame_count
            );

            let wanted = track.sample_rate as usize * 10 * track.channels as usize;
            let mut pcm: Vec<i16> = Vec::new();
            let mut frame = 0usize;
            while pcm.len() < wanted && frame < info.frame_count as usize {
                pcm.extend(video.audio_for_frame(frame).expect("decode audio packet"));
                frame += 1;
            }
            if pcm.iter().any(|&x| x != 0) {
                played = Some((name, track, pcm));
                break;
            }
            eprintln!("{name}: audio decodes to silence");
        }
        let (name, track, pcm) = played.expect("some movie has audible audio");

        let buffer = Arc::new(PcmBuffer {
            sample_rate: track.sample_rate,
            channels: track.channels as u16,
            samples: pcm,
        });
        let (cmds, rx) = command_channel();
        let mut mixer = Mixer::new(RATE, CHANNELS);
        cmds.play(
            Source::Buffer(buffer),
            PlayParams {
                bus: Bus::Video,
                ..Default::default()
            },
        );
        let samples = render_seconds(&mut mixer, &rx, 10, |_| {});
        let (peak, rms, _) = stats(&samples);
        eprintln!("{name} audio through the mixer: peak {peak:.3}, rms {rms:.4}");
        let path = write_wav("origins_engine_mix_bink_audio.wav", &samples, RATE, CHANNELS);
        eprintln!("wrote {}", path.display());
        assert!(rms > 0.001, "video audio is not silent");
        assert!(peak <= 1.0);
    }

    /// The decoded samples stay within [`DECODED_BUDGET`], and the least recently played go first.
    #[test]
    fn decoded_samples_are_bounded_and_the_least_recent_go_first() {
        let (cmds, _rx) = command_channel();
        let mut bank = SoundBank::new(cmds);
        let pcm = |bytes: usize| {
            Arc::new(PcmBuffer {
                sample_rate: 44_100,
                channels: 1,
                samples: vec![0; bytes / 2],
            })
        };
        let key = |name: &str| (name.to_string(), 0);
        bank.cache_decoded(key("a"), pcm(DECODED_BUDGET / 2));
        bank.cache_decoded(key("b"), pcm(DECODED_BUDGET / 2));
        assert_eq!(bank.decoded_bytes(), DECODED_BUDGET);
        bank.cache_decoded(key("c"), pcm(DECODED_BUDGET / 2));
        assert!(bank.decoded_bytes() <= DECODED_BUDGET);
        assert!(
            !bank.decoded.contains_key(&key("a")),
            "the oldest is dropped"
        );
        assert!(bank.decoded.contains_key(&key("b")));
        assert!(bank.decoded.contains_key(&key("c")));
    }
}
