//! Game audio in the app: plays the sounds, music and area ambience the scripts and areas ask
//! for, through the default output device when there is one. Without a device the requests are
//! still resolved, and nothing is heard.
//!
//! Requests come from `World::take_sound_requests`, drained once per frame by [`AppAudio::apply`].
//! A name resolves in two steps: as an FEV event path (`global_amb_glo/.../amb_waterwheel_lp`),
//! then as an FSB sample name (`DA_m_par_noble_a_M.wav`, with or without the extension). The index
//! over every FSB and FEV in the install is built on the first request that needs it.
//!
//! An FEV event plays the first waveform of the sound definitions its layers name (decoded from
//! the file) that is in an installed bank. Events with no such instance fall back to a definition
//! named after the event, then to a name match (see `media::fev`). Music
//! presets play the track picked in [`crate::music`]. Music is streamed: each track is decoded as
//! it plays, and only its encoded bytes are held. Other sounds are decoded on first use.
//!
//! Main music transitions use the fade durations authored in each event. The fades advance in
//! [`AppAudio::apply`], which runs once per frame.
//!
//! A sound set entry (`PlaySoundSet`) plays one of the variants of its sound type, a sample of the
//! creature's set bank named after a talk string reference, at the creature (see
//! [`media::soundset`]). The variant is picked at random, uniformly. A conversation line's
//! voice-over (`LineVoice`) plays the sample of its talk string reference in the conversation's
//! voice bank, on the voice bus, and replaces the line voice still playing. The talk waits for that
//! voice-over to end before its next line (see [`AppAudio::line_voice_playing`]).
//!
//! The combat layer: the preset's `combat` event track fades in over the main track (see
//! `sync_layer`) while the party is in a fight (`World::party_in_combat`, the engine's switch to the
//! `combat` theme, decoded from the music update at 0x5bccd0) or while a script's
//! `SetMusicIntensity` level is above 0. The fade is over [`MUSIC_FADE_SECONDS`] and there is no
//! delay after the fight ends (none is in the engine's update). The levels 1 to 4 that the
//! cutscene-end scripts pass are not told apart. UI sounds (`PlayGUISound`) play the `sound_gui`
//! click of their type. The Options screen's audio sliders and switches set the buses live.
//!
//! The audio triggers of the area (see `zones`): a type 4 trigger's own `SoundList` sounds while the party is in it, the
//! `ReverbPreset` of the zones and the area selects the baseline from `master_reverb.fev`. Where an indoor room can
//! be measured and dynamic reverb is enabled, its surfaces shape the reflections and decay. A type 5 zone sets the music event's `music_state`.
//! The main track is audible within its
//! authored parameter regions. `SetMusicVolumeStateByTag` changes the state a zone sets.
//!
//! Not done: the level-based choice of the combat layer (the engine's `+0x84` gate, not decoded),
//! the probability of sound types' variant factor, and the surface of footsteps.

use dragonage::det::{HashMap, HashSet};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use aurora::filetype;
use aurora::gff3::Gff3;
use aurora::gff4_write::{Record, Value};
use aurora::resman::ResMan;
use dragonage::game_state::{PlayKind, SoundRequest};
use dragonage::physics::Collision;
use dragonage::world::World;
use glam::Vec3;
use media::fev::{
    pick_entry, variation, Confidence, FevFile, PickState, PlayMode, SoundTemplate, WaveEntry,
    WaveKind, WaveRef,
};
use media::fsb::{FsbTable, Mp3Stream, SAMPLE_NAME_BYTES};
use media::mixer::{
    command_channel, Bus, Command, Commands, Emitter, Listener, Mixer, PlayParams, Source, VoiceId,
    VoicePlayback,
};
use media::sound::{AudioDevice, SoundBank};
use media::soundset::{self, SetEntry};
use viewer::camera::Camera;

use crate::music::{Crossfade, MusicIndex, CHARGEN_MUSIC, MENU_MUSIC};
use media::reverb::ReverbParams;
use zones::{Zone, ZoneKind};

/// Frame-synchronous software output for scripted gameplay captures.
struct PcmCapture {
    mixer: Mixer,
    commands: Receiver<Command>,
    file: BufWriter<std::fs::File>,
    samples: Vec<f32>,
    pending_frames: f64,
    frames_written: u64,
}

impl PcmCapture {
    const RATE: u32 = 48_000;
    const CHANNELS: u16 = 2;

    fn open(path: &Path, commands: Receiver<Command>) -> std::io::Result<Self> {
        let mut file = BufWriter::new(std::fs::File::create(path)?);
        // Match the block layout of the original FMOD mix observer.
        file.write_all(b"XCAP")?;
        file.write_all(&Self::RATE.to_le_bytes())?;
        Ok(Self {
            mixer: Mixer::new(Self::RATE, Self::CHANNELS),
            commands,
            file,
            samples: Vec::new(),
            pending_frames: 0.0,
            frames_written: 0,
        })
    }

    fn mix(&mut self, dt: f32) -> std::io::Result<()> {
        self.mixer.drain(&self.commands);
        self.pending_frames += f64::from(dt) * f64::from(Self::RATE);
        let frames = self.pending_frames.floor() as u32;
        if frames == 0 {
            return Ok(());
        }
        self.pending_frames -= f64::from(frames);
        self.samples
            .resize(frames as usize * Self::CHANNELS as usize, 0.0);
        self.mixer.render(&mut self.samples);
        self.file.write_all(&frames.to_le_bytes())?;
        self.file
            .write_all(&u32::from(Self::CHANNELS).to_le_bytes())?;
        for &sample in &self.samples {
            self.file.write_all(&sample.to_le_bytes())?;
        }
        self.frames_written += u64::from(frames);
        Ok(())
    }
}

/// Fallback main fade and current combat/death transition time, in seconds.
pub const MUSIC_FADE_SECONDS: f32 = 2.0;

/// Fallback distances for samples with no authored FEV event.
const SFX_MIN_DISTANCE: f32 = 2.0;
const SFX_MAX_DISTANCE: f32 = 30.0;
const AMBIENT_MIN_DISTANCE: f32 = 2.0;
/// Scaled by the sound's `MaxDistanceMult`.
const AMBIENT_MAX_DISTANCE: f32 = 25.0;

/// Category gains from the config keys the C++ engine reads (`volume`, `volume_music`, `volume_sfx`,
/// `volume_voice`, `volume_video`). Every sound plays through one category (see [`category`]), so
/// every sound takes the gain of its category.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BusGains([f32; 5]);

impl Default for BusGains {
    fn default() -> Self {
        BusGains([1.0; 5])
    }
}

impl BusGains {
    /// Read the gains from `key = value` lines. Missing or unreadable keys are 1, as in the C++.
    pub fn parse(text: &str) -> BusGains {
        let values: HashMap<&str, f32> = text
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once('=')?;
                Some((key.trim(), value.trim().parse::<f32>().ok()?))
            })
            .collect();
        let mut gains = [1.0; 5];
        for bus in Bus::ALL {
            if let Some(value) = bus.config_key().and_then(|key| values.get(key)) {
                gains[bus as usize] = value.max(0.0);
            }
        }
        BusGains(gains)
    }

    pub fn from_file(path: &Path) -> Result<BusGains> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        Ok(BusGains::parse(&text))
    }

    pub fn get(&self, bus: Bus) -> f32 {
        self.0[bus as usize]
    }

    fn apply(&self, commands: &Commands) {
        for bus in Bus::ALL {
            commands.set_bus_gain(bus, self.get(bus));
        }
    }

    /// These gains with the Options screen's audio settings applied: each slider scales its bus,
    /// and each `...Disabled` switch mutes it. The master and ambient buses are not on the screen.
    pub fn with_options(self, options: AudioOptions) -> BusGains {
        let mut gains = self.0;
        let mut scale = |bus: Bus, slider: Option<f32>, off: bool| {
            let slider = if off {
                0.0
            } else {
                slider.map_or(1.0, |v| v.clamp(0.0, 1.0))
            };
            gains[bus as usize] *= slider;
        };
        scale(Bus::Music, options.music, options.music_off);
        scale(Bus::Sfx, options.sfx, options.sfx_off);
        scale(Bus::Voice, options.dialog, options.dialog_off);
        BusGains(gains)
    }
}

/// What a sound is, for the category gain it plays through (see [`category`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// A script's sound, a footstep, a weapon hit, a visual effect's sound.
    Effect,
    /// An area's ambience (`SoundList`, and `ActivateSoundByTag` toggles). The engine plays area
    /// ambience as sound effects (the NWN and KotOR areas start theirs with the SFX type), and the
    /// Options screen has no ambience slider, so the SFX slider scales it.
    Ambient,
    /// A UI click (`PlayGUISound`).
    Ui,
    /// A sound set line (`PlaySoundSet`) and a conversation's voice-over.
    Voice,
    /// A music track, the combat layer, a stinger or the death trail.
    Music,
    /// A movie's audio track.
    Video,
}

/// The category gain a source kind plays through: the bus whose config key and Options slider set
/// its gain. Every sound start goes through this.
pub fn category(kind: SourceKind) -> Bus {
    match kind {
        SourceKind::Effect | SourceKind::Ambient | SourceKind::Ui => Bus::Sfx,
        SourceKind::Voice => Bus::Voice,
        SourceKind::Music => Bus::Music,
        SourceKind::Video => Bus::Video,
    }
}

/// The audio settings of the Options screen (`AudioOptions.*`). A slider is None until a screen
/// sets it, so the config's gains stand.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioOptions {
    /// `SoundFXVolume`, `DialogVolume` and `MusicVolume`: fractions from 0 to 1.
    pub sfx: Option<f32>,
    pub dialog: Option<f32>,
    pub music: Option<f32>,
    /// `SFXDisabled`, `DialogDisabled` and `MusicDisabled`: a switch that mutes the bus.
    pub sfx_off: bool,
    pub dialog_off: bool,
    pub music_off: bool,
}

impl AudioOptions {
    const NONE: AudioOptions = AudioOptions {
        sfx: None,
        dialog: None,
        music: None,
        sfx_off: false,
        dialog_off: false,
        music_off: false,
    };
}

/// The top of the Options screen's volume sliders (see `set_audio_option`).
const VOLUME_SLIDER_MAX: f32 = 10.0;

/// The options the screen set last. Written by the GUI, read once a frame by [`AppAudio::apply`].
static AUDIO_OPTIONS: Mutex<AudioOptions> = Mutex::new(AudioOptions::NONE);

/// Record an option the screen set (`AudioOptions.<name>` with the value `value`). Other names
/// are ignored. The audio applies it on the next frame.
pub fn set_audio_option(name: &str, value: &str) {
    let Some(name) = name.strip_prefix("AudioOptions.") else {
        return;
    };
    let number = value.trim().parse::<f32>().ok();
    // The volume sliders run from 0 to 10 (`OptionsUtils.MakeSliderInit` with its minimum 0 and maximum 10 in
    // `optionsmenu.gfx`; the install's DragonAge.ini has `SoundFXVolume=10`): the bus takes a fraction
    let volume = number.map(|v| v / VOLUME_SLIDER_MAX);
    let mut options = AUDIO_OPTIONS.lock().unwrap_or_else(|e| e.into_inner());
    match name {
        "SoundFXVolume" => options.sfx = volume,
        "DialogVolume" => options.dialog = volume,
        "MusicVolume" => options.music = volume,
        "SFXDisabled" => options.sfx_off = number.is_some_and(|v| v != 0.0),
        "DialogDisabled" => options.dialog_off = number.is_some_and(|v| v != 0.0),
        "MusicDisabled" => options.music_off = number.is_some_and(|v| v != 0.0),
        _ => {}
    }
}

fn audio_options() -> AudioOptions {
    *AUDIO_OPTIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// UI sounds the screens asked for, by sound type (`ST_*`), waiting for the audio.
static GUI_SOUNDS: Mutex<Vec<(i32, String)>> = Mutex::new(Vec::new());
/// The UI sound types a screen asked to stop (`StopGUISound`).
static GUI_STOPS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Queue the end of the voices of UI sound `sound_type` (`StopGUISound`).
pub fn queue_gui_sound_stop(sound_type: i32) {
    let mut stops = GUI_STOPS.lock().unwrap_or_else(|e| e.into_inner());
    if stops.len() < 64 {
        stops.push(sound_type);
    }
}

/// Queue a UI sound a screen played (`PlayGUISound`). The audio plays it on the next frame.
pub fn queue_gui_sound(sound_type: i32, event: &str) {
    // Logged here too: a headless run has no audio device to log the play (`gui sound`), and this is the hover and
    // click path's last common point.
    audio_log(|| format!("queue gui sound {sound_type} event {event:?}"));
    let mut sounds = GUI_SOUNDS.lock().unwrap_or_else(|e| e.into_inner());
    if sounds.len() < 256 {
        sounds.push((sound_type, event.to_string()));
    }
}

fn take_gui_sounds() -> Vec<(i32, String)> {
    std::mem::take(&mut *GUI_SOUNDS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The sound of each `sound_gui` row (a UI sound type): its `Click` event, by the row's `ID`.
/// Rows with an empty or `****` click have none.
pub fn parse_gui_sounds(gda: &[u8]) -> Result<HashMap<i32, String>> {
    let table = aurora::gda::Table::from_gda(gda)?;
    let mut sounds = HashMap::default();
    for index in 0..table.row_count() {
        let Some(row) = table.row(index) else {
            continue;
        };
        if !row.is_empty("Click") {
            sounds.insert(row.int("ID"), row.string("Click").to_string());
        }
    }
    Ok(sounds)
}

/// Counts from building the [`SoundIndex`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IndexStats {
    pub banks: usize,
    pub named_samples: usize,
    pub events: usize,
    pub linked_events: usize,
    pub elapsed: Duration,
}

/// The names of FSB samples and FEV events in the install, and the waveform each one plays.
#[derive(Debug, Default)]
pub struct SoundIndex {
    /// Lowercase sample name, and the same name without folder and extension, to its bank.
    samples: HashMap<String, WaveRef>,
    /// Lowercase event path (`group/event`) to the waveform it plays.
    events: HashMap<String, WaveRef>,
    /// Includes voice events that choose the sample separately by talk string reference.
    mixes: HashMap<String, EventMix>,
    /// Bank, then programmer line stem, to the first generic event whose all_lines_list includes it.
    voice_mixes: HashMap<String, HashMap<String, (usize, EventMix)>>,
    /// Category definitions shared by event projects (DAOrigins.exe 0x5c5280).
    master_categories: Option<media::fev::Category>,
    /// Non-neutral sound definitions with one entry. These still vary the event's gain and pitch.
    single_templates: HashMap<String, SoundTemplate>,
    /// Sample stems with their digits removed, to a sample: `amb_ext_crow1_sgl` is the family of
    /// the event `amb_ext_crow_sgl`. Used when no event or name matches. The first sample of a
    /// family wins, so a family always plays the same variant.
    families: HashMap<String, WaveRef>,
    /// Bank name, then sample stem (lowercase, no folder or extension), to the sample's exact name.
    banks: HashMap<String, HashMap<String, String>>,
    /// FEV name and sound definition name (lowercase, `/` removed), to the samples the definition
    /// plays. The voice lines of monsters are such definitions: `/280639_m` has five variants.
    named: HashMap<(String, String), Vec<WaveRef>>,
    /// Lowercase event path to the sound definition it plays, for the events whose definition has
    /// two or more entries to choose from (the rest play the one wave in `events`).
    multi: HashMap<String, DefKey>,
    /// The sound definitions in `multi`, by FEV (lowercase) and definition index.
    plays: HashMap<DefKey, Rc<DefPlay>>,
    /// Lowercase event path to the spawn time range (ms) of the sound definition it plays (template words 1 and 2).
    spawns: HashMap<String, (u32, u32, u32)>,
    pub stats: IndexStats,
}

#[derive(Debug, Clone)]
struct EventMix {
    ambient_voice: bool,
    gain: f32,
    pitch: f32,
    bus: Option<Bus>,
    mode: u32,
    min_distance: f32,
    max_distance: f32,
    front_mix: [f32; 2],
    distance_gain: Option<Arc<media::fev::DistanceGain>>,
    fade_out_ms: u32,
}

impl EventMix {
    fn from_event(
        event: &media::fev::Event,
        project: &media::fev::Category,
        master: Option<&media::fev::Category>,
    ) -> Self {
        let root = master.unwrap_or(project);
        let mut gain = event.volume.clamp(0.0, 1.0) * root.volume.clamp(0.0, 1.0);
        let mut pitch = event.pitch + root.pitch;
        let mut shared = master;
        let mut local = Some(project);
        // The original loads audio_categories.fev before enumerating its channel groups.
        // Per-project copies also define private children absent from that shared tree.
        let path = event.categories.first().map_or("", String::as_str);
        for part in path.split('/') {
            shared = shared.and_then(|node| node.child(part));
            local = local.and_then(|node| node.child(part));
            let Some(node) = shared.or(local) else { break };
            gain *= node.volume.clamp(0.0, 1.0);
            pitch += node.pitch;
        }
        let category = path.split('/').next().unwrap_or("").to_ascii_lowercase();
        let bus = match category.as_str() {
            "music" | "stinger" => Some(Bus::Music),
            "voconversation" | "voambient" | "voambient_ss" | "vonarration" => Some(Bus::Voice),
            _ => None,
        };
        Self {
            ambient_voice: matches!(
                category.as_str(),
                "voambient" | "voambient_ss" | "crambient_ss"
            ),
            gain,
            pitch: (4.0 * pitch).exp2(),
            bus,
            mode: event.mode,
            min_distance: event.min_distance_3d,
            max_distance: event.max_distance_3d,
            front_mix: event.front_mix.map(|value| {
                if value.is_finite() {
                    value.clamp(0.0, 1.0)
                } else {
                    1.0
                }
            }),
            distance_gain: event.distance_gain.clone().map(Arc::new),
            fade_out_ms: event.fade_out_ms,
        }
    }

    fn apply(&self, params: &mut PlayParams, distance_scale: f32) {
        params.source_gain *= self.gain;
        params.pitch *= self.pitch;
        for (channel, weight) in params.front_mix.iter_mut().zip(self.front_mix) {
            *channel *= weight;
        }
        if let Some(bus) = self.bus {
            params.bus = bus;
        }
        if self.mode & 0x08 != 0 {
            params.emitter = None;
        } else if self.mode & 0x10 != 0 {
            if let Some(emitter) = &mut params.emitter {
                let [min, max] = self
                    .distance_gain
                    .as_ref()
                    .map_or([self.min_distance, self.max_distance], |curve| curve.limits);
                emitter.min_distance = min * distance_scale;
                emitter.max_distance = max * distance_scale;
                params.distance_gain = self.distance_gain.clone();
            }
        }
    }
}

/// A sound definition: the FEV's lowercase resource name and the index in its table.
pub type DefKey = (String, usize);

/// A sound definition with several waveform entries, as an event plays it: the play mode, the
/// entries that can sound (None is a silent entry or a tone), and the volume and pitch variation.
#[derive(Debug)]
pub struct DefPlay {
    pub mode: PlayMode,
    pub waves: Vec<Option<WaveRef>>,
    pub weights: Vec<u32>,
    pub template: SoundTemplate,
}

impl DefPlay {
    /// The entries of `entries` that can be chosen: samples in an installed bank (`installed`
    /// finds them), silent entries and tones. A sample the install lacks is left out, so a data
    /// gap does not turn into silence. None when fewer than two remain.
    pub fn build(
        template: &SoundTemplate,
        entries: &[WaveEntry],
        installed: &dyn Fn(&WaveRef) -> Option<WaveRef>,
    ) -> Option<DefPlay> {
        let mode = template.play_mode()?;
        let mut waves = Vec::new();
        let mut weights = Vec::new();
        for entry in entries {
            match &entry.kind {
                WaveKind::Sample(wave) => match installed(wave) {
                    Some(exact) => waves.push(Some(exact)),
                    None => continue,
                },
                WaveKind::Oscillator | WaveKind::Silent => waves.push(None),
            }
            weights.push(entry.weight);
        }
        (waves.len() >= 2).then(|| DefPlay {
            mode,
            waves,
            weights,
            template: template.clone(),
        })
    }

    /// Choose the entry to play next, advancing `state`, and roll the volume and pitch.
    pub fn choose(&self, state: &mut PickState, rand: &mut dyn FnMut() -> u32) -> Choice {
        let i = pick_entry(self.mode, &self.weights, state, rand).unwrap_or(0);
        let (gain, pitch) = variation(&self.template, rand);
        Choice {
            wave: self.waves.get(i).cloned().flatten(),
            gain,
            pitch,
        }
    }
}

/// What one play of a multi-entry definition sounds like.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// The sample, or None for a silent entry.
    pub wave: Option<WaveRef>,
    /// The definition's volume, with its randomisation.
    pub gain: f32,
    /// The playback pitch multiplier.
    pub pitch: f32,
}

/// Boundary between short spawn ranges and the multi-second gaps of most ambient calls.
const SPAWN_INTERVAL_MS: u32 = 100;

/// The encoded bytes of the sound banks kept loaded. The music bank of the base game is 300 MB; a
/// session that visits many areas would otherwise keep every bank it has ever played from.
const BANK_BUDGET: usize = 384 * 1024 * 1024;

/// Families shorter than this (in letters) are not used: `117088_m` is not a family of `_m`.
const MIN_FAMILY_LETTERS: usize = 6;

/// The family of a lowercase stem, if it is specific enough to match by.
fn family(stem: &str) -> Option<String> {
    let family: String = stem.chars().filter(|c| !c.is_ascii_digit()).collect();
    (family.chars().filter(|c| c.is_ascii_alphabetic()).count() >= MIN_FAMILY_LETTERS)
        .then_some(family)
}

impl SoundIndex {
    /// Index every FSB and FEV among `names` (resource name and type, as `index_dao_with_names`
    /// returns them). Banks that fail to parse are skipped.
    pub fn build(rm: &ResMan, names: &[(String, u16)]) -> SoundIndex {
        let start = Instant::now();
        let fsb = filetype::from_extension("fsb");
        let fev = filetype::from_extension("fev");
        let master_categories = fev
            .and_then(|ty| rm.get("audio_categories", ty).ok())
            .and_then(|data| FevFile::parse(&data).ok())
            .map(|f| f.root_category);
        let mut index = SoundIndex {
            master_categories,
            ..Default::default()
        };
        // Bank name, then the bank's samples by stem: the names the FEV waveform references
        // must be matched to. Built first, so the events can be linked in a second pass.
        let mut banks: HashMap<String, HashMap<String, String>> = HashMap::default();
        for (name, ty) in names {
            if Some(*ty) != fsb {
                continue;
            }
            index.stats.banks += 1;
            let Ok(mut resource) = rm.open(name, *ty) else {
                continue;
            };
            let Ok(bank) = FsbTable::read_from(resource.as_mut()) else {
                continue;
            };
            let mut exact = HashMap::default();
            for sample in bank.samples() {
                if sample.name.is_empty() {
                    continue;
                }
                index.stats.named_samples += 1;
                let wave = WaveRef {
                    bank: name.clone(),
                    wave: sample.name.clone(),
                };
                for key in sample_keys(&sample.name) {
                    index.samples.entry(key).or_insert_with(|| wave.clone());
                }
                let lower = sample.name.to_ascii_lowercase();
                if let Some(family) = family(stem(&lower)) {
                    index.families.entry(family).or_insert_with(|| wave.clone());
                }
                exact.insert(
                    stem(&sample.name.to_ascii_lowercase()).to_string(),
                    sample.name.clone(),
                );
            }
            banks.insert(name.clone(), exact);
        }
        index.banks = banks;
        for (name, ty) in names {
            if Some(*ty) != fev {
                continue;
            }
            let Ok(data) = rm.get(name, *ty) else {
                continue;
            };
            let Ok(file) = FevFile::parse(&data) else {
                continue;
            };
            index.add_events(name, &file);
        }
        index.stats.elapsed = start.elapsed();
        index
    }

    /// Link the events of one FEV file, `fev` being its resource name. An event plays its first
    /// waveform that is in an installed bank, taking decoded instances before name links. Events
    /// with no such waveform are not indexed. Events are keyed by file and path, as the areas name
    /// them: `global_amb_glo/exterior_ambience/3d_placeables/waterwheel_emitter/amb_waterwheel_lp`.
    fn add_events(&mut self, fev: &str, file: &FevFile) {
        self.add_named_definitions(fev, file);
        for (path, linked) in file.linked_events() {
            self.stats.events += 1;
            let wave = [
                Confidence::Instance,
                Confidence::Exact,
                Confidence::NameMatch,
            ]
            .into_iter()
            .find_map(|level| {
                linked
                    .iter()
                    .filter(|l| l.confidence == level)
                    .find_map(|l| self.exact_sample(&l.wave))
            });
            let Some(wave) = wave else {
                continue;
            };
            self.stats.linked_events += 1;
            self.events
                .entry(format!("{fev}/{path}").to_ascii_lowercase())
                .or_insert(wave);
        }
        self.add_multi_entry_events(fev, file);
    }

    /// Record the events whose sound definition has several entries to choose from (play modes).
    /// The definition is the first of the event's instances that has an installed sample, the
    /// one the event's single wave comes from.
    fn add_multi_entry_events(&mut self, fev: &str, file: &FevFile) {
        let fev_key = fev.to_ascii_lowercase();
        for (path, event) in file.events() {
            let key = format!("{fev}/{path}").to_ascii_lowercase();
            self.mixes.entry(key.clone()).or_insert_with(|| {
                EventMix::from_event(event, &file.root_category, self.master_categories.as_ref())
            });
            if let Some(lines) = &event.all_lines_list {
                // 0x5ba7bc searches these in order; it compares each list entry against the line
                // before accepting a generic event (0x5ba8dc). All four may exist in the same bank.
                const GENERIC: [&str; 4] = [
                    "vo/voconversation",
                    "vo/voambient",
                    "vo/voambient_ss",
                    "vo/vonarration",
                ];
                if let Some(rank) = GENERIC.iter().position(|p| path.eq_ignore_ascii_case(p)) {
                    let mix = &self.mixes[&key];
                    let entries = self.voice_mixes.entry(fev_key.clone()).or_default();
                    for stem in lines
                        .split(';')
                        .filter(|s| s.ends_with("_m") || s.ends_with("_f"))
                    {
                        let entry = entries
                            .entry(stem.to_ascii_lowercase())
                            .or_insert_with(|| (rank, mix.clone()));
                        if rank < entry.0 {
                            *entry = (rank, mix.clone());
                        }
                    }
                }
            }
            if !self.events.contains_key(&key) {
                continue;
            }
            let Some(&index) = event.definitions.iter().find(|&&i| {
                file.sound_definitions[i]
                    .waves
                    .iter()
                    .any(|w| self.exact_sample(w).is_some())
            }) else {
                continue;
            };
            if let Some(template) = file
                .templates
                .get(file.sound_definitions[index].template as usize)
            {
                let (min, max, most) = template.spawn();
                self.spawns.entry(key.clone()).or_insert((min, max, most));
                if file.sound_definitions[index].entries.len() == 1
                    && (template.volume() != 1.0
                        || template.volume_random_min() != 1.0
                        || template.pitch() != (0.0, 0.0))
                {
                    self.single_templates.insert(key.clone(), template.clone());
                }
            }
            if self.multi.contains_key(&key) {
                continue;
            }
            let def_key = (fev_key.clone(), index);
            if !self.plays.contains_key(&def_key) {
                let def = &file.sound_definitions[index];
                let Some(template) = file.templates.get(def.template as usize) else {
                    continue;
                };
                let installed = |w: &WaveRef| self.exact_sample(w);
                let Some(play) = DefPlay::build(template, &def.entries, &installed) else {
                    continue;
                };
                self.plays.insert(def_key.clone(), Rc::new(play));
            }
            if self.plays.contains_key(&def_key) {
                self.multi.insert(key, def_key);
            }
        }
    }

    /// The multi-entry sound definition the event `name` plays, if it has one: its key (for the
    /// play state) and the definition. Names are matched as [`SoundIndex::resolve`] does.
    pub fn multi_event(&self, name: &str) -> Option<(DefKey, Rc<DefPlay>)> {
        let key = name.replace('\\', "/").to_ascii_lowercase();
        let def_key = self.multi.get(&key)?;
        Some((def_key.clone(), self.plays.get(def_key)?.clone()))
    }

    /// The spawn time range in ms (`min`, `max`) of the event `name`, when its sound definition spawns its sample at
    /// intervals: a range that reaches [`SPAWN_INTERVAL_MS`]. The template's first two
    /// spawn words give the lower and upper bounds in milliseconds.
    pub fn spawn_range(&self, name: &str) -> Option<(u32, u32)> {
        self.spawn_spec(name)
            .filter(|&(_, max, _)| max >= SPAWN_INTERVAL_MS)
            .map(|(min, max, _)| (min, max))
    }

    /// The most samples of the event `name` that sound at once (the template's word 3, "most spawned"): 0 for no
    /// limit. A new spawn past it takes the oldest of them off (pass 662; the scheduler is not traced, the word's
    /// meaning is read from the FEV format and the name the editor gives it).
    pub fn spawn_limit(&self, name: &str) -> u32 {
        self.spawn_spec(name).map_or(0, |(_, _, most)| most)
    }

    fn spawn_spec(&self, name: &str) -> Option<(u32, u32, u32)> {
        let key = name.replace('\\', "/").to_ascii_lowercase();
        self.spawns.get(&key).copied()
    }

    /// Record the top-level sound definitions named after a voice line (`/280639_m`) with the
    /// samples they play that are installed.
    fn add_named_definitions(&mut self, fev: &str, file: &FevFile) {
        for def in &file.sound_definitions {
            let Some(stem) = def.name.strip_prefix('/') else {
                continue;
            };
            if stem.contains('/') || !soundset::VOICE_SUFFIXES.iter().any(|s| stem.ends_with(s)) {
                continue;
            }
            let waves: Vec<WaveRef> = def
                .waves
                .iter()
                .filter_map(|w| self.exact_sample(w))
                .collect();
            if !waves.is_empty() {
                self.named
                    .entry((fev.to_ascii_lowercase(), stem.to_ascii_lowercase()))
                    .or_insert(waves);
            }
        }
    }

    /// 0x5ba7bc first tries the named event, then the four programmer-voice events at 0xbf9820
    /// in order, testing each generic event’s all_lines_list for the requested stem.
    fn voice_event(
        &self,
        bank: &str,
        strref: u32,
        female: bool,
    ) -> Option<(EventMix, Vec<WaveRef>)> {
        let bank = bank.to_ascii_lowercase();
        soundset::voice_stems_for(strref, female)
            .into_iter()
            // 0x7f2c2c consults the female event only for a female player.
            .take(if female { 2 } else { 1 })
            .find_map(|stem| {
                let mix = self
                    .mixes
                    .get(&format!("{bank}/vo/{stem}"))
                    .cloned()
                    .or_else(|| {
                        self.voice_mixes
                            .get(&bank)?
                            .get(&stem)
                            .map(|(_, mix)| mix.clone())
                    })?;
                Some((mix, stem))
            })
            .and_then(|(mix, stem)| Some((mix, self.waves_for_stem(&bank, &stem)?)))
    }

    fn waves_for_stem(&self, bank: &str, stem: &str) -> Option<Vec<WaveRef>> {
        if let Some(wave) = self.sample_in_bank(bank, stem) {
            return Some(vec![wave]);
        }
        self.named
            .get(&(bank.to_string(), stem.to_string()))
            .cloned()
    }

    #[cfg(test)]
    pub(crate) fn voice_event_known(&self, bank: &str, str_ref: u32, female: bool) -> bool {
        self.voice_event(bank, str_ref, female).is_some()
    }

    /// The samples of the voice line `str_ref` in bank `bank`: the sample named after the line, or
    /// the samples of the definition named after it. Empty when the bank has neither. The first
    /// suffix that has one wins (see [`soundset::VOICE_SUFFIXES`]).
    /// The voice samples for a player character of the given gender: a female
    /// player gets the `_f` sample when there is one (verified 0x7f2c2c, see
    /// [`soundset::VOICE_SUFFIXES`]).
    #[cfg(test)]
    pub(crate) fn voice_waves_for(
        &self,
        bank: &str,
        str_ref: u32,
        female_player: bool,
    ) -> Vec<WaveRef> {
        let bank_key = bank.to_ascii_lowercase();
        soundset::voice_stems_for(str_ref, female_player)
            .into_iter()
            .find_map(|stem| self.waves_for_stem(&bank_key, &stem))
            .unwrap_or_default()
    }

    /// The sample a waveform reference names, with its exact name in the installed bank.
    pub(crate) fn exact_sample(&self, wave: &WaveRef) -> Option<WaveRef> {
        let bank = self.banks.get(&wave.bank)?;
        let name = wave.wave.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
        let sample_stem = stem(&name);
        let exact = bank.get(sample_stem).or_else(|| {
            // FSB4 can cut the WAV extension short when the stem fits within the name field.
            if sample_stem.len() >= SAMPLE_NAME_BYTES || name.len() <= SAMPLE_NAME_BYTES {
                return None;
            }
            bank.get(name.get(..SAMPLE_NAME_BYTES)?)
        })?;
        Some(WaveRef {
            bank: wave.bank.clone(),
            wave: exact.clone(),
        })
    }

    /// The banks that hold a sample whose stem is `stem`, other than `bank` (the conversation sweep asks where a
    /// line's voice-over went when its own bank lacks it).
    #[cfg(test)]
    pub(crate) fn banks_with_stem(&self, stem: &str, bank: &str) -> Vec<&str> {
        let stem = stem.to_ascii_lowercase();
        let mut found: Vec<&str> = self
            .banks
            .iter()
            .filter(|(b, samples)| b.as_str() != bank && samples.contains_key(&stem))
            .map(|(b, _)| b.as_str())
            .collect();
        found.sort_unstable();
        found
    }

    /// The sample stems of bank `bank`, sorted (the conversation sweep lists what a bank holds).
    #[cfg(test)]
    pub(crate) fn bank_stems(&self, bank: &str) -> Vec<&str> {
        let mut stems: Vec<&str> = self
            .banks
            .get(bank)
            .map(|b| b.keys().map(String::as_str).collect())
            .unwrap_or_default();
        stems.sort_unstable();
        stems
    }

    /// Whether the install has a voice bank with this name.
    #[cfg(test)]
    pub(crate) fn has_bank(&self, bank: &str) -> bool {
        self.banks.contains_key(bank)
    }

    /// The sample of bank `bank` whose stem (no folder or extension, any case) is `stem`.
    pub(crate) fn sample_in_bank(&self, bank: &str, stem: &str) -> Option<WaveRef> {
        let exact = self.banks.get(bank)?.get(&stem.to_ascii_lowercase())?;
        Some(WaveRef {
            bank: bank.to_string(),
            wave: exact.clone(),
        })
    }

    /// The waveform a name plays: an event path first, then a sample name.
    pub fn resolve(&self, name: &str) -> Option<WaveRef> {
        let key = name.replace('\\', "/").to_ascii_lowercase();
        let leaf = stem(&key);
        self.events
            .get(&key)
            .or_else(|| self.samples.get(&key))
            .or_else(|| self.samples.get(leaf))
            .or_else(|| self.families.get(&family(leaf)?))
            .cloned()
    }

    /// The waveform of an event path only.
    #[cfg(test)]
    pub fn event(&self, path: &str) -> Option<WaveRef> {
        self.events.get(&path.to_ascii_lowercase()).cloned()
    }
}

/// The lookup keys of a sample: its name, and its name without folder and extension.
fn sample_keys(name: &str) -> Vec<String> {
    let lower = name.to_ascii_lowercase();
    let stem = stem(&lower).to_string();
    if stem == lower {
        vec![lower]
    } else {
        vec![lower, stem]
    }
}

/// The last path component without its `.wav` extension. The input is lowercase.
fn stem(name: &str) -> &str {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    base.strip_suffix(".wav").unwrap_or(base)
}

/// One ambient sound entry of the current area (`SoundList`): what it plays, where, and whether it
/// is on. `ActivateSoundByTag` switches the entries by their tag.
struct AmbientEntry {
    tag: String,
    sound: String,
    emitter: Emitter,
    distance_scale: f32,
    gain: f32,
    /// The playback pitch multiplier of its `Pitch` field (see [`pitch_multiplier`]).
    pitch: f32,
    /// Placement override for FMOD's fade-out property, or the event default once resolved.
    fade_out_ms: Option<u32>,
    /// The entry is on: its `Active` field, or as set by `ActivateSoundByTag`.
    active: bool,
    /// The latest voice started for this entry.
    voice: Option<VoiceId>,
    /// The engine's update could not start it (no sample, or a silent pick): it is not tried again each frame.
    unplayable: bool,
    /// The audio zone (index in `AppAudio::zones`) whose `SoundList` this entry is from. None for an entry of the area's own
    /// list.
    zone: Option<usize>,
    /// The entry's zone has no party in it: it does not play, whatever its `Active` (6,249 of the 6,403 zone entries are
    /// on, 154 off for a script to switch).
    held: bool,
    /// The countdown to the next spawn of its sample, while it spawns at intervals (see [`SoundIndex::spawn_range`]).
    spawn: Option<SpawnClock>,
    /// The voices its spawns started, oldest first, kept up to the event's limit ([`SoundIndex::spawn_limit`]).
    spawned: Vec<VoiceId>,
    short_spawns: Option<ShortSpawns>,
    /// Voices still fading after a stop. A restart of the placed event replaces them.
    releasing: Vec<VoiceId>,
}

impl AmbientEntry {
    /// Stop the entire placed event. The most recent voice can also be in the spawn list.
    fn stop(&mut self, commands: &Commands, fade: bool) -> usize {
        self.spawn = None;
        if !fade {
            for voice in self.releasing.drain(..) {
                commands.stop(voice);
            }
        }
        let fade_out_ms = if fade {
            self.fade_out_ms.unwrap_or(0)
        } else {
            0
        };
        let latest = self.voice.take();
        let short = self.short_spawns.take().into_iter().flat_map(|s| s.playing);
        let voices = self
            .spawned
            .drain(..)
            .chain(
                short
                    .filter(VoicePlayback::is_playing)
                    .map(|voice| voice.id),
            )
            .filter(|&voice| Some(voice) != latest)
            .chain(latest);
        let mut stopped = 0;
        for voice in voices {
            commands.release(voice, fade_out_ms);
            if fade_out_ms != 0 {
                self.releasing.push(voice);
            }
            stopped += 1;
        }
        stopped
    }
}

struct ShortSpawns {
    clock: SpawnClock,
    limit: usize,
    playing: Vec<VoicePlayback>,
}

/// The time to the next spawn of an ambient entry's sample, and the range the next gap is drawn from.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SpawnClock {
    left: f32,
    min_ms: u32,
    max_ms: u32,
}

impl SpawnClock {
    /// Move the clock on by `dt` seconds: true when a spawn is due, with the next gap drawn from the range
    /// (`rand` gives a number in 0 to 1).
    fn tick(&mut self, dt: f32, rand: f32) -> bool {
        self.left -= dt;
        if self.left > 0.0 {
            return false;
        }
        let span = self.max_ms.saturating_sub(self.min_ms) as f32;
        self.left = (self.min_ms as f32 + span * rand) / 1000.0;
        true
    }
}

/// An area offset adds to FMOD property 3 (normalized pitch), which the native
/// property reader writes at record +8 (0x5be985) and the area adds at 0x7c23d0.
fn pitch_multiplier(pitch: f32) -> f32 {
    (4.0 * pitch).exp2()
}

/// CCSoundObject scales an existing gain by a nonpositive dB offset. A result
/// at or below -60 dB is silent (0x7c23d0).
fn placed_gain(db: f32) -> f32 {
    let gain = 10_f32.powf(db.min(0.0) / 20.0);
    if gain <= 0.001 {
        0.0
    } else {
        gain
    }
}

/// The cone of a `SoundList` entry: `ConeInside` and `ConeOutside` are the full angles in degrees (360 both, the usual
/// value, is no cone) and `ConeVolume` attenuates the outside gain in dB. The axis is the entry's orientation applied
/// to +Y, the engine's forward (`dragonage::facing::forward`). The cone is applied as OpenAL does (GUESSED: the exe's
/// `CCSoundObject` hands the fields to the sound event, pass 603, and the FMOD cone model was not read).
fn sound_cone(
    orientation: [f32; 4],
    inside: f32,
    outside: f32,
    volume: f32,
) -> Option<media::mixer::Cone> {
    if inside >= 360.0 || (inside <= 0.0 && outside <= 0.0) {
        return None;
    }
    Some(media::mixer::Cone {
        axis: dragonage::facing::forward(orientation),
        inside_deg: inside,
        outside_deg: outside,
        outside_gain: placed_gain(volume),
    })
}

/// The ambient entry of a `SoundList` struct of an ARE. None when it names no sound. Off when its
/// `Active` field is 0; the volume is in dB.
fn ambient_entry(entry: &aurora::gff3::Struct<'_>) -> Option<AmbientEntry> {
    let sound = entry.get_string("Sound").ok().flatten()?;
    let coord = |label: &str| entry.get_double(label).ok().flatten().unwrap_or(0.0) as f32;
    Some(placed_ambient(AmbientPlacement {
        tag: entry.get_string("Tag").ok().flatten().unwrap_or_default(),
        sound,
        position: [coord("XPosition"), coord("YPosition"), coord("ZPosition")],
        orientation: [
            coord("XOrientation"),
            coord("YOrientation"),
            coord("ZOrientation"),
            entry
                .get_double("WOrientation")
                .ok()
                .flatten()
                .map_or(1.0, |w| w as f32),
        ],
        distance: entry
            .get_double("MaxDistanceMult")
            .ok()
            .flatten()
            .unwrap_or(1.0) as f32,
        cone: [
            coord("ConeInside"),
            coord("ConeOutside"),
            coord("ConeVolume"),
        ],
        gain_db: coord("Volume"),
        pitch: coord("Pitch"),
        fade_out_ms: entry.get_sint("FadeOut").ok().flatten().unwrap_or(0).max(0) as u32,
        active: entry.get_sint("Active").ok().flatten().unwrap_or(0) != 0,
    }))
}

struct AmbientPlacement {
    tag: String,
    sound: String,
    position: [f32; 3],
    orientation: [f32; 4],
    distance: f32,
    cone: [f32; 3],
    gain_db: f32,
    pitch: f32,
    fade_out_ms: u32,
    active: bool,
}

fn saved_ambient_entry(entry: &Value) -> Option<AmbientEntry> {
    let entry = zones::saved_record(entry)?;
    // `SAVEGAME_SOUNDOBJECT` stores its own placed properties under labels 16900–16919.
    let [x, y, z, ox, oy, oz, ow, gain_db, pitch] = [
        16903, 16904, 16905, 16906, 16907, 16908, 16909, 16910, 16911,
    ]
    .map(|label| zones::saved_float(entry, label).unwrap_or(0.0));
    Some(placed_ambient(AmbientPlacement {
        tag: zones::saved_text(entry, 16900)
            .unwrap_or_default()
            .to_owned(),
        sound: zones::saved_text(entry, 16902)?.to_owned(),
        position: [x, y, z],
        orientation: [ox, oy, oz, ow],
        distance: zones::saved_float(entry, 16914).unwrap_or(1.0),
        cone: [16915, 16916, 16917].map(|label| zones::saved_float(entry, label).unwrap_or(0.0)),
        gain_db,
        pitch,
        fade_out_ms: zones::saved_int(entry, 16913).unwrap_or_default().max(0) as u32,
        active: zones::saved_int(entry, 16901).unwrap_or_default() != 0,
    }))
}

fn placed_ambient(data: AmbientPlacement) -> AmbientEntry {
    let has_overrides = data.distance > 0.0;
    let distance = if has_overrides { data.distance } else { 1.0 };
    let [cone_inside, cone_outside, cone_volume] = data.cone;
    AmbientEntry {
        tag: data.tag,
        sound: data.sound,
        emitter: Emitter {
            position: data.position,
            // `0x7c23d0` multiplies both distances by MaxDistanceMult.
            min_distance: AMBIENT_MIN_DISTANCE * distance,
            max_distance: AMBIENT_MAX_DISTANCE * distance,
            cone: has_overrides
                .then(|| sound_cone(data.orientation, cone_inside, cone_outside, cone_volume))
                .flatten(),
        },
        distance_scale: distance,
        gain: if has_overrides {
            placed_gain(data.gain_db)
        } else {
            1.0
        },
        pitch: if has_overrides {
            pitch_multiplier(data.pitch)
        } else {
            1.0
        },
        // CCSoundObject copies this value into FMOD event property 37 when a placement applies
        // overrides (0x7c2623, 0x5beda7). A missing field supplies zero in the retail loader.
        fade_out_ms: has_overrides.then_some(data.fade_out_ms),
        active: data.active,
        voice: None,
        unplayable: false,
        zone: None,
        held: false,
        spawn: None,
        spawned: Vec::new(),
        short_spawns: None,
        releasing: Vec::new(),
    }
}

/// Whether a sound object loops until it is stopped. An entry that is on loops: the engine's update
/// (0x7c2150) starts an Active entry whenever it is not playing, so an on entry is a loop by
/// construction. Off entries loop when their sample is a `_lp` loop. That name rule is a guess:
/// the FEV event's loop mode is not in its flags, its templates or the FSB sample flags (pass 612).
fn sound_object_loops(entry: &AmbientEntry) -> bool {
    entry.active || entry.sound.to_ascii_lowercase().contains("_lp")
}

/// Whether the engine's update (0x7c2150) starts this entry: it is on and not playing. The update
/// runs every frame, so a stopped entry that is on starts again on the next one.
fn needs_restart(entry: &AmbientEntry) -> bool {
    entry.active
        && !entry.held
        && entry.voice.is_none()
        && entry.spawn.is_none()
        && entry.short_spawns.is_none()
        && !entry.unplayable
}

/// Set the entries whose tag is `tag` (any case) to `active`. An empty tag matches nothing. Returns
/// the indexes of the entries whose state changed.
fn set_ambient_tag(entries: &mut [AmbientEntry], tag: &str, active: bool) -> Vec<usize> {
    if tag.is_empty() {
        return Vec::new();
    }
    let mut changed = Vec::new();
    for (i, entry) in entries.iter_mut().enumerate() {
        if entry.tag.eq_ignore_ascii_case(tag) && entry.active != active {
            entry.active = active;
            changed.push(i);
        }
    }
    changed
}

/// Voices kept per sound name, for StopSound. Older ones are finished or left to play out.
const MAX_VOICES_PER_NAME: usize = 8;

/// Sound, music and ambience on the mixer. Owns the output device when there is one.
pub struct AppAudio {
    path_clock: f32,
    rm: Arc<ResMan>,
    names: Arc<Vec<(String, u16)>>,
    /// Whether the player character is female (picks the `_f` voice samples).
    female_player: bool,
    index: Option<SoundIndex>,
    commands: Commands,
    /// The gains from the config, before the Options screen's settings.
    base_gains: BusGains,
    /// The Options screen's audio settings the buses were last set to.
    applied_options: AudioOptions,
    /// UI sound by sound type (`sound_gui`), read on the first UI sound.
    gui_sounds: Option<HashMap<i32, String>>,
    /// The voices of each UI sound type still playing, for `StopGUISound`.
    gui_voices: HashMap<i32, Vec<VoiceId>>,
    device: Option<AudioDevice>,
    capture: Option<PcmCapture>,
    sounds: SoundBank,
    loaded: HashSet<String>,
    /// The loaded banks, least recently played first (see [`BANK_BUDGET`]).
    bank_order: Vec<String>,
    /// Voices by the name they were started under, for StopSound.
    named: HashMap<String, Vec<VoiceId>>,
    /// Voices started by each cutscene playback, separate from all other sounds.
    cutscene_voices: HashMap<u64, Vec<VoiceId>>,
    /// The stinger voice playing, if any.
    stinger: Option<VoiceId>,
    /// The death trail voice playing, if any.
    death_trail: Option<VoiceId>,
    /// What each multi-entry sound definition played last (play modes).
    pick_state: HashMap<DefKey, PickState>,
    /// The music playing, by the name it was asked for. During a crossfade, this is the incoming
    /// track.
    music: Option<(String, VoiceId)>,
    /// The last front-end music request. Missing menu assets must not be reopened every frame.
    frontend_music: Option<&'static str>,
    /// The crossfade in progress, if any.
    fade: Option<Crossfade>,
    /// The combat layer of the music playing, if the music is intensified.
    layer: Option<Layer>,
    /// The last `SetMusicIntensity` level was above 0.
    script_intensity: i32,
    /// The event's `music_state` parameter comes from scripts and music zones. The original
    /// stores the target at music object +0x8c (`0x5b6cd0`) and sends it to the event (`0x5b6df0`)
    /// once the delay at +0x88 expires. The main track follows its authored audible regions.
    music_state: Option<f32>,
    /// The current main event still exists while its parameter sits outside a sound instance.
    main_paused_by_state: bool,
    /// The party is in a fight (`World::party_in_combat`): the engine plays the combat layer.
    engine_combat: bool,
    /// Foreground dialogue or a cutscene suppresses the world combat layer.
    foreground_scene: bool,
    /// The whole party was down at the last frame (the death theme plays).
    party_down: bool,
    /// Gain of the main and combat tracks while the party is down: 1 normally, 0 on death. Moves
    /// over [`MUSIC_FADE_SECONDS`].
    death_gain: f32,
    /// Track of each music preset. Built with the sound index.
    music_index: Option<MusicIndex>,
    /// When the crossfade last moved, for the time between two frames.
    last_tick: Instant,
    /// The area's ambient sound entries, on or off (see [`AmbientEntry`]).
    ambient: Vec<AmbientEntry>,
    /// The area's audio triggers (see `zones`).
    zones: Vec<Zone>,
    /// The area's own `ReverbPreset`, which holds where no zone names one.
    area_reverb: String,
    /// The reverbs of `master_reverb.fev` by lower-case name, read on first use.
    reverb_table: Option<HashMap<String, ReverbParams>>,
    /// A music zone's state waiting for its delay: seconds left and the state (see `zones::MusicZone`).
    music_zone_state: Option<(f32, i32)>,
    /// The preset the mixer's reverb is set to now (empty for none).
    reverb_now: String,
    authored_reverb: Option<ReverbParams>,
    reverb_sent: Option<ReverbParams>,
    room_probe: acoustics::RoomProbe,
    geometry_reverb: bool,
    /// Sound set tables by set name (`sse_<set>.gda`), None when the install has no such table.
    sets: HashMap<String, Option<Rc<Vec<SetEntry>>>>,
    /// Sound set entries waiting for their delay to run out.
    /// The voice-over of the conversation line playing, if any.
    line_voice: Option<VoiceId>,
    line_speaker: Option<nwscript::ObjectId>,
    line_sample: Option<(String, u32)>,
    /// Each ambient speaker owns its sound handle (0x6fe6ab), independent of the modal line.
    bark_voices: HashMap<nwscript::ObjectId, BarkVoice>,
    barks_paused: bool,
    /// The original sound manager counts three ambient VO categories once per update (0x5bd880).
    ambient_voice_limit: i32,
    /// `sound_settings` row 0 "Stealth Ducking" in dB (-12 in the install): a stealthy creature's footsteps play this much quieter.
    stealth_ducking_db: f32,
    /// `sound_settings` row 14: the 3D rolloff distances of a cutscene's sounds are multiplied by this (1.8).
    cutscene_radius: f32,
    listener_balance: f32,
    ambient_voice_count: usize,
    counted_voices: HashMap<VoiceId, f32>,
    /// Seconds of that voice-over left, from its sample's length (see [`AppAudio::line_voice_playing`]).
    line_voice_left: f32,
    /// The voice-over just ran out and the talk has not been told (see [`AppAudio::take_line_voice_end`]).
    line_voice_ended: bool,
    /// State of the xorshift generator that picks the variant of a sound set entry. Not the
    /// script's generator: the game's random numbers do not depend on what sounds.
    rng: u64,
    video_muted: bool,
    warned: HashSet<String>,
}

/// The combat layer waits during a foreground scene, even when a script left its intensity set.
fn combat_layer_target(foreground_scene: bool, engine_combat: bool, intensity: i32) -> f32 {
    if foreground_scene { 0.0 } else if engine_combat { 1.0 } else { intensity_mix(intensity) }
}

impl AppAudio {
    /// Open the default output device. Without one (or when it fails, with the reason printed)
    /// the app runs silent.
    pub fn open(rm: Arc<ResMan>, names: Arc<Vec<(String, u16)>>, gains: BusGains) -> AppAudio {
        let device = match AudioDevice::open_with(crate::options_file::flag(
            "AudioOptions.UseStereoSound",
            false,
        )) {
            Ok(device) => Some(device),
            Err(e) => {
                eprintln!("audio: {e}; running without sound");
                None
            }
        };
        let commands = match &device {
            Some(device) => device.commands(),
            None => command_channel().0,
        };
        AppAudio::new(rm, names, commands, device, gains)
    }

    /// No output. The commands go to the returned receiver, which an offline run can mix into a
    /// [`media::mixer::Mixer`]. Dropping the receiver makes the app silent.
    pub fn offline(
        rm: Arc<ResMan>,
        names: Arc<Vec<(String, u16)>>,
        gains: BusGains,
    ) -> (AppAudio, Receiver<Command>) {
        let (commands, rx) = command_channel();
        (AppAudio::new(rm, names, commands, None, gains), rx)
    }

    pub fn capture(
        rm: Arc<ResMan>,
        names: Arc<Vec<(String, u16)>>,
        gains: BusGains,
        path: &Path,
    ) -> std::io::Result<AppAudio> {
        let (mut audio, commands) = Self::offline(rm, names, gains);
        audio.rng = 1;
        audio.capture = Some(PcmCapture::open(path, commands)?);
        Ok(audio)
    }

    fn new(
        rm: Arc<ResMan>,
        names: Arc<Vec<(String, u16)>>,
        commands: Commands,
        device: Option<AudioDevice>,
        gains: BusGains,
    ) -> AppAudio {
        gains.apply(&commands);
        if viewer::features::ROOM_SOUND.on() || viewer::features::OCCLUSION.on() {
            commands.track_emitters();
        }
        let settings = filetype::from_extension("gda")
            .and_then(|ty| rm.get("sound_settings", ty).ok())
            .and_then(|bytes| aurora::gda::Table::from_gda(&bytes).ok());
        let setting = |id, default| {
            settings
                .as_ref()
                .and_then(|t| t.find_row("ID", id))
                .map_or(default, |row| row.float("Value"))
        };
        let ambient_voice_limit = setting("1", -1.0) as i32;
        let listener_balance = setting("17", 1.0);
        let stealth_ducking_db = setting("0", 0.0);
        let cutscene_radius = setting("14", 1.0);
        AppAudio {
            rm,
            path_clock: 0.,
            names,
            index: None,
            sounds: SoundBank::new(commands.clone()),
            commands,
            base_gains: gains,
            applied_options: AudioOptions::NONE,
            gui_sounds: None,
            gui_voices: HashMap::default(),
            device,
            capture: None,
            loaded: HashSet::default(),
            bank_order: Vec::new(),
            named: HashMap::default(),
            cutscene_voices: HashMap::default(),
            pick_state: HashMap::default(),
            stinger: None,
            death_trail: None,
            music: None,
            frontend_music: None,
            fade: None,
            layer: None,
            script_intensity: 0,
            music_state: None,
            main_paused_by_state: false,
            engine_combat: false,
            foreground_scene: false,
            party_down: false,
            death_gain: 1.0,
            music_index: None,
            last_tick: Instant::now(),
            ambient: Vec::new(),
            zones: Vec::new(),
            area_reverb: String::new(),
            reverb_table: None,
            reverb_now: String::new(),
            authored_reverb: None,
            reverb_sent: None,
            room_probe: acoustics::RoomProbe::default(),
            geometry_reverb: crate::options_file::flag(crate::options_file::DYNAMIC_REVERB, false),
            music_zone_state: None,
            sets: HashMap::default(),
            line_voice: None,
            line_speaker: None,
            line_sample: None,
            bark_voices: HashMap::default(),
            barks_paused: false,
            ambient_voice_limit,
            stealth_ducking_db,
            cutscene_radius,
            listener_balance,
            ambient_voice_count: 0,
            counted_voices: HashMap::default(),
            line_voice_left: 0.0,
            line_voice_ended: false,
            female_player: false,
            rng: seed(),
            video_muted: false,
            warned: HashSet::default(),
        }
    }

    /// Keep the output device and user levels while dropping the old campaign's voices, banks and lookup caches.
    pub fn change_resources(&mut self, rm: Arc<ResMan>, names: &[(String, u16)]) {
        self.commands.stop_all();
        self.commands.set_reverb(None);
        self.set_video_mute(false);
        let options = self.applied_options;
        *self = Self::new(
            rm,
            Arc::new(names.to_vec()),
            self.commands.clone(),
            self.device.take(),
            self.base_gains,
        );
        self.apply_options_from(options);
    }

    /// End all gameplay audio before the same mixer starts the front-end soundtrack. Paused
    /// voices and sounds already fading out still belong to the world that started them.
    pub fn leave_world(&mut self) {
        self.commands.stop_all();
        self.stop_ambient();
        self.set_video_mute(false);
        self.gui_voices.clear();
        self.named.clear();
        self.cutscene_voices.clear();
        self.stinger = None;
        self.death_trail = None;
        self.music = None;
        self.frontend_music = None;
        self.fade = None;
        self.layer = None;
        self.script_intensity = 0;
        self.music_state = None;
        self.main_paused_by_state = false;
        self.engine_combat = false;
        self.foreground_scene = false;
        self.party_down = false;
        self.death_gain = 1.0;
        self.line_voice = None;
        self.line_speaker = None;
        self.line_sample = None;
        self.line_voice_left = 0.0;
        self.line_voice_ended = false;
        self.bark_voices.clear();
        self.barks_paused = false;
        self.counted_voices.clear();
        self.ambient_voice_count = 0;
    }

    /// The command handle for the output, or None when there is no device to play through.
    pub fn output_commands(&self) -> Option<Commands> {
        self.device.as_ref().map(|_| self.commands.clone())
    }

    /// 0x5d6610 supplies the controlled character's position plus 1.8 metres during ordinary play.
    /// 0x5b6390 interpolates toward the eye by sound_settings row 17. Dialogue, cinematics,
    /// free camera and party selection use the camera position alone.
    pub fn set_listener(&self, camera: &Camera, world: &World) {
        let position = self.listener_position(camera, world);
        self.commands.set_listener(Listener {
            position: position.to_array(),
            forward: camera.forward().to_array(),
            up: Vec3::Z.to_array(),
        });
    }
    fn listener_position(&self, camera: &Camera, world: &World) -> Vec3 {
        let position = match world.game_mode() {
            -1 | 4 | 5 | 6 | 8 | 9 | 12 => camera.eye,
            _ => world
                .party_leader()
                .and_then(|lead| world.object(lead))
                .map_or(camera.eye, |o| {
                    let head = Vec3::from_array(o.position) + Vec3::Z * 1.8;
                    head.lerp(camera.eye, self.listener_balance)
                }),
        };
        position
    }

    /// Mute the buses a movie mutes (music, sound effects, voice), or unmute them.
    pub fn set_video_mute(&mut self, muted: bool) {
        if muted == self.video_muted {
            return;
        }
        self.video_muted = muted;
        for bus in [Bus::Music, Bus::Sfx, Bus::Voice] {
            self.commands.set_bus_muted(bus, muted);
        }
    }

    /// Menu screens have their own music and can request GUI sounds without a world.
    pub fn update_frontend(&mut self, creating: bool, dt: f32) {
        let preset = if creating { CHARGEN_MUSIC } else { MENU_MUSIC };
        if self.frontend_music != Some(preset) {
            self.frontend_music = Some(preset);
            self.music_state = None;
            self.foreground_scene = false;
            self.engine_combat = false;
            self.play_music(preset);
        }
        self.last_tick = Instant::now();
        self.advance_music(dt);
        self.apply_gui();
        self.mix_capture(dt);
    }

    /// Play the requests the scripts made since the last frame, in order.
    pub fn apply(&mut self, requests: Vec<SoundRequest>, world: &World) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        self.apply_elapsed(requests, world, dt);
    }

    pub fn update_frame(
        &mut self,
        requests: Vec<SoundRequest>,
        world: &World,
        camera: &Camera,
        dt: f32,
    ) {
        self.advance_line_voice(dt);
        if self.capture.is_some() {
            self.apply_elapsed(requests, world, dt);
        } else {
            self.apply(requests, world);
        }
        self.set_listener(camera, world);
        use viewer::features::{ROOM_SOUND, OCCLUSION};
        if ROOM_SOUND.on() || OCCLUSION.on() {
            self.path_clock -= dt;
            if self.path_clock <= 0. {
                self.path_clock = 0.075;
                let ear = self.listener_position(camera, world);
                viewer::profile::time("sound paths", || {
                    self.commands.update_paths(|e| {
                        let mut p = Vec3::from(e.position);
                        let d = p.distance(ear);
                        if d < 0.6 || d > e.max_distance.max(1.) {
                            return (1., 0.);
                        }
                        p.z += 0.14;
                        let (gain, loss) = if ROOM_SOUND.on() {
                            world.sound_path(ear.to_array(), p.to_array())
                        } else {
                            (1., 0.)
                        };
                        let blocked = OCCLUSION.on()
                            && world.loaded_area_collision().is_some_and(|c| {
                                c.ray_cast(ear.to_array(), (p - ear).to_array())
                                    .is_some_and(|h| {
                                        h.distance > 0.08 && h.distance + 0.3 < ear.distance(p)
                                    })
                            });
                        if blocked {
                            (gain * 0.64, loss.max(0.81))
                        } else {
                            (gain, loss)
                        }
                    })
                });
            }
        }
        self.mix_capture(dt);
    }

    fn mix_capture(&mut self, dt: f32) {
        if let Some(capture) = &mut self.capture {
            if let Err(err) = capture.mix(dt) {
                eprintln!("audio: cannot write the PCM capture: {err}");
                self.capture = None;
                self.last_tick = Instant::now();
            }
        }
    }

    fn apply_elapsed(&mut self, requests: Vec<SoundRequest>, world: &World, dt: f32) {
        self.foreground_scene = matches!(world.game_mode(), 4 | 5);
        self.engine_combat = world.party_in_combat();
        self.advance_music(dt);
        if let Some(at) = world
            .party_leader()
            .and_then(|id| world.object(id))
            .map(|o| o.position)
        {
            let collision = if self.geometry_reverb {
                world.loaded_area_collision()
            } else {
                None
            };
            self.sync_zones(at, collision, dt);
        }
        self.advance_music_zone(dt);
        self.restart_ambient();
        self.spawn_ambient(dt);
        self.apply_gui();
        for request in requests {
            match request {
                SoundRequest::Play { source, sound } => {
                    self.play_request(world, source, sound, None);
                }
                SoundRequest::PlayAs {
                    source,
                    sound,
                    kind,
                } => {
                    self.play_request(world, source, sound, Some(kind));
                }
                SoundRequest::StopCutscene { owner } => {
                    for id in self.cutscene_voices.remove(&owner).unwrap_or_default() {
                        self.counted_voices.remove(&id);
                        self.commands.stop(id);
                        for voices in self.named.values_mut() {
                            voices.retain(|voice| *voice != id);
                        }
                    }
                }
                SoundRequest::Stop { sound } => {
                    for id in self.named.remove(&sound).unwrap_or_default() {
                        self.counted_voices.remove(&id);
                        self.commands.stop(id);
                    }
                }
                SoundRequest::PlayMusic { music } => self.play_music(&music),
                SoundRequest::StopMusic { music } => {
                    if self.music.as_ref().is_some_and(|(name, _)| *name == music) {
                        self.stop_music();
                    }
                }
                SoundRequest::MusicIntensity { level } => self.set_intensity(level),
                SoundRequest::PlaySet {
                    object,
                    set,
                    entry,
                    chance,
                } => {
                    // The engine rolls (random(100) + 1) / 100 and plays when the chance is not
                    // below it (verified 0x6b5740).
                    let chance = self.set_chance(&set, entry, chance);
                    let roll = (self.random(100) + 1) as f32 / 100.0;
                    if chance >= roll {
                        self.play_set(world, object, &set, entry);
                    }
                }
                SoundRequest::LineVoice {
                    source,
                    bank,
                    str_ref,
                } => {
                    self.play_line(world, source, &bank, str_ref);
                }
                SoundRequest::ActivateByTag { tag, active } => {
                    self.activate_ambient_tag(&tag, active);
                }
                SoundRequest::MusicVolumeState { tag, state } => {
                    self.set_music_zone_state(&tag, state)
                }
                SoundRequest::PlayObject { tag } => self.play_sound_object(&tag),
                SoundRequest::StopObject { tag } => self.stop_sound_object(&tag),
            }
        }
        // The engine's combat layer: the music manager switches to the `combat` theme while the
        // party is in a fight and back to `main` when it is not, on the next frame (the decompile
        // of the update at 0x5bccd0 has no timer; the combat state itself is the scripts').
        self.sync_layer();
        self.sync_death(world.party_wiped());
    }

    fn apply_gui(&mut self) {
        self.apply_options();
        for (sound_type, event) in take_gui_sounds() {
            self.play_gui_sound(sound_type, &event);
        }
        let stops = std::mem::take(&mut *GUI_STOPS.lock().unwrap_or_else(|e| e.into_inner()));
        for sound_type in stops {
            for id in self.gui_voices.remove(&sound_type).unwrap_or_default() {
                self.commands.stop(id);
            }
        }
    }

    /// `PlaySound` and the port's own tagged sounds: the effect bus, the speaker's position. A footstep of a stealthy
    /// creature is ducked by `sound_settings` row 0 and a cutscene's sound carries `x` row 14 further (both read from the
    /// table; that the engine applies them to exactly these sounds is the rows' own comments, GUESSED).
    fn play_request(
        &mut self,
        world: &World,
        source: nwscript::ObjectId,
        sound: String,
        kind: Option<PlayKind>,
    ) {
        let emitter = speaker_emitter(world, source);
        let mut gain = 1.0;
        let mut distance_scale = 1.0;
        match kind {
            Some(PlayKind::Footstep) if world.is_stealthy(source) => {
                gain = 10f32.powf(self.stealth_ducking_db / 20.0);
            }
            Some(PlayKind::Cutscene(_)) => distance_scale = self.cutscene_radius,
            _ => {}
        }
        let played = self.play_event(
            &sound,
            PlayParams {
                bus: category(SourceKind::Effect),
                emitter,
                gain,
                ..Default::default()
            },
            distance_scale,
        );
        audio_log(|| {
            format!(
                "play {sound} from object {source:?}: {}",
                if played.is_some() {
                    "playing"
                } else {
                    "no sample"
                }
            )
        });
        if let Some(id) = played {
            if let Some(PlayKind::Cutscene(owner)) = kind {
                // Only the current playback can subsequently be skipped. Older voices may
                // finish naturally; their tracking is no longer needed.
                self.cutscene_voices.retain(|&other, _| other == owner);
                self.cutscene_voices.entry(owner).or_default().push(id);
            }
            let voices = self.named.entry(sound).or_default();
            voices.push(id);
            if voices.len() > MAX_VOICES_PER_NAME {
                voices.remove(0);
            }
        }
    }

    /// Set the buses to the Options screen's settings, when they changed since the last frame.
    fn apply_options(&mut self) {
        self.apply_options_from(audio_options());
    }

    /// The gain a bus has now: the config's gain with the Options screen's settings applied.
    fn bus_gain(&self, bus: Bus) -> f32 {
        self.base_gains.with_options(self.applied_options).get(bus)
    }

    /// Set the buses to `options` (on top of the config's gains), unless they are already set so.
    fn apply_options_from(&mut self, options: AudioOptions) {
        if options == self.applied_options {
            return;
        }
        self.applied_options = options;
        let gains = self.base_gains.with_options(options);
        audio_log(|| {
            format!(
                "options: bus gains music {:.3} sfx {:.3} voice {:.3}",
                gains.get(Bus::Music),
                gains.get(Bus::Sfx),
                gains.get(Bus::Voice)
            )
        });
        gains.apply(&self.commands);
    }

    /// Play a UI sound: the `sound_gui` row of its type, which names the event to play. The
    /// screens' event argument is not used: the table has one event column, the click.
    fn play_gui_sound(&mut self, sound_type: i32, event: &str) {
        let Some(sound) = self.gui_sound(sound_type) else {
            self.warn_once(
                &format!("gui sound {sound_type}"),
                format!("no UI sound for type {sound_type} (event {event:?})"),
            );
            return;
        };
        audio_log(|| format!("gui sound {sound_type} ({sound}) event {event:?}"));
        if let Some(id) = self.play_name(&sound, category(SourceKind::Ui), false, None, 1.0) {
            let voices = self.gui_voices.entry(sound_type).or_default();
            voices.push(id);
            if voices.len() > MAX_VOICES_PER_NAME {
                voices.remove(0);
            }
        }
    }

    /// The event of UI sound `sound_type`, from `sound_gui`. The table is read on first use.
    fn gui_sound(&mut self, sound_type: i32) -> Option<String> {
        if self.gui_sounds.is_none() {
            let loaded = filetype::from_extension("gda")
                .and_then(|ty| self.rm.get("sound_gui", ty).ok())
                .and_then(|data| parse_gui_sounds(&data).ok())
                .unwrap_or_default();
            self.gui_sounds = Some(loaded);
        }
        self.gui_sounds.as_ref()?.get(&sound_type).cloned()
    }

    /// The memory the sound holds, by category (see `viewer::mem`): the encoded banks, and the
    /// decoded samples kept for replaying.
    pub fn memory_rows(&self) -> Vec<viewer::mem::Row> {
        let payload = self.sounds.bank_bytes();
        vec![
            ("cpu audio banks (tables and payloads)", payload as u64),
            (
                "cpu audio decoded (cache)",
                self.sounds.decoded_bytes() as u64,
            ),
        ]
    }

    /// Start the area's music and its active ambient sound entries. The previous area's
    /// ambience stops. `are` is the ARE resref.
    pub fn enter_area(&mut self, are: &str) {
        self.enter_area_with_saved_audio(are, None);
    }

    pub fn enter_area_with_saved_audio(&mut self, are: &str, saved: Option<&Record>) {
        let leaving_frontend = self.frontend_music.take().is_some();
        self.stop_ambient();
        for (_, voice) in self.bark_voices.drain() {
            self.counted_voices.remove(&voice.id);
            self.commands.stop(voice.id);
        }
        let Some(ty) = filetype::from_extension("are") else {
            return;
        };
        let data = match self.rm.get(are, ty) {
            Ok(data) => data,
            Err(e) => {
                eprintln!("audio: area {are}: {e}");
                return;
            }
        };
        let gff = match Gff3::parse(&data) {
            Ok(gff) => gff,
            Err(e) => {
                eprintln!("audio: area {are}: {e}");
                return;
            }
        };
        let top = gff.top();
        let preset = top
            .get_string("MusicPreset")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty());
        if let Some(preset) = preset {
            let continues = self.music.as_ref().is_some_and(|(name, _)| {
                name.eq_ignore_ascii_case(&preset)
            });
            if !continues {
                self.music_state = Some(0.0);
                self.play_music(&preset);
            }
            self.sync_music_state_gate();
        } else if leaving_frontend {
            self.stop_music();
        }
        self.area_reverb = top
            .get_string("ReverbPreset")
            .ok()
            .flatten()
            .unwrap_or_default();
        if let Some(saved) = saved {
            self.load_saved_ambience(saved);
        } else {
            if let Ok(list) = top.list("SoundList") {
                for ambient in list.iter().filter_map(|entry| ambient_entry(&entry)) {
                    self.add_area_ambient(ambient);
                }
            }
            if let Ok(triggers) = top.list("TriggerList") {
                for (zone, sounds) in triggers
                    .iter()
                    .filter_map(|trigger| zones::read_zone(&trigger))
                {
                    let entries = sounds
                        .iter()
                        .flat_map(|sounds| sounds.iter())
                        .filter_map(|sound| ambient_entry(&sound));
                    self.add_audio_zone(zone, entries);
                }
            }
        }
        self.apply_reverb();
        audio_log(|| {
            let on = self.ambient.iter().filter(|e| e.active).count();
            format!(
                "area {are}: {} ambient entries, {on} on, {} playing",
                self.ambient.len(),
                self.ambient.iter().filter(|e| e.voice.is_some()).count()
            )
        });
    }

    fn load_saved_ambience(&mut self, saved: &Record) {
        for ambient in zones::saved_list(saved, 16019)
            .iter()
            .filter_map(saved_ambient_entry)
        {
            self.add_area_ambient(ambient);
        }
        let triggers: Vec<_> = match saved.get(16012) {
            Some(Value::Struct(table) | Value::Generic(table)) => {
                table.fields().iter().map(|(_, record)| record).collect()
            }
            Some(Value::List(_, records)) => records.iter().collect(),
            _ => Vec::new(),
        };
        for (zone, sounds) in triggers
            .into_iter()
            .filter_map(zones::saved_record)
            .filter_map(zones::read_saved_zone)
        {
            self.add_audio_zone(zone, sounds.iter().filter_map(saved_ambient_entry));
        }
    }

    fn add_area_ambient(&mut self, ambient: AmbientEntry) {
        let index = self.ambient.len();
        let active = ambient.active;
        self.ambient.push(ambient);
        if active {
            self.ambient[index].voice = self.start_ambient(index, true);
        }
    }

    fn add_audio_zone(&mut self, mut zone: Zone, sounds: impl Iterator<Item = AmbientEntry>) {
        // Its placements remain held until the party enters the volume.
        if matches!(zone.kind, ZoneKind::Sounds { .. }) {
            let first = self.ambient.len();
            for mut ambient in sounds {
                ambient.held = true;
                ambient.zone = Some(self.zones.len());
                self.ambient.push(ambient);
            }
            zone.kind = ZoneKind::Sounds {
                first,
                count: self.ambient.len() - first,
            };
        }
        self.zones.push(zone);
    }

    /// Move the party's position into the audio zones: the entries of a type 4 zone start when the party goes in and stop
    /// when it goes out, and the reverb is the one the zones it stands in (else the area) name.
    fn sync_zones(&mut self, at: [f32; 3], collision: Option<&Collision>, dt: f32) {
        for z in 0..self.zones.len() {
            let inside = self.zones[z].volume.contains(at);
            if inside == self.zones[z].inside {
                continue;
            }
            self.zones[z].inside = inside;
            if let ZoneKind::Music(m) = &self.zones[z].kind {
                let (state, delay) = if inside {
                    (m.enter_state, m.enter_delay)
                } else {
                    (m.exit_state, m.exit_delay)
                };
                self.music_zone_state = Some((delay, state));
            }
            let ZoneKind::Sounds { first, count } = self.zones[z].kind else {
                continue;
            };
            for i in first..first + count {
                self.ambient[i].held = !inside;
                if inside {
                    self.ambient[i].unplayable = false;
                    if self.ambient[i].active {
                        self.ambient[i].voice = self.start_ambient(i, true);
                    }
                } else {
                    self.ambient[i].stop(&self.commands, true);
                }
            }
            audio_log(|| {
                format!(
                    "zone {z}: party {} ({count} sound entries)",
                    if inside { "in" } else { "out" }
                )
            });
            if let Some(capture) = &self.capture {
                audio_log(|| {
                    format!(
                        "capture zone {z} inside={inside} frame={}",
                        capture.frames_written
                    )
                });
            }
        }
        if let Some(collision) = collision {
            let indoor_zone =
                acoustics::indoor_preset(zones::reverb_preset(&self.zones, &self.area_reverb));
            self.room_probe.update(collision, at, dt, indoor_zone);
        }
        self.apply_reverb();
    }

    /// Apply the music state requested by a zone crossing once its delay expires. The original
    /// forwards the zone's value through `0x799380` to the same parameter as `SetMusicIntensity`.
    fn advance_music_zone(&mut self, dt: f32) {
        let Some((left, state)) = self.music_zone_state else {
            return;
        };
        if left > dt {
            self.music_zone_state = Some((left - dt, state));
            return;
        }
        self.music_zone_state = None;
        self.set_music_state(state as f32);
        audio_log(|| format!("music_state = {state} (music zone)"));
    }

    /// `SetMusicVolumeStateByTag(tag, state)`: the music zones with the tag take `state` for their entering, and apply
    /// it now when the party stands in one. GUESSED: the exe's body is not read.
    fn set_music_zone_state(&mut self, tag: &str, state: i32) {
        let mut apply = false;
        for z in self.zones.iter_mut().filter(|z| z.tag == tag) {
            if let ZoneKind::Music(m) = &mut z.kind {
                m.enter_state = state;
                apply |= z.inside;
            }
        }
        if apply {
            self.music_zone_state = Some((0.0, state));
        }
        audio_log(|| format!("SetMusicVolumeStateByTag \"{tag}\" {state}"));
    }

    /// Update the authored zone and the effective room response independently.
    fn apply_reverb(&mut self) {
        let want = zones::reverb_preset(&self.zones, &self.area_reverb);
        if want != self.reverb_now {
            let want = want.to_string();
            self.authored_reverb = if want.is_empty() {
                None
            } else {
                self.reverb_params(&want)
            };
            audio_log(|| format!("reverb {want:?}: {:?}", self.authored_reverb));
            if let Some(capture) = &self.capture {
                audio_log(|| format!("capture reverb {want:?} frame={}", capture.frames_written));
            }
            self.reverb_now = want;
        }
        let params = self.room_probe.response(self.authored_reverb);
        if params != self.reverb_sent {
            self.reverb_sent = params;
            self.commands.set_reverb(params);
        }
    }

    /// The reverb a preset name stands for, from `master_reverb.fev` (names compare in any case). None for a name it does
    /// not hold, which is warned about once.
    fn reverb_params(&mut self, name: &str) -> Option<ReverbParams> {
        if self.reverb_table.is_none() {
            let mut table = HashMap::default();
            let file = filetype::from_extension("fev")
                .and_then(|ty| self.rm.get("master_reverb", ty).ok())
                .and_then(|data| FevFile::parse(&data).ok());
            for r in file.iter().flat_map(|f| &f.reverbs) {
                table.insert(r.name.to_ascii_lowercase(), ReverbParams::from_preset(r));
            }
            self.reverb_table = Some(table);
        }
        let found = self
            .reverb_table
            .as_ref()
            .and_then(|t| t.get(&name.to_ascii_lowercase()).copied());
        if found.is_none() {
            self.warn_once(
                &format!("reverb {name}"),
                format!("reverb preset \"{name}\" is not in master_reverb.fev; no reverb"),
            );
        }
        found
    }

    /// `ActivateSoundByTag(tag, active)`: start or stop the area's ambient entries with the tag. An
    /// entry that is already in the state asked for keeps its voice.
    pub(crate) fn activate_ambient_tag(&mut self, tag: &str, active: bool) {
        let changed = set_ambient_tag(&mut self.ambient, tag, active);
        for &i in &changed {
            if active {
                if !self.ambient[i].held {
                    self.ambient[i].voice = self.start_ambient(i, true);
                }
            } else {
                self.ambient[i].stop(&self.commands, true);
            }
        }
        audio_log(|| {
            format!(
                "activate tag \"{tag}\" {}: {} ambient entries changed",
                if active { "on" } else { "off" },
                changed.len()
            )
        });
    }

    /// `PlaySoundObject`: start the area's ambient entries with the tag, whether or not they are on (0x7c20f0 sets the
    /// component's playing byte and does not read its Active byte; pass 603). A voice already playing is restarted.
    /// It loops when [`sound_object_loops`] says so.
    fn play_sound_object(&mut self, tag: &str) {
        let mut started = 0;
        for i in 0..self.ambient.len() {
            if self.ambient[i].tag != tag {
                continue;
            }
            let looping = sound_object_loops(&self.ambient[i]);
            self.ambient[i].voice = self.start_ambient(i, looping);
            started += 1;
        }
        audio_log(|| format!("PlaySoundObject \"{tag}\": {started} ambient entries started"));
    }

    /// Start the ambient entry `i`. A sound whose event spawns at intervals (see [`SoundIndex::spawn_range`]) plays
    /// once now and arms the entry's clock for the next spawn; any other plays looped when `loops`, else once.
    fn start_ambient(&mut self, i: usize, loops: bool) -> Option<VoiceId> {
        self.ambient[i].stop(&self.commands, false);
        let sound = self.ambient[i].sound.clone();
        if self.ambient[i].fade_out_ms.is_none() {
            let path = sound.replace('\\', "/").to_ascii_lowercase();
            let fade_ms = self
                .index()
                .mixes
                .get(&path)
                .map_or(0, |mix| mix.fade_out_ms);
            self.ambient[i].fade_out_ms = Some(fade_ms);
        }
        let spec = self.index().spawn_spec(&sound);
        // The retail windy rooms use a short nonzero gap and a finite cap to sustain
        // independently picked one-shots. They wait for a slot instead of cutting a voice.
        if let Some((min_ms, max_ms, limit)) =
            spec.filter(|&(_, max, limit)| max > 0 && max < SPAWN_INTERVAL_MS && limit > 1)
        {
            let mut clock = SpawnClock {
                left: 0.0,
                min_ms,
                max_ms,
            };
            clock.tick(0.0, self.random(1000) as f32 / 1000.0);
            let voice = self.play_short_ambient_spawn(i);
            let id = voice.as_ref().map(|voice| voice.id);
            self.ambient[i].short_spawns = Some(ShortSpawns {
                clock,
                limit: limit as usize,
                playing: voice.into_iter().collect(),
            });
            return id;
        }
        let range = spec
            .filter(|&(_, max, _)| max >= SPAWN_INTERVAL_MS)
            .map(|(min, max, _)| (min, max));
        self.ambient[i].spawn = range.map(|(min_ms, max_ms)| {
            let mut clock = SpawnClock {
                left: 0.0,
                min_ms,
                max_ms,
            };
            clock.tick(0.0, self.random(1000) as f32 / 1000.0);
            audio_log(|| {
                format!(
                    "ambient \"{sound}\" spawns every {min_ms} to {max_ms} ms, next in {:.1} s",
                    clock.left
                )
            });
            clock
        });
        let voice = self.play_ambient_sample(i, loops && range.is_none());
        if range.is_some() {
            self.ambient[i].spawned.extend(voice);
        }
        voice
    }

    fn play_ambient_sample(&mut self, i: usize, looping: bool) -> Option<VoiceId> {
        let params = self.ambient_params(i, looping);
        let entry = &self.ambient[i];
        let scale = entry.distance_scale;
        let event = entry.sound.clone();
        self.play_event(&event, params, scale)
    }

    fn ambient_params(&self, i: usize, looping: bool) -> PlayParams {
        let entry = &self.ambient[i];
        PlayParams {
            bus: category(SourceKind::Ambient),
            looping,
            emitter: Some(entry.emitter),
            gain: entry.gain,
            pitch: entry.pitch,
            ..Default::default()
        }
    }

    fn play_short_ambient_spawn(&mut self, i: usize) -> Option<VoicePlayback> {
        let mut params = self.ambient_params(i, false);
        let entry = &self.ambient[i];
        let event = entry.sound.clone();
        let scale = entry.distance_scale;
        let path = event.replace('\\', "/").to_ascii_lowercase();
        self.apply_event_mix(&path, &mut params, scale);
        let wave = self.event_sample(&event, &mut params)?;
        self.play_wave_using(&wave, params, SoundBank::play_tracked_sample)
    }

    /// Spawn the samples of the ambient entries whose gap has run out (the entry's clock, see [`SpawnClock`]). Each
    /// spawn plays the sample once over what still sounds of the one before.
    fn spawn_ambient(&mut self, dt: f32) {
        for i in 0..self.ambient.len() {
            if let Some(mut spawns) = self.ambient[i].short_spawns.take() {
                spawns.playing.retain(VoicePlayback::is_playing);
                if spawns.playing.len() < spawns.limit
                    && spawns.clock.tick(dt, self.random(1000) as f32 / 1000.0)
                {
                    let voice = self.play_short_ambient_spawn(i);
                    self.ambient[i].voice = voice.as_ref().map(|voice| voice.id);
                    spawns.playing.extend(voice);
                }
                self.ambient[i].short_spawns = Some(spawns);
                continue;
            }
            let Some(mut clock) = self.ambient[i].spawn else {
                continue;
            };
            let due = clock.tick(dt, self.random(1000) as f32 / 1000.0);
            self.ambient[i].spawn = Some(clock);
            if !due {
                continue;
            }
            let sound = self.ambient[i].sound.clone();
            audio_log(|| format!("ambient \"{sound}\" spawned, next in {:.1} s", clock.left));
            let voice = self.play_ambient_sample(i, false);
            // At most `limit` spawns sound at once: the oldest is cut for a new one (0 is no limit)
            let limit = self.index().spawn_limit(&sound) as usize;
            if let Some(voice) = voice {
                self.ambient[i].spawned.push(voice);
            }
            while limit > 0 && self.ambient[i].spawned.len() > limit {
                let oldest = self.ambient[i].spawned.remove(0);
                self.commands.stop(oldest);
            }
            self.ambient[i].voice = voice;
        }
    }

    /// The engine's update of the sound objects (0x7c2150, run each frame): an entry that is on and not playing
    /// starts again (0x7c20f0). The caller of the update is not read, so this runs once per frame here, before the
    /// frame's requests: a `StopSoundObject` of an on entry is undone on the next frame.
    fn restart_ambient(&mut self) {
        let mut restarted = 0;
        for i in 0..self.ambient.len() {
            if !needs_restart(&self.ambient[i]) {
                continue;
            }
            let looping = sound_object_loops(&self.ambient[i]);
            self.ambient[i].voice = self.start_ambient(i, looping);
            self.ambient[i].unplayable = self.ambient[i].voice.is_none();
            restarted += 1;
        }
        if restarted > 0 {
            audio_log(|| format!("sound objects: {restarted} on entries started again"));
        }
    }

    /// `StopSoundObject`: stop the voice of the area's ambient entries with the tag (0x7c1ff0). The entry's Active
    /// state is not changed, so an on entry starts again on the next frame (see [`Self::restart_ambient`]).
    fn stop_sound_object(&mut self, tag: &str) {
        let mut stopped = 0;
        for entry in self.ambient.iter_mut().filter(|e| e.tag == tag) {
            stopped += entry.stop(&self.commands, true);
        }
        audio_log(|| format!("StopSoundObject \"{tag}\": {stopped} voices stopped"));
    }

    /// Build the sound and music indexes on first use.
    fn ensure_index(&mut self) {
        if self.index.is_some() {
            return;
        }
        let index = SoundIndex::build(&self.rm, &self.names);
        let s = &index.stats;
        eprintln!(
            "audio: indexed {} FSB banks ({} named samples), {} of {} FEV events linked, in {:.2?}",
            s.banks, s.named_samples, s.linked_events, s.events, s.elapsed
        );
        let music = MusicIndex::build(&self.rm, &self.names, &index);
        eprintln!(
            "audio: music: {} of {} groups have a track ({} without)",
            music.matched(),
            music.groups,
            music.unmatched.len()
        );
        self.music_index = Some(music);
        self.index = Some(index);
    }

    pub(crate) fn index(&mut self) -> &SoundIndex {
        self.ensure_index();
        self.index.as_ref().expect("index was just built")
    }

    /// Start `name` on `bus`, from the start, and return its voice.
    fn play_name(
        &mut self,
        name: &str,
        bus: Bus,
        looping: bool,
        emitter: Option<Emitter>,
        gain: f32,
    ) -> Option<VoiceId> {
        self.play_event(
            name,
            PlayParams {
                bus,
                looping,
                emitter,
                gain,
                ..Default::default()
            },
            1.0,
        )
    }

    fn apply_event_mix(&mut self, path: &str, params: &mut PlayParams, distance_scale: f32) {
        let index = self.index();
        if let Some(mix) = index.mixes.get(path) {
            mix.apply(params, distance_scale);
        }
        if let Some(template) = index.single_templates.get(path).cloned() {
            let (gain, pitch) = variation(&template, &mut || self.random(32768) as u32);
            params.source_gain *= gain;
            params.pitch *= pitch;
        }
    }

    fn play_event(
        &mut self,
        name: &str,
        mut params: PlayParams,
        distance_scale: f32,
    ) -> Option<VoiceId> {
        let path = name.replace('\\', "/").to_ascii_lowercase();
        self.apply_event_mix(&path, &mut params, distance_scale);
        let counted = path.contains("/vo/")
            && self
                .index()
                .mixes
                .get(&path)
                .is_some_and(|mix| mix.ambient_voice);
        let wave = self.event_sample(name, &mut params)?;
        if counted {
            self.play_voice_sample(&wave, params, true)
                .map(|(voice, _)| voice)
        } else {
            self.play_wave(&wave, params)
        }
    }

    fn event_sample(&mut self, name: &str, params: &mut PlayParams) -> Option<WaveRef> {
        if let Some((key, def)) = self.index().multi_event(name) {
            let mut state = self.pick_state.remove(&key).unwrap_or_default();
            let choice = def.choose(&mut state, &mut || self.random(32768) as u32);
            self.pick_state.insert(key, state);
            audio_log(|| {
                format!(
                    "pick {name}: {:?} of {} ({:?}), gain {:.2}, pitch {:.2}",
                    choice.wave.as_ref().map(|w| w.wave.as_str()),
                    def.waves.len(),
                    def.mode,
                    choice.gain,
                    choice.pitch
                )
            });
            let wave = choice.wave?;
            params.source_gain *= choice.gain;
            params.pitch *= choice.pitch;
            Some(wave)
        } else if let Some(wave) = self.index().resolve(name) {
            Some(wave)
        } else {
            self.warn_once(name, format!("no sample or event named \"{name}\""));
            None
        }
    }

    fn play_wave(&mut self, wave: &WaveRef, params: PlayParams) -> Option<VoiceId> {
        self.play_wave_using(wave, params, SoundBank::play_sample)
    }

    fn play_wave_using<T>(
        &mut self,
        wave: &WaveRef,
        params: PlayParams,
        play: impl FnOnce(&mut SoundBank, &str, &str, PlayParams) -> Result<T, media::sound::SoundError>,
    ) -> Option<T> {
        if !self.ensure_bank(&wave.bank) {
            return None;
        }
        let bus = params.bus;
        let gain = params.gain * params.source_gain;
        let bus_gain = self.bus_gain(bus);
        match play(&mut self.sounds, &wave.bank, &wave.wave, params) {
            Ok(id) => {
                audio_log(|| {
                    format!(
                        "voice {} on {bus:?}: gain {gain:.3}, bus gain {bus_gain:.3}",
                        wave.wave
                    )
                });
                Some(id)
            }
            Err(e) => {
                self.warn_once(&wave.wave, format!("cannot play \"{}\": {e}", wave.wave));
                None
            }
        }
    }

    /// The sound set table `sse_<set>` as its rows, read once. None when the install has none.
    fn set_entries(&mut self, set: &str) -> Option<Rc<Vec<SetEntry>>> {
        if let Some(entries) = self.sets.get(set) {
            return entries.clone();
        }
        let loaded = self.load_set_entries(set);
        if loaded.is_none() {
            self.warn_once(set, format!("no sound set table \"sse_{set}\""));
        }
        self.sets.insert(set.to_string(), loaded.clone());
        loaded
    }

    fn load_set_entries(&self, set: &str) -> Option<Rc<Vec<SetEntry>>> {
        let ty = filetype::from_extension("gda")?;
        let data = self.rm.get(&format!("sse_{set}"), ty).ok()?;
        match soundset::parse_set_table(&data) {
            Ok(entries) => Some(Rc::new(entries)),
            Err(e) => {
                eprintln!("audio: sound set table sse_{set}: {e}");
                None
            }
        }
    }

    /// Resolve the voice event and its installed samples together for the selected player gender.
    fn voiced_event(&mut self, bank: &str, str_ref: u32) -> Option<(EventMix, Vec<WaveRef>)> {
        let female = self.female_player;
        self.index().voice_event(bank, str_ref, female)
    }

    #[cfg(test)]
    fn voices(&mut self, bank: &str, str_ref: u32) -> Vec<WaveRef> {
        self.voiced_event(bank, str_ref)
            .map(|(_, waves)| waves)
            .unwrap_or_default()
    }

    /// Tell the audio the player character's gender: a female player hears the `_f` voice
    /// samples where they exist (the engine's rule, see [`soundset::VOICE_SUFFIXES`]).
    #[allow(dead_code)] // the app calls it once the new-game screen knows the gender
    pub fn set_female_player(&mut self, female: bool) {
        self.female_player = female;
    }

    /// A uniformly random number below `n` (n is at least 1).
    fn random(&mut self, n: usize) -> usize {
        // xorshift64: the state never becomes zero.
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % n as u64) as usize
    }

    /// The probability a `PlaySoundSet` plays with: the script's `chance` when it gives one, else the
    /// `Probability` of the sound type (`ss_types`), times the `ss_probabilitymodif` factor of the type's line count
    /// (`sst_<set>` `Count`) for a type with `BUseProbablityModifier` (exe `0x6b5740`: a given chance skips both). A type
    /// the table lacks never plays; a missing table plays always. A set without an `sst_` table counts the lines of
    /// its `sse_` rows instead.
    fn set_chance(&mut self, set: &str, entry: i32, chance: f32) -> f32 {
        if chance > 0.0 {
            return chance;
        }
        let Some(ty) = filetype::from_extension("gda") else {
            return 1.0;
        };
        let Ok(data) = self.rm.get("ss_types", ty) else {
            return 1.0;
        };
        let type_id = if entry >= 100 { entry / 100 } else { entry };
        let Some(base) = soundset::type_probability(&data, type_id)
            .ok()
            .and_then(|p| p)
        else {
            return 0.0;
        };
        let Ok(types) = aurora::gda::Table::from_gda(&data) else {
            return base;
        };
        if !soundset::type_uses_modifier(&types, type_id) {
            return base;
        }
        let count = self
            .rm
            .get(&format!("sst_{set}"), ty)
            .ok()
            .and_then(|bytes| aurora::gda::Table::from_gda(&bytes).ok())
            .and_then(|sst| soundset::type_count(&sst, type_id))
            .unwrap_or_else(|| {
                self.set_entries(set)
                    .map_or(0, |e| soundset::variants(&e, type_id).len() as i32)
            });
        let modifier = self
            .rm
            .get("ss_probabilitymodif", ty)
            .ok()
            .and_then(|bytes| aurora::gda::Table::from_gda(&bytes).ok())
            .map_or(1.0, |t| soundset::probability_modifier(&t, count));
        base * modifier
    }

    /// Play sound set entry `entry` of `set` at `object`: one of its variants, picked at random.
    /// Nothing plays when the set has no sample for the entry.
    fn play_set(
        &mut self,
        world: &World,
        object: nwscript::ObjectId,
        set: &str,
        entry: i32,
    ) -> Option<VoiceId> {
        if set.is_empty() {
            return None;
        }
        let entries = self.set_entries(set)?;
        let mut waves = Vec::new();
        for str_ref in soundset::variants(&entries, entry) {
            if let Some((mix, variants)) = self.voiced_event(set, str_ref) {
                waves.extend(variants.into_iter().map(|wave| (mix.clone(), wave)));
            }
        }
        if waves.is_empty() {
            self.warn_once(
                &format!("{set}/{entry}"),
                format!("no sample for sound set \"{set}\" entry {entry}"),
            );
            return None;
        }
        let (mix, wave) = waves[self.random(waves.len())].clone();
        self.speak_sample(world, object, &mix, &wave, false)
            .map(|(voice, _)| voice)
    }

    /// Play the voice-over of a conversation line, `source` speaking, and stop the line before it.
    /// A line with no sample plays nothing.
    fn play_line(&mut self, world: &World, source: nwscript::ObjectId, bank: &str, str_ref: u32) {
        // A dialogue line and its cutscene statement can both request the same sample.
        // Keep the voice already playing so the first syllable is not repeated.
        if self.line_voice_playing()
            && self.line_speaker == Some(source)
            && self.line_sample.as_ref().is_some_and(|(playing, id)| {
                *id == str_ref && playing.eq_ignore_ascii_case(bank)
            })
        {
            return;
        }
        // A line with no sample has no voice-over to wait for, and never ends one (the exe's `0x68ddd0` sends
        // `OnNPCLineFinished` only for a speaker with a sound handle, `0xa5c9d0`)
        self.line_voice_left = 0.0;
        self.line_voice_ended = false;
        let Some((mix, wave)) = self.line_wave(bank, str_ref) else {
            return;
        };
        if let Some(old) = self.line_voice.take() {
            self.counted_voices.remove(&old);
            self.commands.stop(old);
        }
        self.stop_bark(source);
        self.line_speaker = Some(source);
        if let Some((voice, seconds)) = self.speak_sample(world, source, &mix, &wave, true) {
            self.line_voice = Some(voice);
            self.line_sample = Some((bank.to_owned(), str_ref));
            self.line_voice_left = seconds;
        }
    }

    pub fn pause_barks(&mut self, paused: bool) {
        if self.barks_paused != paused {
            self.barks_paused = paused;
            for voice in self.bark_voices.values() {
                self.commands.pause(voice.id, paused);
            }
        }
    }

    pub fn bark_playing(&self, speaker: nwscript::ObjectId) -> bool {
        self.bark_voices.contains_key(&speaker)
    }

    pub fn stop_bark(&mut self, speaker: nwscript::ObjectId) {
        if let Some(voice) = self.bark_voices.remove(&speaker) {
            self.counted_voices.remove(&voice.id);
            // Ambient teardown destroys its audio instance at 0xa5d3b9.
            // That destructor dispatches the event's graceful stop (0x5ba39d).
            self.commands.release(voice.id, voice.fade_out_ms);
        }
    }

    /// Start one ambient speaker's line. The manager's timer is independent of the dialogue
    /// window, of subtitles, and of other speaking creatures (0x6fe71b, 0x6ff74a).
    pub fn play_bark(
        &mut self,
        world: &World,
        speaker: nwscript::ObjectId,
        bank: &str,
        str_ref: u32,
    ) -> Option<f32> {
        let (mix, wave) = self.line_wave(bank, str_ref)?;
        self.stop_bark(speaker);
        if self.line_speaker == Some(speaker) {
            if let Some(voice) = self.line_voice.take() {
                self.counted_voices.remove(&voice);
                self.commands.stop(voice);
            }
            self.line_voice_ended |= self.line_voice_left > 0.0;
            self.line_voice_left = 0.0;
            self.line_speaker = None;
        }
        let (voice, seconds) = self.speak_sample(world, speaker, &mix, &wave, false)?;
        if self.barks_paused {
            self.commands.pause(voice, true);
        }
        self.bark_voices.insert(
            speaker,
            BarkVoice {
                id: voice,
                left: seconds,
                fade_out_ms: mix.fade_out_ms,
            },
        );
        Some(seconds)
    }

    fn line_wave(&mut self, bank: &str, str_ref: u32) -> Option<(EventMix, WaveRef)> {
        let (mix, waves) = self.voiced_event(bank, str_ref)?;
        Some((mix, waves[self.random(waves.len())].clone()))
    }

    fn speak_sample(
        &mut self,
        world: &World,
        source: nwscript::ObjectId,
        mix: &EventMix,
        wave: &WaveRef,
        foreground_dialogue: bool,
    ) -> Option<(VoiceId, f32)> {
        // Close-up speech is heard from much nearer than room ambience. Keep its dry
        // level intact and send less of it to both the early reflections and the tail.
        let mut params = PlayParams {
            bus: category(SourceKind::Voice),
            reverb_send: if foreground_dialogue { 0.5 } else { 1.0 },
            emitter: speaker_emitter(world, source),
            ..Default::default()
        };
        mix.apply(&mut params, 1.0);
        self.play_voice_sample(wave, params, mix.ambient_voice)
    }

    fn play_voice_sample(
        &mut self,
        wave: &WaveRef,
        params: PlayParams,
        counted: bool,
    ) -> Option<(VoiceId, f32)> {
        if counted
            && self.ambient_voice_limit >= 0
            && self.ambient_voice_count >= self.ambient_voice_limit as usize
        {
            return None;
        }
        let looping = params.looping;
        let pitch = params.pitch;
        let voice = self.play_wave(wave, params)?;
        let seconds = self
            .sounds
            .sample_seconds(&wave.bank, &wave.wave)
            .unwrap_or(0.0)
            / pitch;
        if counted {
            self.counted_voices
                .insert(voice, if looping { f32::INFINITY } else { seconds });
        }
        Some((voice, seconds))
    }

    /// Whether the voice-over of the conversation line is still playing. The talk waits for it before the next
    /// line (`play::talk`). The length comes from the sample's header, so a headless run waits the same time.
    pub fn line_voice_playing(&self) -> bool {
        self.line_voice_left > 0.0
    }

    /// Move the line voice's clock on by `dt` seconds of game time (the play view's frame time).
    pub fn advance_line_voice(&mut self, dt: f32) {
        self.counted_voices.retain(|id, left| {
            if self.barks_paused && self.bark_voices.values().any(|voice| voice.id == *id) {
                return true;
            }
            *left -= dt;
            *left > 0.0
        });
        self.ambient_voice_count = self.counted_voices.len();
        if !self.barks_paused {
            self.bark_voices.retain(|_, voice| {
                voice.left -= dt;
                voice.left > 0.0
            });
        }
        let before = self.line_voice_left;
        self.line_voice_left = (before - dt).max(0.0);
        self.line_voice_ended |= before > 0.0 && self.line_voice_left == 0.0;
    }

    /// Cut the conversation line's voice-over short (Escape in a talk, pass 782, GUESSED): the sample stops and the talk is
    /// told it ended, as when it runs out. False when no line voice plays.
    pub fn skip_line_voice(&mut self) -> bool {
        if self.line_voice_left <= 0.0 {
            return false;
        }
        if let Some(voice) = self.line_voice.take() {
            self.counted_voices.remove(&voice);
            self.commands.stop(voice);
        }
        self.line_voice_left = 0.0;
        self.line_voice_ended = true;
        true
    }

    /// True once when the voice-over of the line has run out: the moment the exe's conversation update
    /// (`0x68ddd0`, sound handle present and the sound no longer playing, `0xa5d440`) sends the movie's
    /// `Conversation.OnNPCLineFinished` (`0x68cc60`). A line with no sample never gives it.
    pub fn take_line_voice_end(&mut self) -> bool {
        std::mem::take(&mut self.line_voice_ended)
    }

    /// Whether the line `str_ref` of voice bank `bank` has a sample (what the movie's `HasVO` asks).
    pub fn line_has_voice(&mut self, bank: &str, str_ref: u32) -> bool {
        self.voiced_event(bank, str_ref).is_some()
    }

    /// Start the track of a music preset, crossfading from the music playing. A preset with no
    /// track stops the music. An empty name keeps the music as it is: scripts ask for the area's
    /// default that way, and that default (the `Music` sheet of `m2da_base`) is not decoded yet.
    fn play_music(&mut self, music: &str) {
        if music.is_empty()
            || self
                .music
                .as_ref()
                .is_some_and(|(name, _)| name.as_str() == music)
        {
            return;
        }
        self.ensure_index();
        let track = self
            .music_index
            .as_ref()
            .and_then(|m| m.main_playback(music))
            .map(|(event, wave)| (event, wave.clone()));
        let Some((event, wave)) = track else {
            self.warn_once(
                music,
                format!("no music track for \"{music}\"; the music stops"),
            );
            self.start_fade(None);
            return;
        };
        match self.play_music_track(&event, wave) {
            Ok(voice) => {
                self.start_fade(Some((music.to_string(), voice)));
            }
            Err(e) => self.warn_once(music, format!("cannot play music \"{music}\": {e}")),
        }
    }

    fn play_music_track(&mut self, event: &str, fallback: WaveRef) -> Result<VoiceId> {
        // The crossfade brings the track in from silence. The sound definition's sample
        // selection and level apply to streams as they do to buffered effects.
        let mut params = PlayParams {
            bus: category(SourceKind::Music),
            gain: 0.0,
            looping: true,
            ..Default::default()
        };
        self.apply_event_mix(event, &mut params, 1.0);
        let wave = if self.index().multi_event(event).is_some() {
            self.event_sample(event, &mut params).unwrap_or(fallback)
        } else {
            fallback
        };
        let stream = self.open_track(&wave)?;
        audio_log(|| {
            format!(
                "music track {event}: {}, gain {:.3}",
                wave.wave, params.source_gain
            )
        });
        Ok(self.commands.play(Source::Stream(Box::new(stream)), params))
    }

    /// Open the encoded track without reading other samples in the bank.
    fn open_track(&self, wave: &WaveRef) -> Result<Mp3Stream> {
        let ty = filetype::from_extension("fsb").context("FSB file type is unknown")?;
        let mut resource = self.rm.open(&wave.bank, ty)?;
        let table = FsbTable::read_from(resource.as_mut())?;
        let index = table
            .find(&wave.wave)
            .with_context(|| format!("no sample \"{}\" in bank \"{}\"", wave.wave, wave.bank))?;
        let encoded = table.read_encoded(resource.as_mut(), index)?;
        Ok(encoded.stream()?)
    }

    /// Fade from the music playing to `to` (a preset and its voice), or to silence. A fade still
    /// in progress gives way: its incoming voice becomes the outgoing one, at its current level.
    fn start_fade(&mut self, to: Option<(String, VoiceId)>) {
        // The combat layer belongs to the track it was started on: a new preset ends it
        self.stop_layer();
        let level = self.fade.as_ref().map_or(1.0, |fade| fade.incoming_gain());
        let outgoing_length = self
            .music
            .as_ref()
            .and_then(|(preset, _)| self.music_index.as_ref()?.main_fade_out(preset))
            .unwrap_or(MUSIC_FADE_SECONDS);
        let incoming_length = to
            .as_ref()
            .and_then(|(preset, _)| self.music_index.as_ref()?.main_fade_in(preset))
            .unwrap_or(MUSIC_FADE_SECONDS);
        let outgoing = self.music.take().map(|(_, id)| id);
        if let Some(old) = self.fade.take().and_then(|fade| fade.from) {
            self.commands.stop(old);
        }
        if let Some(id) = outgoing {
            self.commands.set_gain(id, level);
        }
        let incoming = to.as_ref().map(|(_, id)| *id);
        self.music = to;
        self.main_paused_by_state = false;
        self.sync_music_state_gate();
        self.fade = Some(Crossfade::new(
            outgoing,
            incoming,
            outgoing_length,
            incoming_length,
            level,
        ));
    }

    fn set_music_state(&mut self, value: f32) {
        self.music_state = Some(value);
        self.sync_music_state_gate();
    }

    fn sync_music_state_gate(&mut self) {
        let (Some((preset, voice)), Some(state), Some(index)) =
            (&self.music, self.music_state, &self.music_index)
        else {
            return;
        };
        let paused = !index.main_audible(preset, state);
        if self.main_paused_by_state != paused {
            self.commands.pause(*voice, paused);
            self.main_paused_by_state = paused;
            audio_log(|| format!("music state {state} of {preset}: audible {}", !paused));
        }
        if let Some(voice) = self.death_trail {
            self.commands
                .pause(voice, !index.death_audible(preset, state));
        }
    }

    /// Move the crossfade and the combat layer on by `dt` seconds and set the gains of the voices.
    /// The main track plays under the layer: its gain is what the crossfade gives, less the
    /// layer's. The outgoing voice stops when the fade is over.
    pub(crate) fn advance_music(&mut self, dt: f32) {
        let step = dt.max(0.0) / MUSIC_FADE_SECONDS;
        let death_target = if self.death_trail.is_some() { 0.0 } else { 1.0 };
        self.death_gain = if self.death_gain < death_target {
            (self.death_gain + step).min(death_target)
        } else {
            (self.death_gain - step).max(death_target)
        };
        let layer = self.advance_layer(dt);
        let duck = self.death_gain;
        let Some(mut fade) = self.fade.take() else {
            if let Some((_, id)) = &self.music {
                self.commands.set_gain(*id, (1.0 - layer) * duck);
            }
            return;
        };
        let (out, into, done) = fade.advance(dt);
        if let Some(id) = fade.from {
            if out == 0.0 {
                self.commands.stop(id);
                fade.from = None;
            } else {
                self.commands.set_gain(id, out * duck);
            }
        }
        if let Some(id) = fade.to {
            self.commands.set_gain(id, into * (1.0 - layer) * duck);
        }
        if !done {
            self.fade = Some(fade);
        }
    }

    /// Move the combat layer towards its target over [`MUSIC_FADE_SECONDS`], set its gain, and
    /// return it. A layer that has faded out is stopped.
    fn advance_layer(&mut self, dt: f32) -> f32 {
        let Some(layer) = self.layer.as_mut() else {
            return 0.0;
        };
        let step = dt.max(0.0) / MUSIC_FADE_SECONDS;
        layer.gain = if layer.gain < layer.target {
            (layer.gain + step).min(layer.target)
        } else {
            (layer.gain - step).max(layer.target)
        };
        let (voice, gain) = (layer.voice, layer.gain);
        if gain <= 0.0 && layer.target <= 0.0 {
            self.layer = None;
            self.commands.stop(voice);
            return 0.0;
        }
        self.commands.set_gain(voice, gain * self.death_gain);
        gain
    }

    /// `SetMusicIntensity(level)`. Level 0 is the main track alone. Any level above 0 fades the
    /// preset's `combat` track in over the main track, more of it for each level ([`intensity_mix`]: the FEV has one
    /// combat event per group and its `music_state` envelopes are not decoded, so the levels are told apart by the
    /// blend, GUESSED). Does nothing when no track plays or the group has no combat track.
    fn set_intensity(&mut self, level: i32) {
        self.script_intensity = level.max(0);
        // The parameter's range starts at -1 (`music.fev`, pass 644); its upper end is per event (2 to 15), not read.
        let value = (level as f32).max(-1.0);
        self.set_music_state(value);
        audio_log(|| format!("music_state = {value} (SetMusicIntensity {level})"));
        self.sync_layer();
    }

    /// Bring the combat layer to what the script level and the fight ask for: intensified when
    /// either does. Starts the layer when it is needed, and fades it out when it is not.
    fn sync_layer(&mut self) {
        let target = combat_layer_target(self.foreground_scene, self.engine_combat, self.script_intensity);
        if let Some(layer) = self.layer.as_mut() {
            // The stingers mark the edge of the combat theme; a step between two levels is only a new blend
            let changed = (layer.target > 0.0) != (target > 0.0);
            layer.target = target;
            if changed {
                audio_log(|| format!("combat layer {}", if target > 0.0 { "on" } else { "off" }));
                // Leaving `main` for `combat` plays `from_main`, going back plays `to_main`.
                if !self.foreground_scene {
                    self.play_stinger(if target > 0.0 { "from_main" } else { "to_main" });
                }
            }
            return;
        }
        if target == 0.0 {
            return;
        }
        let Some((preset, _)) = self.music.clone() else {
            return;
        };
        self.ensure_index();
        let track = self
            .music_index
            .as_ref()
            .and_then(|m| m.track_event(&preset, true))
            .map(|(group, wave)| (format!("music/{group}/combat"), wave.clone()));
        let Some((event, wave)) = track else {
            self.warn_once(
                &preset,
                format!("no combat music for \"{preset}\"; the music stays"),
            );
            return;
        };
        match self.play_music_track(&event, wave) {
            Ok(voice) => {
                audio_log(|| format!("combat layer on: {preset}"));
                self.layer = Some(Layer {
                    voice,
                    gain: 0.0,
                    target,
                });
                self.play_stinger("from_main");
            }
            Err(e) => self.warn_once(
                &preset,
                format!("cannot play combat music \"{preset}\": {e}"),
            ),
        }
    }

    /// Play the stinger `kind` (`from_main`, `to_main`, `to_death`) of the music playing, as the
    /// music manager does when it switches theme (decompiled at 0x5c2d00: entering `combat`
    /// starts `from_main`, going back to `main` from `combat` starts `to_main`, the death theme
    /// starts `to_death`; a stinger still playing is stopped first). Nothing plays when the
    /// preset's group has no such stinger.
    fn play_stinger(&mut self, kind: &str) {
        if let Some(id) = self.stinger.take() {
            self.commands.stop(id);
        }
        let Some((preset, _)) = self.music.clone() else {
            return;
        };
        let Some(event) = self
            .music_index
            .as_ref()
            .and_then(|m| m.stinger_event(&preset, kind))
        else {
            return;
        };
        let played = self.play_name(&event, category(SourceKind::Music), false, None, 1.0);
        audio_log(|| {
            format!(
                "stinger {kind} of {preset}: {}",
                if played.is_some() {
                    "playing"
                } else {
                    "no sample"
                }
            )
        });
        self.stinger = played;
    }

    /// The party's death switches to the group's `death` event when it has one (0x5c2d00).
    /// The previous theme gives way and returns when the party is up again.
    fn sync_death(&mut self, down: bool) {
        if down == self.party_down {
            return;
        }
        self.party_down = down;
        audio_log(|| format!("party {}", if down { "down" } else { "up" }));
        if !down {
            if let Some(id) = self.death_trail.take() {
                self.commands.stop(id);
            }
            return;
        }
        let Some((preset, _)) = self.music.clone() else {
            return;
        };
        let Some(event) = self
            .music_index
            .as_ref()
            .and_then(|m| m.death_event(&preset))
        else {
            return;
        };
        // The original checks the previous event before resolving its stinger. The measured
        // state-zero Redcliffe defeat has no outgoing handle even though its main cue loaded.
        if !self.main_paused_by_state || self.layer.as_ref().is_some_and(|layer| layer.gain > 0.0) {
            self.play_stinger("to_death");
        }
        let paused = self.music_state.is_some_and(|state| {
            self.music_index
                .as_ref()
                .is_some_and(|index| !index.death_audible(&preset, state))
        });
        let played = self.play_event(
            &event,
            PlayParams {
                bus: category(SourceKind::Music),
                paused,
                ..Default::default()
            },
            1.0,
        );
        audio_log(|| {
            format!(
                "death trail of {preset}: {}",
                match (played.is_some(), paused) {
                    (true, true) => "silent at the current music state",
                    (true, false) => "playing",
                    _ => "no sample",
                }
            )
        });
        self.death_trail = played;
    }

    /// Stop the combat layer at once, if one plays.
    fn stop_layer(&mut self) {
        if let Some(layer) = self.layer.take() {
            self.commands.stop(layer.voice);
        }
    }

    pub fn stop_music(&mut self) {
        self.start_fade(None);
    }

    pub fn stop_ambient(&mut self) {
        for mut entry in self.ambient.drain(..) {
            entry.stop(&self.commands, false);
        }
        self.zones.clear();
        self.area_reverb.clear();
        self.reverb_now.clear();
        self.authored_reverb = None;
        self.reverb_sent = None;
        self.room_probe = acoustics::RoomProbe::default();
        self.music_zone_state = None;
        self.commands.set_reverb(None);
    }

    /// Parse FSB `bank` into the sound bank, once. False if it cannot be read. The banks are kept
    /// up to [`BANK_BUDGET`]; a bank played from is read again after it is dropped.
    fn ensure_bank(&mut self, bank: &str) -> bool {
        if self.loaded.contains(bank) {
            if let Some(at) = self.bank_order.iter().position(|b| b == bank) {
                let used = self.bank_order.remove(at);
                self.bank_order.push(used);
            }
            return true;
        }
        let Some(ty) = filetype::from_extension("fsb") else {
            return false;
        };
        let loaded = if self.rm.supports_partial_reads(bank, ty) {
            let rm = self.rm.clone();
            let name = bank.to_owned();
            self.sounds
                .load_seekable_fsb(bank, move || rm.open(&name, ty))
                .map_err(|e| e.to_string())
        } else {
            self.rm
                .get(bank, ty)
                .map_err(|e| e.to_string())
                .and_then(|data| self.sounds.load_fsb(bank, &data).map_err(|e| e.to_string()))
        };
        match loaded {
            Ok(()) => {
                self.loaded.insert(bank.to_string());
                self.bank_order.push(bank.to_string());
                self.drop_old_banks();
                true
            }
            Err(e) => {
                self.warn_once(bank, format!("cannot load bank \"{bank}\": {e}"));
                false
            }
        }
    }

    /// Drop the least recently played banks while the loaded ones are over [`BANK_BUDGET`], but
    /// never the bank just loaded.
    fn drop_old_banks(&mut self) {
        while self.sounds.bank_bytes() > BANK_BUDGET && self.bank_order.len() > 1 {
            let oldest = self.bank_order.remove(0);
            self.sounds.unload_bank(&oldest);
            self.loaded.remove(&oldest);
        }
    }

    /// Print a message the first time its key comes up, so a missing sound is reported once.
    fn warn_once(&mut self, key: &str, message: String) {
        if self.warned.insert(key.to_string()) {
            eprintln!("audio: {message}");
        }
    }
}

struct BarkVoice {
    id: VoiceId,
    left: f32,
    fade_out_ms: u32,
}

/// Print one line of the audio log to stderr when `ORIGINS_AUDIO_LOG` is set: the sound requests
/// and the combat layer's changes, for the offline runs that check what plays.
fn audio_log(line: impl FnOnce() -> String) {
    if std::env::var_os("ORIGINS_AUDIO_LOG").is_some() {
        eprintln!("audio: {}", line());
    }
}

/// The combat layer of the music: the `combat` track of the preset playing, under the main track.
/// `gain` moves towards `target` (1 while intensified, 0 when not) over [`MUSIC_FADE_SECONDS`].
/// The share of the combat layer over the main track for a script's `SetMusicIntensity` level: 0 is the main track alone,
/// 1 to 3 blend the combat track in a third, two thirds and nine tenths, 4 and above play it whole (GUESSED; the fight
/// itself asks for the whole layer).
fn intensity_mix(level: i32) -> f32 {
    match level {
        i32::MIN..=0 => 0.0,
        1 => 0.35,
        2 => 0.6,
        3 => 0.85,
        _ => 1.0,
    }
}

struct Layer {
    voice: VoiceId,
    gain: f32,
    target: f32,
}

/// The emitter of a sound at object `id`: its position, with the sound effect distances. None for
/// an object that does not exist, which plays without a position.
fn speaker_emitter(world: &World, id: nwscript::ObjectId) -> Option<Emitter> {
    world.object(id).map(|o| Emitter {
        position: o.position,
        min_distance: SFX_MIN_DISTANCE,
        max_distance: SFX_MAX_DISTANCE,
        cone: None,
    })
}

/// A seed for the variant generator, from the clock. Never zero, which would stick.
fn seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    nanos | 1
}

mod acoustics;
mod zones;

#[cfg(test)]
mod sweep;

#[cfg(test)]
mod tests {
    use super::*;
    use aurora::hash::HashAlgo;
    use media::mixer::Mixer;
    use nwscript::ObjectId;

    fn wave(bank: &str, name: &str) -> WaveRef {
        WaveRef {
            bank: bank.to_string(),
            wave: name.to_string(),
        }
    }

    /// An index with the given samples and events, built by hand.
    fn index(samples: &[(&str, &str)], events: &[(&str, &str)]) -> SoundIndex {
        let mut index = SoundIndex::default();
        for (bank, name) in samples {
            for key in sample_keys(name) {
                index.samples.entry(key).or_insert_with(|| wave(bank, name));
            }
        }
        for (path, bank_wave) in events {
            index
                .events
                .insert(path.to_ascii_lowercase(), wave("b", bank_wave));
        }
        index
    }

    #[test]
    fn samples_resolve_with_or_without_folder_and_extension() {
        let index = index(&[("music", "ingame_music/DA_m_pre.wav")], &[]);
        for name in [
            "DA_m_pre.wav",
            "da_m_pre",
            "ingame_music/DA_m_pre.wav",
            "DA_M_PRE",
        ] {
            assert_eq!(
                index.resolve(name),
                Some(wave("music", "ingame_music/DA_m_pre.wav")),
                "{name}"
            );
        }
        assert_eq!(index.resolve("DA_m_other"), None);
    }

    #[test]
    fn events_resolve_by_path_and_win_over_samples() {
        let index = index(&[("sfx", "amb_x.wav")], &[("Area/amb_x", "amb_x.wav")]);
        assert_eq!(
            index.resolve("area/AMB_X").map(|w| w.bank),
            Some("b".to_string())
        );
        assert_eq!(
            index.resolve("amb_x").map(|w| w.bank),
            Some("sfx".to_string())
        );
        assert_eq!(
            index.event("area/amb_x").map(|w| w.bank),
            Some("b".to_string())
        );
        assert_eq!(index.event("amb_x"), None);
    }

    #[test]
    fn linked_events_are_indexed_by_path_and_exact_sample_name() {
        use media::fev::{Category, Event, EventGroup, FevFile, SoundDefinition};
        let file = FevFile {
            bank_name: "music".to_string(),
            wave_banks: Vec::new(),
            root_category: Category {
                name: "master".to_string(),
                volume: 1.0,
                pitch: 0.0,
                children: Vec::new(),
            },
            event_groups: vec![EventGroup {
                name: "Area".to_string(),
                subgroups: Vec::new(),
                events: vec![Event {
                    flags: 0,
                    name: "main".to_string(),
                    guid: [0; 16],
                    volume: 1.0,
                    pitch: 0.0,
                    mode: 0,
                    min_distance_3d: 0.0,
                    max_distance_3d: 0.0,
                    front_mix: [1.0; 2],
                    fade_in_ms: 0,
                    fade_out_ms: 0,
                    categories: Vec::new(),
                    all_lines_list: None,
                    definitions: vec![0],
                    music_state_regions: None,
                    distance_gain: None,
                }],
            }],
            sound_definitions: vec![SoundDefinition {
                name: "/main".to_string(),
                template: 0,
                waves: vec![wave("b", "ingame/X.wav")],
                entries: Vec::new(),
            }],
            templates: Vec::new(),
            reverbs: Vec::new(),
            waveform_refs: Vec::new(),
            warnings: Vec::new(),
        };
        let mut index = SoundIndex::default();
        index.banks.insert(
            "b".to_string(),
            HashMap::from_iter([("x".to_string(), "X.wav".to_string())]),
        );
        index.add_events("music", &file);
        assert_eq!(index.stats.linked_events, 1);
        assert_eq!(index.event("music/area/main"), Some(wave("b", "X.wav")));
        assert_eq!(
            index.event("area/main"),
            None,
            "events are keyed by their file too"
        );
    }

    #[test]
    fn nested_category_mix_uses_the_shared_parent_and_project_child() {
        use media::fev::Category;
        let node = |name: &str, volume, pitch, children| Category {
            name: name.into(),
            volume,
            pitch,
            children,
        };
        let mut file = multi_fev(&[("note", 0)], &[], Vec::new());
        file.root_category.children.push(node(
            "instruments",
            1.0,
            0.0,
            vec![node("strings", 0.5, -0.125, Vec::new())],
        ));
        let shared = node(
            "master",
            0.5,
            0.0,
            vec![node("instruments", 0.5, 0.25, Vec::new())],
        );
        let event = &mut file.event_groups[0].events[0];
        event.volume = 0.5;
        event.pitch = 0.125;
        event.categories = vec!["instruments/strings".into()];
        let mix = EventMix::from_event(event, &file.root_category, Some(&shared));
        assert_eq!(mix.gain, 0.0625);
        assert_eq!(mix.pitch, 2.0);
    }

    /// An FEV with one event `Area/<event>` per entry of `events` (the definition it plays), the
    /// definitions `defs` (name, template, sample names; weights are 100) and the templates.
    fn multi_fev(
        events: &[(&str, usize)],
        defs: &[(&str, u32, &[&str])],
        templates: Vec<SoundTemplate>,
    ) -> FevFile {
        use media::fev::{Category, Event, EventGroup, SoundDefinition};
        FevFile {
            bank_name: "music".to_string(),
            wave_banks: Vec::new(),
            root_category: Category {
                name: "master".to_string(),
                volume: 1.0,
                pitch: 0.0,
                children: Vec::new(),
            },
            event_groups: vec![EventGroup {
                name: "Area".to_string(),
                subgroups: Vec::new(),
                events: events
                    .iter()
                    .map(|&(name, def)| Event {
                        flags: 0,
                        name: name.to_string(),
                        guid: [0; 16],
                        volume: 1.0,
                        pitch: 0.0,
                        mode: 0,
                        min_distance_3d: 0.0,
                        max_distance_3d: 0.0,
                        front_mix: [1.0; 2],
                        fade_in_ms: 0,
                        fade_out_ms: 0,
                        categories: Vec::new(),
                        all_lines_list: None,
                        definitions: vec![def],
                        music_state_regions: None,
                        distance_gain: None,
                    })
                    .collect(),
            }],
            sound_definitions: defs
                .iter()
                .map(|&(name, template, samples)| SoundDefinition {
                    name: name.to_string(),
                    template,
                    waves: samples.iter().map(|w| wave("b", w)).collect(),
                    entries: samples
                        .iter()
                        .map(|w| WaveEntry {
                            kind: WaveKind::Sample(wave("b", w)),
                            weight: 100,
                            extra: [0; 2],
                        })
                        .collect(),
                })
                .collect(),
            templates,
            reverbs: Vec::new(),
            waveform_refs: Vec::new(),
            warnings: Vec::new(),
        }
    }

    fn template_with(mode: u32, volume: f32, volume_min: f32) -> SoundTemplate {
        let mut words = [0u32; 15];
        words[0] = mode;
        words[4] = volume.to_bits();
        words[8] = volume_min.to_bits();
        SoundTemplate { words }
    }

    fn bank_b(index: &mut SoundIndex, samples: &[&str]) {
        index.banks.insert(
            "b".to_string(),
            samples
                .iter()
                .map(|w| (w.to_ascii_lowercase(), (*w).to_string()))
                .collect(),
        );
    }

    #[test]
    fn events_with_several_waveforms_follow_their_play_mode() {
        // Walks (sequential, mode 3) and a plain event (one sample); a sample the bank lacks is
        // left out of the choice.
        let file = multi_fev(
            &[("step", 0), ("clink", 1)],
            &[
                ("/step", 0, &["s1", "s2", "s3", "missing"]),
                ("/clink", 0, &["c1"]),
            ],
            vec![template_with(3, 0.5, 1.0)],
        );
        let mut index = SoundIndex::default();
        bank_b(&mut index, &["s1", "s2", "s3", "c1"]);
        index.add_events("sfx", &file);
        assert_eq!(index.stats.linked_events, 2);
        assert!(
            index.multi_event("sfx/area/clink").is_none(),
            "a one-sample event needs no choice"
        );
        let (key, play) = index.multi_event("SFX\\Area\\Step").expect("multi event");
        assert_eq!(key, ("sfx".to_string(), 0));
        assert_eq!(play.waves.len(), 3, "the missing sample is dropped");
        let mut state = PickState::default();
        let mut rand = || 0u32;
        let names: Vec<String> = (0..4)
            .map(|_| {
                let choice = play.choose(&mut state, &mut rand);
                assert_eq!(choice.gain, 0.5, "the definition's volume");
                choice.wave.expect("a sample").wave
            })
            .collect();
        assert_eq!(names, ["s1", "s2", "s3", "s1"]);
    }

    #[test]
    fn silent_entries_take_part_in_the_choice() {
        use media::fev::{WaveEntry, WaveKind};
        let mut file = multi_fev(
            &[("hit", 0)],
            &[("/hit", 0, &["h1"])],
            vec![template_with(0, 1.0, 1.0)],
        );
        file.sound_definitions[0].entries.push(WaveEntry {
            kind: WaveKind::Silent,
            weight: 100,
            extra: [0; 2],
        });
        let mut index = SoundIndex::default();
        bank_b(&mut index, &["h1"]);
        index.add_events("sfx", &file);
        let (_, play) = index.multi_event("sfx/area/hit").expect("two entries");
        let mut state = PickState::default();
        let mut rand = || 0u32;
        let first = play.choose(&mut state, &mut rand);
        let second = play.choose(&mut state, &mut rand);
        assert_eq!(first.wave.map(|w| w.wave), Some("h1".to_string()));
        assert_eq!(second.wave, None, "the silent entry plays nothing");
    }

    #[test]
    fn numbered_variants_match_their_event_family_only() {
        assert_eq!(
            family("amb_ext_crow1_sgl").as_deref(),
            Some("amb_ext_crow_sgl")
        );
        assert_eq!(
            family("amb_ext_crow_sgl").as_deref(),
            Some("amb_ext_crow_sgl")
        );
        assert_eq!(family("117088_m"), None, "digits alone are not a family");
        assert_eq!(family("vo_2"), None, "too few letters");
    }

    #[test]
    fn bus_gains_come_from_the_c_config_keys() {
        let gains = BusGains::parse("[Sound]\nvolume_music = 0.5\nvolume=2\nvolume_sfx=bad\n");
        assert_eq!(gains.get(Bus::Music), 0.5);
        assert_eq!(gains.get(Bus::Master), 2.0);
        assert_eq!(
            gains.get(Bus::Sfx),
            1.0,
            "unreadable values are the default"
        );
        assert_eq!(BusGains::parse(""), BusGains::default());
    }

    #[test]
    fn audio_options_scale_their_buses_and_switches_mute_them() {
        let options = AudioOptions {
            music: Some(0.5),
            sfx_off: true,
            dialog: Some(2.0),
            ..AudioOptions::NONE
        };
        let gains = BusGains::parse("volume_music=0.8").with_options(options);
        assert_eq!(
            gains.get(Bus::Music),
            0.4,
            "the slider scales the config's gain"
        );
        assert_eq!(gains.get(Bus::Sfx), 0.0, "a disabled bus is silent");
        assert_eq!(
            gains.get(Bus::Voice),
            1.0,
            "sliders are fractions, at most 1"
        );
        assert_eq!(gains.get(Bus::Master), 1.0);
    }

    /// Every source kind plays through its category gain. With one category's config gain at 0,
    /// a voice of each kind is silent exactly when its category is that one. Area ambience shares
    /// the SFX gain with the sound effects and the UI clicks.
    #[test]
    fn every_source_kind_plays_through_its_category_gain() {
        use media::fsb::PcmBuffer;
        let kinds = [
            SourceKind::Effect,
            SourceKind::Ambient,
            SourceKind::Ui,
            SourceKind::Voice,
            SourceKind::Music,
            SourceKind::Video,
        ];
        let buffer = Arc::new(PcmBuffer {
            sample_rate: 44100,
            channels: 1,
            samples: vec![8000; 4410],
        });
        for silenced in kinds {
            let key = category(silenced)
                .config_key()
                .expect("a category has a key");
            let gains = BusGains::parse(&format!("{key} = 0"));
            for played in kinds {
                let (commands, rx) = media::mixer::command_channel();
                gains.apply(&commands);
                let mut mixer = Mixer::new(44100, 2);
                commands.play(
                    media::mixer::Source::Buffer(buffer.clone()),
                    PlayParams {
                        bus: category(played),
                        ..Default::default()
                    },
                );
                let out = render(&mut mixer, &rx, 1);
                let peak = out.iter().fold(0.0f32, |p, s| p.max(s.abs()));
                assert_eq!(
                    peak == 0.0,
                    category(played) == category(silenced),
                    "{played:?} with {key} at 0 (peak {peak})"
                );
            }
        }
        // The Options sliders reach the same categories: the SFX slider scales ambience too.
        let sfx_off = AudioOptions {
            sfx: Some(0.0),
            ..AudioOptions::NONE
        };
        let gains = BusGains::default().with_options(sfx_off);
        for kind in kinds {
            let expected = if category(kind) == Bus::Sfx { 0.0 } else { 1.0 };
            assert_eq!(gains.get(category(kind)), expected, "{kind:?}");
        }
    }

    #[test]
    fn option_messages_set_the_audio_settings_by_name() {
        set_audio_option("AudioOptions.SoundFXVolume", "2.5");
        set_audio_option("AudioOptions.MusicDisabled", "1");
        set_audio_option("GameOptions.ShowGore", "0");
        let options = audio_options();
        assert_eq!(options.sfx, Some(0.25));
        assert!(options.music_off);
        assert_eq!(options.dialog, None, "a setting no screen sent stays unset");
        set_audio_option("AudioOptions.SoundFXVolume", "10");
        set_audio_option("AudioOptions.MusicDisabled", "0");
    }

    /// Pass 657: `SetMusicIntensity(level)` sets the `music_state` parameter of the playing music event to the level as a
    /// float (`0x5b6cd0` stores it, `0x5bb630` applies it through `0x5b6df0`); the scripts' levels 0 to 4 arrive as is.
    #[test]
    fn the_music_intensity_level_is_the_music_state_parameter() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let (mut audio, _rx) = AppAudio::offline(rm, Arc::new(Vec::new()), BusGains::default());
        assert_eq!(audio.music_state, None, "not set before the scripts ask");
        for level in [3, 0, 4] {
            audio.set_intensity(level);
            assert_eq!(audio.music_state, Some(level as f32));
        }
        audio.set_intensity(-5);
        assert_eq!(audio.music_state, Some(-1.0), "the range starts at -1");
    }

    #[test]
    fn a_sound_objects_cone_follows_its_angles_and_orientation() {
        // Identity orientation faces +Y; a 90 degree inside cone, 180 outside, a tenth of the volume beyond
        let cone = sound_cone([0.0, 0.0, 0.0, 1.0], 90.0, 180.0, -20.0).expect("a cone");
        assert_eq!(cone.gain([0.0, 5.0, 0.0]), 1.0, "ahead");
        assert!((cone.gain([0.0, -5.0, 0.0]) - 0.1).abs() < 1e-6, "behind");
        let beside = cone.gain([5.0, 2.0, 0.0]);
        assert!(beside > 0.1 && beside < 1.0, "{beside}");
        assert!(sound_cone([0.0, 0.0, 0.0, 1.0], 360.0, 360.0, 1.0).is_none());
        assert_eq!(placed_gain(-60.0), 0.0);
        assert_eq!(placed_gain(6.0), 1.0);
    }

    #[test]
    fn the_intensity_levels_blend_more_of_the_combat_track_each() {
        let mix: Vec<f32> = (-1..=5).map(intensity_mix).collect();
        assert_eq!(mix[0], 0.0);
        assert_eq!(mix[1], 0.0);
        assert!(mix[2..].windows(2).all(|w| w[0] <= w[1]), "{mix:?}");
        assert!(mix[2] > 0.0 && mix[2] < mix[3] && mix[3] < mix[4] && mix[4] < mix[5]);
        assert_eq!(mix[5], 1.0);
        assert_eq!(mix[6], 1.0);
    }

    /// Pass 641: the Options sliders move the bus the mixer plays through. A slider value reaches the bus gain as
    /// `value / 10` (`set_audio_option`), the gain is sent to the mixer once per change, and the `...Disabled` switch
    /// mutes the bus whatever the slider says. Uses `apply_options_from` so the global option state is not shared.
    #[test]
    fn moving_an_audio_slider_changes_the_bus_the_mixer_plays_through() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let (mut audio, _rx) = AppAudio::offline(rm, Arc::new(Vec::new()), BusGains::default());
        assert_eq!(
            audio.bus_gain(Bus::Music),
            1.0,
            "no slider set: the config's gain"
        );
        let mut options = AudioOptions::NONE;
        for (slider, expected) in [(10.0, 1.0), (5.0, 0.5), (0.0, 0.0), (2.5, 0.25)] {
            options.music = Some(slider / VOLUME_SLIDER_MAX);
            audio.apply_options_from(options);
            assert_eq!(audio.bus_gain(Bus::Music), expected, "slider {slider}");
            assert_eq!(audio.bus_gain(Bus::Sfx), 1.0, "the other buses stay");
        }
        options.dialog = Some(0.5);
        options.music_off = true;
        audio.apply_options_from(options);
        assert_eq!(audio.bus_gain(Bus::Music), 0.0, "Disabled mutes the bus");
        assert_eq!(
            audio.bus_gain(Bus::Voice),
            0.5,
            "the dialog slider scales the voice bus"
        );
    }

    #[test]
    fn combat_music_layer_waits_for_foreground_dialogue_and_cutscenes() {
        assert_eq!(combat_layer_target(false, true, 0), 1.0);
        assert_eq!(combat_layer_target(true, true, 2), 0.0);
        assert_eq!(combat_layer_target(true, false, 2), 0.0);
        assert_eq!(combat_layer_target(false, false, 0), 0.0);
        assert!(combat_layer_target(false, false, 2) > 0.0);
    }

    #[test]
    fn stopping_a_cutscene_only_stops_its_owned_voices() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let world = World::new(rm.clone());
        let (mut audio, rx) = AppAudio::offline(rm, Arc::new(Vec::new()), BusGains::default());
        let pcm = Arc::new(media::fsb::PcmBuffer { sample_rate: 44100, channels: 1, samples: vec![1; 44100] });
        let owned = audio.commands.play(Source::Buffer(pcm.clone()), PlayParams::default());
        let unrelated = audio.commands.play(Source::Buffer(pcm), PlayParams::default());
        audio.cutscene_voices.insert(7, vec![owned]);
        audio.named.insert("shared".into(), vec![owned, unrelated]);
        let mut mixer = Mixer::new(44100, 2);
        mixer.drain(&rx);
        assert_eq!(mixer.active_voices(), 2);
        audio.apply(vec![SoundRequest::StopCutscene { owner: 7 }], &world);
        mixer.drain(&rx);
        assert_eq!(mixer.active_voices(), 1);
        assert_eq!(audio.named.get("shared"), Some(&vec![unrelated]));
    }

    /// Requests that cannot resolve, and requests this module does not play, must neither panic
    /// nor start voices.
    #[test]
    fn requests_without_sounds_start_no_voices() {
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let world = World::new(rm.clone());
        let (mut audio, rx) = AppAudio::offline(rm, Arc::new(Vec::new()), BusGains::default());
        audio.apply(
            vec![
                SoundRequest::Play {
                    source: ObjectId::INVALID,
                    sound: "no_such_sound".to_string(),
                },
                SoundRequest::Stop {
                    sound: "no_such_sound".to_string(),
                },
                SoundRequest::PlayMusic {
                    music: "music\\Nowhere".to_string(),
                },
                SoundRequest::StopMusic {
                    music: "music\\Nowhere".to_string(),
                },
                SoundRequest::PlaySet {
                    object: ObjectId::INVALID,
                    set: "ss_no_such_set".to_string(),
                    entry: 1800,
                    chance: 0.0,
                },
                SoundRequest::PlaySet {
                    object: ObjectId::INVALID,
                    set: "ss_no_such_set".to_string(),
                    entry: 1800,
                    chance: 0.5,
                },
                SoundRequest::LineVoice {
                    source: ObjectId::INVALID,
                    bank: "no_such_bank".to_string(),
                    str_ref: 234578,
                },
            ],
            &world,
        );
        let mut mixer = Mixer::new(44100, 2);
        mixer.drain(&rx);
        assert_eq!(mixer.active_voices(), 0);
        assert!(audio.named.is_empty());
        assert!(audio.line_voice.is_none());
    }

    #[test]
    fn voice_lines_are_found_by_bank_and_either_suffix() {
        let mut index = index(&[], &[]);
        index.banks.insert(
            "ss_g_male_high_6".to_string(),
            HashMap::from_iter([
                ("371802_m".to_string(), "371802_m.wav".to_string()),
                ("371803_f".to_string(), "371803_f.wav".to_string()),
            ]),
        );
        assert_eq!(
            index.sample_in_bank("ss_g_male_high_6", "371802_m"),
            Some(wave("ss_g_male_high_6", "371802_m.wav"))
        );
        assert_eq!(
            index.sample_in_bank("ss_g_male_high_6", "371803_f"),
            Some(wave("ss_g_male_high_6", "371803_f.wav"))
        );
        assert_eq!(index.sample_in_bank("ss_g_male_high_6", "371804_m"), None);
        assert_eq!(
            index.sample_in_bank("other_bank", "371802_m"),
            None,
            "a sample is kept to its bank"
        );
        assert!(
            index
                .voice_event("ss_g_male_high_6", 371802, false)
                .is_none(),
            "a raw sample without an authored event stays silent"
        );
        let mix = EventMix {
            ambient_voice: true,
            gain: 0.5,
            pitch: 0.0,
            bus: None,
            mode: 0,
            min_distance: 1.0,
            max_distance: 20.0,
            front_mix: [1.0; 2],
            distance_gain: None,
            fade_out_ms: 0,
        };
        index
            .mixes
            .insert("ss_g_male_high_6/vo/371803_f".into(), mix.clone());
        assert!(index
            .voice_event("ss_g_male_high_6", 371803, true)
            .is_some());
        assert!(
            index
                .voice_event("ss_g_male_high_6", 371803, false)
                .is_none(),
            "the male player does not request a female-only event"
        );
        index
            .mixes
            .insert("ss_g_male_high_6/vo/371802_m".into(), mix);
        assert!(
            index
                .voice_event("ss_g_male_high_6", 371802, true)
                .is_some(),
            "female player falls back to the male event when no female event exists"
        );
    }

    /// The audio zones follow the party: a zone's sound entries are held until the party stands in it, the reverb is the
    /// one of the zone the party is in (else the area's), and a music zone's state waits for its delay and then is the
    /// `music_state`; `SetMusicVolumeStateByTag` changes the state a zone sets.
    #[test]
    fn audio_zones_follow_the_party() {
        use dragonage::trigger::Volume;
        let rm = Arc::new(ResMan::new(HashAlgo::Djb2));
        let (mut audio, rx) = AppAudio::offline(rm, Arc::new(Vec::new()), BusGains::default());
        let square = [
            [-5.0, -5.0, 0.0],
            [5.0, -5.0, 0.0],
            [5.0, 5.0, 0.0],
            [-5.0, 5.0, 0.0],
        ];
        let zone = |kind: ZoneKind, tag: &str, preset: &str, x: f32| Zone {
            volume: Volume::new([x, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], &square),
            kind,
            tag: tag.into(),
            preset: preset.into(),
            priority: 0,
            inside: false,
        };
        let params = |decay: f32| ReverbParams::from_eax(decay, 1.0, -1000, 0);
        audio.reverb_table = Some(
            [
                ("cave".to_string(), params(2.9)),
                ("plain".to_string(), params(1.5)),
            ]
            .into_iter()
            .collect(),
        );
        audio.area_reverb = "Plain".into();
        audio.zones = vec![
            zone(ZoneKind::Sounds { first: 0, count: 1 }, "", "Cave", 0.0),
            zone(
                ZoneKind::Music(zones::MusicZone {
                    enter_state: 3,
                    exit_state: 1,
                    enter_delay: 1.5,
                    exit_delay: 0.0,
                }),
                "hall",
                "",
                100.0,
            ),
        ];
        let mut entry = {
            let mut w = aurora::gff3::Gff3Writer::new(
                u32::from_be_bytes(*b"ARE "),
                u32::from_be_bytes(*b"V3.2"),
            );
            let list = w.top().add_list("SoundList");
            list.add_struct(0).add_exostring("Sound", "amb_test_lp");
            let data = w.to_bytes();
            let gff = aurora::gff3::Gff3::parse(&data).expect("parse");
            let list = gff.top().list("SoundList").expect("list");
            let first = list.iter().next().expect("entry");
            ambient_entry(&first).expect("an entry")
        };
        entry.zone = Some(0);
        entry.held = true;
        entry.active = true;
        audio.ambient = vec![entry];
        let reverbs = |rx: &Receiver<Command>| -> Vec<Option<ReverbParams>> {
            rx.try_iter()
                .filter_map(|c| match c {
                    Command::SetReverb(p) => Some(p),
                    _ => None,
                })
                .collect()
        };

        audio.sync_zones([50.0, 0.0, 0.0], None, 0.0);
        assert_eq!(
            reverbs(&rx),
            vec![Some(params(1.5))],
            "outside: the area's reverb"
        );
        assert!(audio.ambient[0].held);
        audio.sync_zones([0.0, 0.0, 0.0], None, 0.0);
        assert_eq!(reverbs(&rx), vec![Some(params(2.9))], "inside: the zone's");
        assert!(!audio.ambient[0].held);
        audio.sync_zones([1.0, 1.0, 0.0], None, 0.0);
        assert!(reverbs(&rx).is_empty(), "no change, no command");
        audio.sync_zones([50.0, 0.0, 0.0], None, 0.0);
        assert!(audio.ambient[0].held, "out again");
        assert_eq!(reverbs(&rx), vec![Some(params(1.5))]);

        // the music zone: the state comes after its delay
        audio.sync_zones([100.0, 0.0, 0.0], None, 0.0);
        assert_eq!(audio.music_zone_state, Some((1.5, 3)));
        audio.advance_music_zone(1.0);
        assert_eq!(audio.music_state, None);
        audio.advance_music_zone(1.0);
        assert_eq!(audio.music_state, Some(3.0));
        audio.set_music_zone_state("hall", 5);
        audio.advance_music_zone(0.0);
        assert_eq!(audio.music_state, Some(5.0), "inside: applied now");
        audio.sync_zones([50.0, 0.0, 0.0], None, 0.0);
        audio.advance_music_zone(0.0);
        assert_eq!(audio.music_state, Some(1.0), "the exit state");
    }

    /// `ActivateSoundByTag` switches the area's ambient entries with the tag, in any case; an empty
    /// tag matches nothing; an entry already in the state asked for does not change.
    #[test]
    fn activate_by_tag_switches_only_the_entries_with_that_tag() {
        let entry = |tag: &str, active: bool| AmbientEntry {
            distance_scale: 1.0,
            pitch: 1.0,
            fade_out_ms: Some(0),
            tag: tag.to_string(),
            sound: "global_amb_glo/x".to_string(),
            emitter: Emitter {
                position: [0.0; 3],
                min_distance: 1.0,
                max_distance: 10.0,
                cone: None,
            },
            gain: 1.0,
            active,
            voice: None,
            unplayable: false,
            zone: None,
            held: false,
            spawn: None,
            spawned: Vec::new(),
            short_spawns: None,
            releasing: Vec::new(),
        };
        let mut entries = vec![
            entry("amb_a", true),
            entry("AMB_A", false),
            entry("amb_b", true),
            entry("", true),
        ];
        assert_eq!(set_ambient_tag(&mut entries, "amb_a", false), vec![0]);
        assert_eq!(set_ambient_tag(&mut entries, "Amb_A", false), vec![]);
        assert_eq!(set_ambient_tag(&mut entries, "amb_a", true), vec![0, 1]);
        assert_eq!(set_ambient_tag(&mut entries, "", false), vec![]);
        assert!(entries[2].active, "another tag is not touched");
        assert!(entries[3].active, "an empty tag matches nothing");
    }

    /// A `SoundList` entry's `Pitch` is an offset in octaves added to the event's (`0x7c23d0`: `+0x480` onto the record's
    /// pitch) and its `MaxDistanceMult` scales both distances of the sound's record: an entry one octave down plays at
    /// half rate, twice as far.
    #[test]
    fn a_sound_list_entry_carries_its_pitch_and_scales_both_distances() {
        let data = {
            let mut w = aurora::gff3::Gff3Writer::new(
                u32::from_be_bytes(*b"ARE "),
                u32::from_be_bytes(*b"V3.2"),
            );
            let list = w.top().add_list("SoundList");
            let e = list.add_struct(0);
            e.add_exostring("Sound", "amb_test_lp");
            e.add_exostring("Tag", "t");
            e.add_double("Pitch", -0.25);
            e.add_double("Volume", -6.0);
            e.add_double("MaxDistanceMult", 2.0);
            w.to_bytes()
        };
        let gff = aurora::gff3::Gff3::parse_expecting(&data, u32::from_be_bytes(*b"ARE "))
            .expect("parse");
        let list = gff.top().list("SoundList").expect("list");
        let entry = ambient_entry(&list.iter().next().expect("entry")).expect("an entry");
        assert!((entry.pitch - 0.5).abs() < 1e-6, "{}", entry.pitch);
        assert_eq!(entry.emitter.min_distance, AMBIENT_MIN_DISTANCE * 2.0);
        assert_eq!(entry.emitter.max_distance, AMBIENT_MAX_DISTANCE * 2.0);
        assert!((entry.gain - 0.501).abs() < 0.001, "-6 dB: {}", entry.gain);
        assert_eq!(pitch_multiplier(0.0), 1.0);
    }

    /// A spawning ambient entry plays when its gap has run out and draws the next gap from its range.
    #[test]
    fn a_spawn_clock_runs_out_and_draws_the_next_gap_from_its_range() {
        let mut clock = SpawnClock {
            left: 2.0,
            min_ms: 2000,
            max_ms: 20000,
        };
        assert!(!clock.tick(1.5, 0.5), "half a second is left");
        assert!(clock.tick(0.5, 0.5), "the gap is up");
        assert!(
            (clock.left - 11.0).abs() < 1e-4,
            "2 s + half of 18 s: {}",
            clock.left
        );
        assert!(clock.tick(11.0, 0.0), "due again");
        assert!(
            (clock.left - 2.0).abs() < 1e-4,
            "the shortest gap: {}",
            clock.left
        );
    }

    /// A sound object loops when it is on or its sample is a `_lp` loop; a one-shot (`_sgl`) that is off plays once.
    /// An on entry that is not playing is started again, a playing one is left alone.
    #[test]
    fn sound_objects_loop_when_on_or_looped_and_restart_when_on() {
        let entry = |sound: &str, active: bool, voice: Option<VoiceId>| AmbientEntry {
            distance_scale: 1.0,
            pitch: 1.0,
            fade_out_ms: Some(0),
            tag: "statue_destroy".to_string(),
            sound: sound.to_string(),
            emitter: Emitter {
                position: [0.0; 3],
                min_distance: 1.0,
                max_distance: 10.0,
                cone: None,
            },
            gain: 1.0,
            active,
            voice,
            unplayable: false,
            zone: None,
            held: false,
            spawn: None,
            spawned: Vec::new(),
            short_spawns: None,
            releasing: Vec::new(),
        };
        let statue = entry("placeables/statue/plc_statue_dest2", false, None);
        assert!(
            !sound_object_loops(&statue),
            "a one-shot that is off plays once"
        );
        assert!(
            !needs_restart(&statue),
            "an off entry is not started by the update"
        );
        let fire = entry("amb_ext_medfire1_lp", false, None);
        assert!(sound_object_loops(&fire), "a `_lp` sample loops");
        assert!(
            sound_object_loops(&entry("firegrowl_sgl", true, None)),
            "an on entry loops"
        );
        assert!(
            needs_restart(&entry("firegrowl_sgl", true, None)),
            "a stopped on entry starts again"
        );
        assert!(!needs_restart(&entry(
            "firegrowl_sgl",
            true,
            Some(VoiceId(1))
        )));
        let mut missing = entry("no_such_sound", true, None);
        missing.unplayable = true;
        assert!(
            !needs_restart(&missing),
            "an entry that could not start is not retried each frame"
        );
    }

    #[test]
    fn the_variant_generator_covers_its_range_and_never_sticks() {
        let mut audio = AppAudio::offline(
            Arc::new(ResMan::new(HashAlgo::Djb2)),
            Arc::new(Vec::new()),
            BusGains::default(),
        )
        .0;
        assert_ne!(audio.rng, 0);
        let mut seen = [false; 3];
        for _ in 0..200 {
            seen[audio.random(3)] = true;
        }
        assert_eq!(seen, [true; 3]);
    }

    /// Mix `seconds` of audio from `rx` into `out`.
    fn render(mixer: &mut Mixer, rx: &Receiver<Command>, seconds: usize) -> Vec<f32> {
        const BLOCK: usize = 1024;
        let mut out = Vec::new();
        let mut block = vec![0.0f32; BLOCK * 2];
        for _ in 0..(44100 * seconds / BLOCK) {
            mixer.drain(rx);
            mixer.render(&mut block);
            out.extend_from_slice(&block);
        }
        out
    }

    /// A 16-bit PCM WAV file.
    fn write_wav(path: &Path, samples: &[f32], rate: u32, channels: u16) -> std::io::Result<()> {
        let data_len = (samples.len() * 2) as u32;
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            out.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
        }
        std::fs::write(path, out)
    }

    mod real_data {
        //! Needs a Dragon Age: Origins install in `DAO_PATH`. Run with `cargo test -- --ignored`.
        use super::*;

        #[test]
        #[ignore = "needs DAO_PATH with the retail Redcliffe and Tower of Ishal sound banks"]
        fn positioned_voice_and_wind_follow_their_authored_distance_curves() {
            let dir = game_dir().expect("DAO_PATH");
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let index = SoundIndex::build(&rm, &names);
            let (voice, _) = index
                .voice_event("arl100cr_doomsayer", 165759, false)
                .unwrap();
            let wind = &index.mixes["tower_level_4/interior_ambience/amb_int_wndystonermtone_lp"];
            let voice = voice.distance_gain.unwrap();
            assert_eq!(voice.limits, [0.0, 30.0]);
            for (distance, expected) in [
                (0.0, 1.0),
                (2.0, 0.9748),
                (5.0, 0.859375),
                (10.0, 0.5500003),
                (15.0, 0.24062537),
                (20.0, 0.1),
                (25.0, 0.05000008),
                (30.0, 0.0),
            ] {
                let actual = voice.at(distance / 30.0);
                assert!(
                    (actual - expected).abs() < 1e-6,
                    "voice at {distance} m: {actual}"
                );
            }
            let wind = wind.distance_gain.as_ref().unwrap();
            assert_eq!(wind.limits, [0.0, 2.0]);
            for (distance, expected) in [
                (0.0, 1.0),
                (0.5, 0.84375),
                (1.0, 0.5),
                (1.75, 0.04296875),
                (2.0, 0.0),
            ] {
                let actual = wind.at(distance / 2.0);
                assert!(
                    (actual - expected).abs() < 1e-6,
                    "wind at {distance} m: {actual}"
                );
            }
        }

        #[test]
        #[ignore = "needs DAO_PATH with the retail Redcliffe and Tower of Ishal sound banks"]
        fn windy_room_lifecycle() {
            const BLOCK: usize = 512;
            const RATE: u32 = 44_100;
            const PLAYING: usize = 2300;
            let dir = game_dir().expect("DAO_PATH");
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let rm = Arc::new(rm);
            let names = Arc::new(names);
            for (area, fade_out_ms) in [("arl110ar_chantry", 34), ("pre440ar_tower_level_4", 0)] {
                let release_frames = (RATE * fade_out_ms / 1000) as usize;
                let (mut audio, rx) =
                    AppAudio::offline(rm.clone(), names.clone(), BusGains::default());
                let mut world = World::new(rm.clone());
                let actor = world.create_fake_pc();
                world.enter_module(actor);
                audio.rng = 1;
                audio.enter_area(area);
                let entry = audio
                    .ambient
                    .iter()
                    .find(|emitter| emitter.sound.ends_with("/amb_int_wndystonermtone_lp"))
                    .expect("authored wind emitter");
                let at = entry.emitter.position;
                let event = entry.sound.clone();
                let tag = entry.tag.clone();
                let zone = entry.zone.expect("authored wind sound zone");
                assert_eq!(entry.fade_out_ms, Some(fade_out_ms));
                assert!(audio.zones[zone].volume.contains(at));
                let (_, definition) = audio.index().multi_event(&event).unwrap();
                assert_eq!(definition.mode, PlayMode::RandomNoRepeat);
                let waves: Vec<_> = definition
                    .waves
                    .iter()
                    .flatten()
                    .map(|wave| {
                        let data = rm
                            .get(&wave.bank, filetype::from_extension("fsb").unwrap())
                            .unwrap();
                        let bank = media::fsb::FsbBank::parse(&data).unwrap();
                        let decoded = bank.decode(bank.find(&wave.wave).unwrap()).unwrap();
                        (wave.wave.clone(), decoded)
                    })
                    .collect();
                assert_eq!(waves.len(), 4);
                let variant = |source: &Source| {
                    let Source::Buffer(pcm) = source else {
                        return None;
                    };
                    waves.iter().position(|(_, sample)| {
                        sample.sample_rate == pcm.sample_rate
                            && sample.channels == pcm.channels
                            && sample.samples.len() == pcm.samples.len()
                            && sample.samples[..4096] == pcm.samples[..4096]
                    })
                };
                world.object_mut(actor).unwrap().position = at;
                let mut mixer = Mixer::new(RATE, 2);
                mixer.apply(Command::SetListener(Listener {
                    position: at,
                    ..Default::default()
                }));
                let mut ids = Vec::new();
                let mut starts = Vec::new();
                let mut loops = Vec::new();
                let mut choices = Vec::new();
                let mut samples = vec![0.0; (8 + PLAYING) * BLOCK * 2];
                let dt = Duration::from_secs_f64(BLOCK as f64 / RATE as f64);
                let mut mix_time = Duration::ZERO;
                let mut update_time = Duration::ZERO;
                let mut early = Vec::new();
                let mut end_blocks = Vec::new();
                for (block, output) in samples.chunks_exact_mut(BLOCK * 2).enumerate().skip(8) {
                    audio.last_tick = Instant::now() - dt;
                    let now = Instant::now();
                    audio.apply(Vec::new(), &world);
                    update_time += now.elapsed();
                    for command in rx.try_iter() {
                        match &command {
                            Command::Play {
                                id, params, source, ..
                            } => {
                                let Some(index) = variant(source) else {
                                    continue;
                                };
                                assert_eq!(params.emitter.unwrap().position, at);
                                choices.push(index + 1);
                                let sample = &waves[index].1;
                                if !params.looping {
                                    let frames = sample.samples.len() / sample.channels as usize;
                                    let duration = (frames as f64 * RATE as f64
                                        / (sample.sample_rate as f64 * params.pitch as f64))
                                        .ceil()
                                        as usize;
                                    end_blocks.push(block - 8 + duration.div_ceil(BLOCK));
                                }
                                ids.push(*id);
                                starts.push(block - 8);
                                loops.push(params.looping);
                            }
                            Command::Stop(id) | Command::Release(id, _) if ids.contains(id) => {}
                            _ => continue,
                        }
                        mixer.apply(command);
                    }
                    let now = Instant::now();
                    mixer.render(output);
                    mix_time += now.elapsed();
                    assert!(mixer.active_voices() <= 3, "{area}: exceeded the FEV cap");
                    if block < 24 {
                        early.push(mixer.active_voices());
                    }
                }
                let before = mixer.active_voices();
                assert_eq!(
                    &early[..3],
                    &[2, 3, 3],
                    "{area}: original first two updates"
                );
                assert_eq!(before, 3, "{area}: still layered after 2300 updates");
                assert_eq!(
                    starts.len(),
                    6,
                    "{area}: three initial voices and three replacements"
                );
                assert!(loops.iter().all(|&looping| !looping));
                assert!(choices.windows(2).all(|pair| pair[0] != pair[1]));
                let mut first_ends = end_blocks[..3].to_vec();
                first_ends.sort_unstable();
                for (&start, expected) in starts[3..].iter().zip(first_ends) {
                    assert!(
                        (expected.saturating_sub(1)..=expected + 2).contains(&start),
                        "{area}: replaced at block {start}, expected sample end at {expected}"
                    );
                }
                assert!(samples.iter().any(|&s| s != 0.0));
                world.object_mut(actor).unwrap().position = [1000.0; 3];
                audio.apply(Vec::new(), &world);
                let stopped: Vec<_> = rx
                    .try_iter()
                    .filter_map(|command| {
                        let id = match command {
                            Command::Stop(id) if fade_out_ms == 0 => id,
                            Command::Release(id, ms) if ms == fade_out_ms => id,
                            _ => return None,
                        };
                        ids.contains(&id).then(|| {
                            mixer.apply(command);
                            id
                        })
                    })
                    .collect();
                let mut tail = vec![0.0; 64 * BLOCK * 2];
                mixer.render(&mut tail);
                let (release, silence) = tail.split_at(release_frames * 2);
                assert_eq!(release.iter().any(|&s| s != 0.0), fade_out_ms != 0);
                assert!(
                    silence.iter().all(|&s| s == 0.0),
                    "{area}: wind continued outside the zone"
                );
                assert_eq!(mixer.active_voices(), 0);
                assert_eq!(stopped.len(), 3);
                assert!(!audio.zones[zone].inside);
                let mut clear = [0.0; 2];
                audio.last_tick = Instant::now() - dt;
                audio.apply(Vec::new(), &world);
                for command in rx.try_iter() {
                    if matches!(&command, Command::Play { source, .. } if variant(source).is_some())
                    {
                        mixer.apply(command);
                    }
                }
                mixer.render(&mut clear);
                assert_eq!(
                    mixer.active_voices(),
                    0,
                    "{area}: wind restarted from outside the zone"
                );
                // Explicit stops release all the waves of the new activation.
                world.object_mut(actor).unwrap().position = at;
                for _ in 0..2 {
                    audio.last_tick = Instant::now() - dt;
                    audio.apply(Vec::new(), &world);
                    for command in rx.try_iter() {
                        if let Command::Play { id, source, .. } = &command {
                            if variant(source).is_some() {
                                ids.push(*id);
                                mixer.apply(command);
                            }
                        }
                    }
                }
                assert_eq!(mixer.active_voices(), 3);
                audio.apply(vec![SoundRequest::StopObject { tag: tag.clone() }], &world);
                for command in rx.try_iter() {
                    if matches!(&command, Command::Release(id, ms) if *ms == fade_out_ms && ids.contains(id))
                        || matches!(&command, Command::Stop(id) if fade_out_ms == 0 && ids.contains(id))
                    {
                        mixer.apply(command);
                    }
                }
                let mut explicit = vec![0.0; (release_frames + 1) * 2];
                mixer.render(&mut explicit);
                assert_eq!(mixer.active_voices(), 0, "{area}: explicit object stop");
                assert_eq!(
                    explicit[..release_frames * 2].iter().any(|&s| s != 0.0),
                    fade_out_ms != 0
                );
                assert_eq!(explicit[release_frames * 2..], [0.0; 2]);
                eprintln!(
                    "{area} tag={tag} early={early:?} starts={starts:?} waves={choices:?} looping={loops:?} before-exit={before} stops={} release-frames={release_frames} mixer-us={} update-us={}",
                    stopped.len(),
                    mix_time.as_micros(),
                    update_time.as_micros()
                );
                if let Some(dir) = std::env::var_os("WIND_CAPTURE_DIR") {
                    samples.extend(tail);
                    write_wav(
                        &Path::new(&dir).join(format!("{area}.wav")),
                        &samples,
                        RATE,
                        2,
                    )
                    .unwrap();
                }
            }
        }

        fn game_dir() -> Option<std::path::PathBuf> {
            let dir = std::env::var_os("DAO_PATH").map(std::path::PathBuf::from);
            if dir.is_none() {
                eprintln!("DAO_PATH is not set; skipping");
            }
            dir
        }

        /// Compare the played sample against a fresh decoder voice at the independently read
        /// FEV gain and rate. Identical PCM with the wrong rate or attenuation diverges here.
        fn assert_mixed_voice(
            rx: &Receiver<Command>,
            expected_gain: f32,
            expected_pitch: f32,
            bus: Bus,
            front_mix: [f32; 2],
        ) {
            let (id, source, params) = rx
                .try_iter()
                .find_map(|cmd| match cmd {
                    Command::Play {
                        id,
                        source: Source::Buffer(pcm),
                        params,
                        ..
                    } => Some((id, pcm, params)),
                    _ => None,
                })
                .expect("a decoded voice");
            assert_eq!(params.bus, bus);
            let mut actual = Mixer::new(44_100, 2);
            actual.apply(Command::Play {
                id,
                source: Source::Buffer(source.clone()),
                params,
                lifetime: None,
            });
            let mut expected = Mixer::new(44_100, 2);
            expected.apply(Command::Play {
                id,
                source: Source::Buffer(source),
                lifetime: None,
                params: PlayParams {
                    bus,
                    gain: expected_gain,
                    pitch: expected_pitch,
                    front_mix,
                    ..Default::default()
                },
            });
            let mut played = vec![0.0; 44_100];
            let mut reference = vec![0.0; played.len()];
            actual.render(&mut played);
            expected.render(&mut reference);
            let peak = reference
                .iter()
                .copied()
                .fold(0.0_f32, |p, x| p.max(x.abs()));
            assert!(peak > 1e-5, "the comparison has audible samples");
            let error = played
                .iter()
                .zip(&reference)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(error <= peak * 0.0001, "mixed peak {peak}, error {error}");
        }

        #[test]
        #[ignore = "requires the retail Origins sound banks in DAO_PATH"]
        fn retail_events_mix_authored_level_pitch_distance_and_category() {
            let dir = game_dir().expect("DAO_PATH");
            let (rm, mut names) = aurora::dao::index_dao_with_names(&dir).unwrap();
            names.retain(|(name, _)| {
                matches!(
                    name.as_str(),
                    "global_amb_glo"
                        | "glo_gui"
                        | "gui"
                        | "vfx_spells"
                        | "vfx_spells_mp3"
                        | "ss_g_male_high_6"
                        | "audio_categories"
                )
            });
            let rm = Arc::new(rm);
            let world = World::new(rm.clone());
            let (mut audio, rx) = AppAudio::offline(rm, Arc::new(names), BusGains::default());
            // On the listener's centreline, 30 m is halfway to the waterwheel's authored
            // 30 m maximum after the area's 2x distance multiplier.
            let emitter = Emitter {
                position: [0., 0., -30.],
                min_distance: 2.,
                max_distance: 25.,
                cone: None,
            };
            let params = PlayParams {
                emitter: Some(emitter),
                ..Default::default()
            };
            audio.play_event("global_amb_glo/exterior_ambience/3d_placeables/waterwheel_emitter/amb_waterwheel_lp", params.clone(), 2.).unwrap();
            assert_mixed_voice(&rx, 0.5011872 * 0.5, 1., Bus::Sfx, [0.707946; 2]);
            // Two 2D events ignore the same position. Level-up's normalized +0.0375 is +0.15 octave.
            audio
                .play_event("glo_gui/gui/gui_button_generic1", params.clone(), 1.)
                .unwrap();
            assert_mixed_voice(&rx, 0.04466836, 1., Bus::Sfx, [0.501187; 2]);
            audio
                .play_event("vfx_spells/vfx_new/custom/level_up_v2", params, 1.)
                .unwrap();
            assert_mixed_voice(
                &rx,
                0.70794576,
                0.15_f32.exp2(),
                Bus::Sfx,
                [0.266993, 0.257632],
            );
            audio
                .play_name("glo_gui/gui/gui_store_open", Bus::Sfx, false, None, 1.0)
                .unwrap();
            assert_mixed_voice(&rx, 0.085605174, 1., Bus::Sfx, [0.0606038, 1.0]);
            // The sound set's programmer-selected placeholder is -6 dB, and the shared
            // all_lines_list puts this death in VOconversation, whose category gain is neutral.
            audio
                .play_set(
                    &world,
                    nwscript::ObjectId::INVALID,
                    "ss_g_male_high_6",
                    1800,
                )
                .unwrap();
            assert_mixed_voice(&rx, 0.5011872, 1., Bus::Voice, [0.707946; 2]);
        }

        #[test]
        #[ignore = "requires the retail Origins music banks in DAO_PATH"]
        fn retail_streamed_music_keeps_authored_gain_after_a_fade() {
            let dir = game_dir().expect("DAO_PATH");
            let (rm, mut names) = aurora::dao::index_dao_with_names(&dir).unwrap();
            names.retain(|(name, _)| {
                matches!(
                    name.as_str(),
                    "music" | "music_bank_strm_new" | "audio_categories"
                )
            });
            let (mut audio, rx) =
                AppAudio::offline(Arc::new(rm), Arc::new(names), BusGains::default());
            let preset = "music\\Human_noble_origin";
            audio.play_music(preset);
            let fade_in = audio.music_index.as_ref().unwrap().main_fade_in(preset);
            assert_eq!(fade_in, Some(4.0));
            audio.advance_music(fade_in.unwrap());
            let mut actual = Mixer::new(44_100, 2);
            actual.drain(&rx);
            assert_eq!(actual.active_voices(), 1);
            let track = audio.music_index.as_ref().unwrap().track(preset).unwrap();
            let stream = audio.open_track(track).unwrap();
            let mut reference = Mixer::new(44_100, 2);
            // The main event is -8 dB and its single-entry definition is -6 dB.
            reference.apply(Command::Play {
                id: VoiceId(1),
                source: Source::Stream(Box::new(stream)),
                lifetime: None,
                params: PlayParams {
                    bus: Bus::Music,
                    gain: 0.3981072 * 0.5011872,
                    ..Default::default()
                },
            });
            let mut played = vec![0.; 44_100 * 2];
            let mut wanted = vec![0.; played.len()];
            actual.render(&mut played);
            reference.render(&mut wanted);
            let peak = wanted.iter().copied().fold(0.0_f32, |p, x| p.max(x.abs()));
            assert!(peak > 1e-5);
            let error = played
                .iter()
                .zip(wanted)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(error <= peak * 0.0001, "mixed peak {peak}, error {error}");
        }

        #[test]
        #[ignore = "requires the retail Origins music banks in DAO_PATH"]
        fn retail_redcliffe_night_stream_uses_the_authored_variants_and_gain() {
            let dir = game_dir().expect("DAO_PATH");
            let (rm, mut names) = aurora::dao::index_dao_with_names(&dir).unwrap();
            names.retain(|(name, _)| {
                matches!(
                    name.as_str(),
                    "music" | "music_bank_strm_new" | "audio_categories"
                )
            });
            let (mut audio, rx) =
                AppAudio::offline(Arc::new(rm), Arc::new(names), BusGains::default());
            let preset = "music\\ARL_Eamon_village_night";
            let event = "music/arl_eamon_village_night/main";
            let (_, definition) = audio
                .index()
                .multi_event(event)
                .expect("night theme definition");
            assert_eq!(definition.mode, PlayMode::Random);
            assert_eq!(definition.waves.len(), 2);
            assert!(definition.waves.iter().all(Option::is_some));
            let gain = audio.index().mixes[event].gain * 0.70794576;

            audio.play_music(preset);
            assert_eq!(
                audio.pick_state.len(),
                1,
                "the track used the event's sample choice"
            );
            let params = rx
                .try_iter()
                .find_map(|command| {
                    if let Command::Play {
                        source: Source::Stream(_),
                        params,
                        ..
                    } = command
                    {
                        return Some(params);
                    }
                    None
                })
                .expect("night music stream");
            assert_eq!(params.bus, Bus::Music);
            // FMOD's channel reports the authored -3 dB sample level in the independent control.
            assert!(
                (params.source_gain - gain).abs() < 1e-6,
                "{}",
                params.source_gain
            );
        }

        #[test]
        #[ignore]
        fn resolves_and_mixes_real_sounds() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let rm = Arc::new(rm);
            let (mut audio, rx) =
                AppAudio::offline(rm.clone(), Arc::new(names), BusGains::default());

            // Ten sample names and ten event names, all from the index.
            let start = Instant::now();
            let index = audio.index();
            eprintln!("index: {:?}", index.stats);
            let mut samples: Vec<&String> =
                index.samples.keys().filter(|k| !k.contains('/')).collect();
            samples.sort();
            let mut events: Vec<&String> = index.events.keys().collect();
            events.sort();
            let picks: Vec<String> = samples
                .iter()
                .step_by(samples.len() / 10)
                .take(10)
                .chain(events.iter().step_by(events.len() / 10).take(10))
                .map(|s| s.to_string())
                .collect();
            assert_eq!(picks.len(), 20);
            eprintln!("resolving: {picks:?}");

            let start_play = Instant::now();
            for name in &picks {
                let id = audio.play_name(name, Bus::Sfx, false, None, 0.25);
                assert!(id.is_some(), "{name} plays");
            }
            eprintln!(
                "started 20 sounds in {:.2?} (index and decode included, {:.2?} total)",
                start_play.elapsed(),
                start.elapsed()
            );

            let mut mixer = Mixer::new(44100, 2);
            let samples = render(&mut mixer, &rx, 6);
            let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
            let peak = samples.iter().fold(0.0f32, |p, s| p.max(s.abs()));
            eprintln!(
                "mix: rms {rms:.4}, peak {peak:.3}, {} voices left",
                mixer.active_voices()
            );
            let path = std::env::temp_dir().join("origins_engine_audio_real.wav");
            write_wav(&path, &samples, 44100, 2).expect("write WAV");
            eprintln!("wrote {}", path.display());
            assert!(rms > 0.001, "the mix is not silent");
        }

        /// Pass 682: the install's `SoundList` entries by the fields `0x7c23d0` (the sound object's start) applies, and the
        /// audio's `ambient_entry` reads the same way: Volume (dB, only below 0 changes the level), Pitch (added to the
        /// event's), MaxDistanceMult (nothing below or at 0 is applied), the cone fields.
        #[test]
        #[ignore]
        fn soundlist_fields_in_install() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let are = filetype::from_extension("are").expect("are type");
            let mut counts = std::collections::BTreeMap::<String, usize>::new();
            let mut entries = 0;
            for (name, _) in names.iter().filter(|(_, t)| *t == are) {
                let Ok(data) = rm.get(name, are) else {
                    continue;
                };
                let Ok(gff) =
                    aurora::gff3::Gff3::parse_expecting(&data, u32::from_be_bytes(*b"ARE "))
                else {
                    continue;
                };
                let Ok(list) = gff.top().list("SoundList") else {
                    continue;
                };
                for entry in list.iter() {
                    entries += 1;
                    let field = |label: &str| entry.get_double(label).ok().flatten();
                    let sign = |v: Option<f64>| match v {
                        None => "missing",
                        Some(v) if v > 1e-6 => "above 0",
                        Some(v) if v < -1e-6 => "below 0",
                        Some(_) => "0",
                    };
                    *counts
                        .entry(format!("Volume {}", sign(field("Volume"))))
                        .or_default() += 1;
                    *counts
                        .entry(format!("Pitch {}", sign(field("Pitch"))))
                        .or_default() += 1;
                    *counts
                        .entry(format!(
                            "MaxDistanceMult {}",
                            sign(field("MaxDistanceMult"))
                        ))
                        .or_default() += 1;
                    for cone in ["ConeInside", "ConeOutside", "ConeVolume"] {
                        *counts
                            .entry(format!("{cone} {}", sign(field(cone))))
                            .or_default() += 1;
                    }
                    let mult = field("MaxDistanceMult");
                    if mult.is_some_and(|m| (m - 1.0).abs() > 1e-6) {
                        *counts.entry("MaxDistanceMult not 1".into()).or_default() += 1;
                    }
                }
            }
            eprintln!("SOUNDLIST {entries} entries");
            for (k, v) in &counts {
                eprintln!("SOUNDLIST {k}: {v}");
            }
        }

        /// Stop the stinger the combat switch started, so a test can count the music voices.
        fn silence_stinger(audio: &mut AppAudio) {
            if let Some(id) = audio.stinger.take() {
                audio.commands.stop(id);
            }
        }

        /// Mix `seconds` like [`render`], moving the music crossfade on by each block's duration.
        fn render_with_music(
            audio: &mut AppAudio,
            mixer: &mut Mixer,
            rx: &Receiver<Command>,
            seconds: usize,
        ) -> Vec<f32> {
            const BLOCK: usize = 1024;
            let mut out = Vec::new();
            let mut block = vec![0.0f32; BLOCK * 2];
            for _ in 0..(44100 * seconds / BLOCK) {
                audio.advance_music(BLOCK as f32 / 44100.0);
                mixer.drain(rx);
                mixer.render(&mut block);
                out.extend_from_slice(&block);
            }
            out
        }

        #[test]
        #[ignore]
        fn renders_ten_seconds_of_area_music() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (mut audio, rx) =
                AppAudio::offline(Arc::new(rm), Arc::new(names), BusGains::default());
            let out_dir = std::env::var_os("ORIGINS_MUSIC_OUT")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let mut mixer = Mixer::new(44100, 2);
            // Music only: the area's ambience still starts, but its buses are silent.
            audio.commands.set_bus_muted(Bus::Sfx, true);
            // One area per origin preset that has a track.
            for area in [
                "bhn100ar_castle_cousland",
                "bed200ar_dalish_camp",
                "bdn100ar_nobles_quarter",
            ] {
                let start = Instant::now();
                audio.enter_area(area);
                // Audition an authored active state without moving the party into a music zone.
                let (preset, _) = audio.music.as_ref().expect("area started its music");
                let index = audio.music_index.as_ref().unwrap();
                let state = (0..=15)
                    .map(|state| state as f32)
                    .find(|&state| index.main_audible(preset, state))
                    .expect("a playable music state");
                audio.set_music_state(state);
                // Let the longest authored entrance complete, then render 10 s of the track.
                render_with_music(&mut audio, &mut mixer, &rx, 5);
                let clipped_before = mixer.clipped_samples();
                let samples = render_with_music(&mut audio, &mut mixer, &rx, 10);
                let rms =
                    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
                let peak = samples.iter().fold(0.0f32, |p, s| p.max(s.abs()));
                let clipped = mixer.clipped_samples() - clipped_before;
                eprintln!(
                    "{area}: rms {rms:.4}, peak {peak:.3}, clipped {clipped}, {} voices, rendered in {:.2?}",
                    mixer.active_voices(),
                    start.elapsed()
                );
                let path = out_dir.join(format!("origins_engine_music_{area}.wav"));
                write_wav(&path, &samples, 44100, 2).expect("write WAV");
                eprintln!("wrote {}", path.display());
                let (preset, _) = audio.music.as_ref().expect("area started its music");
                let (group, _) = audio
                    .music_index
                    .as_ref()
                    .unwrap()
                    .track_event(preset, false)
                    .unwrap();
                let event = format!("music/{group}/main");
                let mut authored = PlayParams::default();
                audio.apply_event_mix(&event, &mut authored, 1.0);
                // The original smoke test measured a unity-gain stream; the authored event and
                // sound definition now attenuate it (Cousland's main track totals -14 dB).
                assert!(
                    authored.source_gain > 0.0 && rms > 0.01 * authored.source_gain,
                    "{area}: silent music at authored gain {}",
                    authored.source_gain
                );
                assert!(
                    peak <= 1.0 && clipped == 0,
                    "{area}: the mix clips ({clipped} samples)"
                );
            }
        }

        #[test]
        #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
        fn the_frontend_plays_the_menu_and_character_creation_music_events() {
            let dir = game_dir().expect("DAO_PATH");
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
            let (mut audio, rx) =
                AppAudio::offline(Arc::new(rm), Arc::new(names), BusGains::default());
            let mut mixer = Mixer::new(48_000, 2);

            for (creating, event, track) in [
                (false, "music/_menu/main", "Main_Theme"),
                (true, "music/_menu/chargen", "chargen_stem"),
                (false, "music/_menu/main", "Main_Theme"),
            ] {
                audio.update_frontend(creating, 2.0);
                let (preset, _) = audio.music.as_ref().expect("a front-end music stream");
                let index = audio.music_index.as_ref().unwrap();
                let (path, wave) = index.main_playback(preset).unwrap();
                assert_eq!(path, event);
                assert!(wave.wave.to_ascii_lowercase().contains(&track.to_ascii_lowercase()));
                mixer.drain(&rx);
                let mut samples = vec![0.0; 48_000 * 2 * 3];
                mixer.render(&mut samples);
                assert!(samples.iter().any(|sample| sample.abs() > 0.001), "{path} is silent");
            }
        }

        #[test]
        #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
        fn leaving_gameplay_clears_paused_and_playing_voices_before_menu_music() {
            let dir = game_dir().expect("DAO_PATH");
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
            let rm = Arc::new(rm);
            let world = World::new(rm.clone());
            let (mut audio, rx) =
                AppAudio::offline(rm, Arc::new(names), BusGains::default());
            let mut mixer = Mixer::new(48_000, 2);
            let speaker = ObjectId(1);
            assert!(audio.play_bark(&world, speaker, "arl100cr_doomsayer", 165760).is_some());
            audio.play_line(&world, ObjectId(2), "alistair_main", 234578);
            audio.pause_barks(true);
            mixer.drain(&rx);
            assert_eq!(mixer.active_voices(), 2);

            audio.leave_world();
            mixer.drain(&rx);
            assert_eq!(mixer.active_voices(), 0);
            assert!(!audio.bark_playing(speaker));
            assert!(!audio.line_voice_playing());

            audio.update_frontend(false, 2.0);
            mixer.drain(&rx);
            assert_eq!(mixer.active_voices(), 1);
            let mut samples = vec![0.0; 48_000 * 2 * 3];
            mixer.render(&mut samples);
            assert!(samples.iter().any(|sample| sample.abs() > 0.001));
        }

        #[test]
        #[ignore]
        fn reports_which_music_presets_have_a_track() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (mut audio, _rx) =
                AppAudio::offline(Arc::new(rm), Arc::new(names), BusGains::default());
            audio.ensure_index();
            let music = audio.music_index.as_ref().expect("music index");
            eprintln!(
                "music groups {}, with a track {}",
                music.groups,
                music.matched()
            );
            eprintln!("without a track: {:?}", music.unmatched);
            for preset in [
                "music\\Human_noble_origin",
                "music\\Dalish_Elf_Origin",
                "music\\Dwarf_Noble_Origin",
                "music\\City_Elf_Origin",
                "music\\Mage Origin",
                "music\\Lothering",
                "music\\ARL_Eamon_village_day",
                "music\\Paragon",
            ] {
                eprintln!(
                    "{preset}: {:?}",
                    music
                        .track(preset)
                        .map(|w| (w.bank.as_str(), w.wave.as_str()))
                );
            }
        }

        /// How many areas have a music track: the preset of each ARE, looked up in the music index.
        #[test]
        #[ignore]
        fn counts_areas_with_a_music_track() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let (mut audio, _rx) =
                AppAudio::offline(rm.clone(), names.clone(), BusGains::default());
            audio.ensure_index();
            let music = audio.music_index.as_ref().expect("music index");
            let are = filetype::from_extension("are").expect("ARE file type");
            let (mut areas, mut with_preset, mut with_track) = (0, 0, 0);
            let mut without: Vec<String> = Vec::new();
            for (name, ty) in names.iter().filter(|(_, ty)| *ty == are) {
                areas += 1;
                let Ok(data) = rm.get(name, *ty) else {
                    continue;
                };
                let Ok(gff) = Gff3::parse(&data) else {
                    continue;
                };
                let preset = gff
                    .top()
                    .get_string("MusicPreset")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                if preset.is_empty() {
                    continue;
                }
                with_preset += 1;
                if music.track(&preset).is_some() {
                    with_track += 1;
                } else if without.len() < 40 {
                    without.push(preset);
                }
            }
            eprintln!(
                "areas {areas}, with a music preset {with_preset}, with a track {with_track}"
            );
            eprintln!("presets without a track (first 40): {without:?}");
            assert!(with_track > 0, "no area has a music track");
        }

        /// How many active ambience entries of the areas resolve to a sample or event.
        #[test]
        #[ignore]
        fn counts_area_ambience_entries_that_resolve() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let (mut audio, _rx) =
                AppAudio::offline(rm.clone(), names.clone(), BusGains::default());
            audio.ensure_index();
            let are = filetype::from_extension("are").expect("ARE file type");
            let (mut entries, mut resolved) = (0, 0);
            let mut unresolved: Vec<String> = Vec::new();
            for (name, ty) in names.iter().filter(|(_, ty)| *ty == are) {
                let Ok(data) = rm.get(name, *ty) else {
                    continue;
                };
                let Ok(gff) = Gff3::parse(&data) else {
                    continue;
                };
                let Ok(list) = gff.top().list("SoundList") else {
                    continue;
                };
                for entry in list.iter() {
                    if entry.get_sint("Active").ok().flatten().unwrap_or(0) == 0 {
                        continue;
                    }
                    let Some(sound) = entry.get_string("Sound").ok().flatten() else {
                        continue;
                    };
                    entries += 1;
                    if audio.index().resolve(&sound).is_some() {
                        resolved += 1;
                    } else if unresolved.len() < 10 {
                        unresolved.push(sound);
                    }
                }
            }
            eprintln!("active ambience entries {entries}, resolved {resolved}");
            eprintln!("first unresolved: {unresolved:?}");
        }

        /// The UI click of a button, the options' SFX switch and sliders: the click resolves to a
        /// sample, and the bus gains follow the settings.
        #[test]
        #[ignore]
        fn ui_clicks_resolve_and_the_option_buses_are_set() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let world = World::new(rm.clone());
            let (mut audio, rx) = AppAudio::offline(rm, names, BusGains::default());
            let event = audio
                .gui_sound(1)
                .expect("ST_BUTTON (1) has a click in sound_gui");
            eprintln!("button click: {event}");
            assert!(audio.index().resolve(&event).is_some(), "{event} resolves");
            audio.play_gui_sound(1, "");
            audio.apply(Vec::new(), &world);
            let mut mixer = Mixer::new(44100, 2);
            mixer.drain(&rx);
            assert_eq!(mixer.active_voices(), 1, "the click plays");

            let muted = AudioOptions {
                sfx: Some(0.5),
                sfx_off: true,
                ..AudioOptions::NONE
            };
            audio.apply_options_from(muted);
            let gains: Vec<(Bus, f32)> = rx
                .try_iter()
                .filter_map(|c| match c {
                    Command::SetBusGain(bus, gain) => Some((bus, gain)),
                    _ => None,
                })
                .collect();
            eprintln!("bus gains set: {gains:?}");
            assert!(
                gains.contains(&(Bus::Sfx, 0.0)),
                "the SFX switch mutes the bus"
            );
            assert!(
                gains.contains(&(Bus::Music, 1.0)),
                "the other buses keep their gains"
            );
        }

        /// `SetMusicIntensity` fades the preset's combat track in over the main track, and back
        /// out at level 0. Human_noble_origin has a decoded combat track (DA_m_denerim_c).
        #[test]
        #[ignore]
        fn combat_layer_fades_in_over_the_main_track() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let world = World::new(rm.clone());
            let (mut audio, rx) = AppAudio::offline(rm, names, BusGains::default());
            let preset = "music\\Human_noble_origin";
            audio.apply(
                vec![SoundRequest::PlayMusic {
                    music: preset.into(),
                }],
                &world,
            );
            audio.ensure_index();
            let combat = audio
                .music_index
                .as_ref()
                .and_then(|m| m.combat_track(preset))
                .map(|w| w.wave.clone());
            eprintln!("combat track: {combat:?}");
            assert_eq!(combat.as_deref(), Some("DA_m_denerim_c.wav"));

            let mut mixer = Mixer::new(44100, 2);
            render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert_eq!(mixer.active_voices(), 1, "the main track alone");

            audio.apply(vec![SoundRequest::MusicIntensity { level: 2 }], &world);
            silence_stinger(&mut audio);
            render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert_eq!(mixer.active_voices(), 2, "the combat layer plays too");
            let layer = audio.layer.as_ref().expect("a layer");
            assert_eq!((layer.gain, layer.target), (0.6, 0.6), "level two faded in");

            audio.apply(vec![SoundRequest::MusicIntensity { level: 0 }], &world);
            silence_stinger(&mut audio);
            render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert!(
                audio.layer.is_none(),
                "the layer stops once it has faded out"
            );
            assert_eq!(mixer.active_voices(), 1, "back to the main track");
        }

        /// The engine's combat layer: a fight (`World::party_in_combat`, set on each frame by
        /// `apply`) fades the preset's combat track in, and the end of the fight fades it out. The
        /// fight is set here on the flag; the world's own check is run by the scripted fight.
        #[test]
        #[ignore]
        fn engine_combat_layer_follows_the_fight() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let world = World::new(rm.clone());
            let (mut audio, rx) = AppAudio::offline(rm, names, BusGains::default());
            audio.apply(
                vec![SoundRequest::PlayMusic {
                    music: "music\\Human_noble_origin".into(),
                }],
                &world,
            );
            let mut mixer = Mixer::new(44100, 2);
            render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert_eq!(mixer.active_voices(), 1, "the main track alone, no fight");

            // The world has no creature in combat here, so `apply` finds none: set the flag as
            // the world would report a fight.
            audio.engine_combat = true;
            audio.sync_layer();
            silence_stinger(&mut audio);
            render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert_eq!(
                mixer.active_voices(),
                2,
                "the combat layer plays in the fight"
            );

            audio.apply(Vec::new(), &world);
            silence_stinger(&mut audio);
            render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert!(
                audio.layer.is_none(),
                "the layer fades out when the fight ends"
            );
            assert_eq!(mixer.active_voices(), 1, "back to the main track");
        }

        /// Pass 227: the events with several waveforms follow their play modes, and the music
        /// stingers are linked. Counts for `gaps/audio-census.md`.
        #[test]
        #[ignore]
        fn multi_waveform_events_and_stingers_on_real_data() {
            use std::collections::BTreeMap;
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let (mut audio, _rx) = AppAudio::offline(rm, names, BusGains::default());
            audio.ensure_index();
            let index = audio.index.as_ref().expect("index");
            let mut by_mode: BTreeMap<String, usize> = BTreeMap::new();
            for key in index.multi.values() {
                let play = &index.plays[key];
                *by_mode.entry(format!("{:?}", play.mode)).or_default() += 1;
            }
            eprintln!(
                "events linked {} of {}; with a choice among 2+ entries: {} ({} definitions); by mode {by_mode:?}",
                index.stats.linked_events,
                index.stats.events,
                index.multi.len(),
                index.plays.len()
            );
            let stingers = index
                .events
                .keys()
                .filter(|k| k.contains("/stingers/"))
                .count();
            eprintln!("stinger events linked: {stingers} of 230");
            assert!(stingers >= 200, "{stingers} stinger events link");
            assert!(!index.multi.is_empty());

            // A footstep event of the base game: random, no repeat. A hundred plays never repeat
            // the sample just played, and use more than one.
            let (key, play) = index
                .multi_event("glo_fly_fs/humanoid/medium/stone")
                .or_else(|| {
                    index
                        .multi
                        .iter()
                        .find(|(path, _)| path.contains("glo_fly_fs") && path.contains("stone"))
                        .and_then(|(path, _)| index.multi_event(path))
                })
                .expect("a stone footstep event with several waveforms");
            assert_eq!(play.mode, media::fev::PlayMode::RandomNoRepeat, "{key:?}");
            let mut state = PickState::default();
            let mut rolls = 0u32;
            let mut rand = move || {
                rolls = rolls.wrapping_mul(1103515245).wrapping_add(12345);
                (rolls >> 16) & 0x7fff
            };
            let picks: Vec<String> = (0..100)
                .map(|_| {
                    play.choose(&mut state, &mut rand)
                        .wave
                        .expect("sample")
                        .wave
                })
                .collect();
            assert!(picks.windows(2).all(|w| w[0] != w[1]), "{picks:?}");
            let distinct: std::collections::BTreeSet<_> = picks.iter().collect();
            assert!(distinct.len() > 1, "{distinct:?}");

            // The stingers of an area group, through the music index.
            let music = audio.music_index.as_ref().expect("music index");
            for kind in ["from_main", "to_main", "to_death"] {
                let event = music
                    .stinger_event("music\\Paragon_anvil", kind)
                    .unwrap_or_else(|| panic!("{kind} stinger"));
                let (_, play) = audio
                    .index
                    .as_ref()
                    .expect("index")
                    .multi_event(&event)
                    .unwrap_or_else(|| panic!("{event} has several entries"));
                assert!(play.waves.len() >= 2, "{event}");
            }
            assert!(music.death_track("music\\Paragon_anvil").is_some());
        }

        /// Pass 227: the combat switch plays the `from_main` and `to_main` stingers, and the
        /// party's death plays `to_death` and the death trail while the main track gives way.
        #[test]
        #[ignore]
        fn combat_and_death_play_their_stingers() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let world = World::new(rm.clone());
            let (mut audio, rx) = AppAudio::offline(rm, names, BusGains::default());
            audio.apply(
                vec![SoundRequest::PlayMusic {
                    music: "music\\Human_noble_origin".into(),
                }],
                &world,
            );
            let mut mixer = Mixer::new(44100, 2);
            render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert!(audio.stinger.is_none(), "no stinger before the fight");

            audio.engine_combat = true;
            audio.sync_layer();
            assert!(
                audio.stinger.is_some(),
                "from_main plays as the fight starts"
            );
            audio.engine_combat = false;
            audio.sync_layer();
            assert!(audio.stinger.is_some(), "to_main plays as it ends");
            audio.stinger = None;

            audio.sync_death(true);
            assert!(
                audio.stinger.is_some(),
                "to_death plays on the party's death"
            );
            assert!(audio.death_trail.is_some(), "so does the death trail");
            render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert_eq!(audio.death_gain, 0.0, "the theme gave way");
            audio.sync_death(false);
            assert!(audio.death_trail.is_none());
            render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert_eq!(audio.death_gain, 1.0, "and is back when the party is up");
        }

        #[test]
        #[ignore = "needs DAO_PATH with Origins audio"]
        fn retail_music_keeps_playing_when_its_group_has_no_requested_theme() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let rm = Arc::new(rm);
            let mut world = World::new(rm.clone());
            let (mut audio, rx) = AppAudio::offline(rm, Arc::new(names), BusGains::default());
            let mut mixer = Mixer::new(44100, 2);
            audio.commands.set_bus_muted(Bus::Sfx, true);

            audio.enter_area("arl101ar_redcliffe_night");
            let (preset, main) = audio.music.clone().expect("Redcliffe nighttime main theme");
            assert_eq!(crate::music::preset_key(&preset), "arl_eamon_village_night");
            let starting = render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert!(starting.iter().all(|&sample| sample == 0.0));
            audio.sync_death(true);
            assert!(
                audio.death_trail.is_some(),
                "the authored death event was accepted"
            );
            assert!(
                audio.stinger.is_none(),
                "there was no outgoing audible event"
            );
            let defeat = render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert!(defeat.iter().all(|&sample| sample == 0.0));
            audio.sync_death(false);
            audio.set_music_state(1.0);
            audio.engine_combat = true;
            audio.sync_layer();
            assert_eq!(audio.music.as_ref().unwrap().1, main);
            assert!(
                audio.layer.is_none(),
                "the day group's combat cue stayed off"
            );
            assert!(audio.stinger.is_none(), "there was no theme switch");
            let samples = render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert!(samples.iter().any(|sample| sample.abs() > 0.001));

            audio.engine_combat = false;
            audio.enter_area("epi300ar_post_coronation");
            let (preset, main) = audio.music.clone().expect("epilogue main theme");
            assert_eq!(crate::music::preset_key(&preset), "epilogue");
            audio.set_music_state(1.0);
            render_with_music(&mut audio, &mut mixer, &rx, 3);
            let actor = world.create_fake_pc();
            assert!(world.kill_creature(actor, actor));
            world.set_party(vec![actor]);
            assert!(world.party_wiped());
            audio.apply(Vec::new(), &world);
            assert_eq!(audio.music.as_ref().unwrap().1, main);
            assert!(audio.death_trail.is_none());
            assert!(audio.stinger.is_none());
            let samples = render_with_music(&mut audio, &mut mixer, &rx, 3);
            assert_eq!(audio.death_gain, 1.0);
            assert!(samples.iter().any(|sample| sample.abs() > 0.001));
        }

        #[test]
        #[ignore = "needs DAO_PATH with Origins audio"]
        fn a_redcliffe_reverb_zone_plays_its_authored_first_reflection() {
            use media::fsb::PcmBuffer;

            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let rm = Arc::new(rm);
            let mut world = World::new(rm.clone());
            let actor = world.create_fake_pc();
            world.enter_module(actor);
            let (mut audio, rx) = AppAudio::offline(rm, Arc::new(names), BusGains::default());
            audio.enter_area("arl101ar_redcliffe_night");

            // The centre of a priority-128 Concert hall trigger in the shipped ARE.
            world.object_mut(actor).unwrap().position = [314.584, 202.279, 10.0];
            audio.apply(Vec::new(), &world);
            assert_eq!(audio.reverb_now, "Concert hall");
            // Isolate the room response from the scene's running voices.
            audio.commands.stop_all();
            let mut mixer = Mixer::new(44100, 2);
            mixer.drain(&rx);
            mixer.render(&mut vec![0.0; 44100 * 2]);
            audio.commands.play(
                Source::Buffer(Arc::new(PcmBuffer {
                    sample_rate: 44100,
                    channels: 2,
                    samples: vec![8192, 8192, 0, 0, 0, 0],
                })),
                PlayParams {
                    bus: Bus::Sfx,
                    ..Default::default()
                },
            );
            mixer.drain(&rx);
            let mut samples = vec![0.0; 3000 * 2];
            mixer.render(&mut samples);
            // The shipped FMOD's direct pulse was 5,792 PCM16 per channel. Its
            // normalized first nine wet samples are the same at each stereo tap.
            let native = [36, 33, 23, 14, 8, 5, 2, 1, 1];
            for (channel, expected_frame) in [880, 1099].into_iter().enumerate() {
                let first = (1..samples.len() / 2)
                    .find(|&frame| samples[2 * frame + channel].abs() > 1e-6)
                    .expect("room reflection");
                assert_eq!(first, expected_frame);
                for (i, expected) in native.into_iter().enumerate() {
                    let actual = samples[2 * (first + i) + channel] / samples[channel] * 5792.0;
                    assert!((actual - expected as f32).abs() <= 1.0, "tap {i}: {actual}");
                }
                let gain = samples[2 * first + channel] / samples[channel];
                eprintln!(
                    "channel {channel}: first reflection at {first} frames, linear gain {gain:.6}"
                );
                let diffuse = (first + 128..samples.len() / 2)
                    .find(|&frame| samples[2 * frame + channel].abs() > 1e-6)
                    .expect("diffuse return");
                assert_eq!(diffuse, [2224, 2255][channel]);
                let diffuse_level = samples[2 * diffuse + channel] / samples[channel] * 5792.0;
                assert!((diffuse_level + 76.0).abs() <= 1.0);
                eprintln!(
                    "channel {channel}: first diffuse sample at {diffuse} frames, normalized PCM16 {diffuse_level:.2}"
                );
            }
        }

        #[test]
        #[ignore = "needs DAO_PATH with the retail Redcliffe night ambience"]
        fn stopping_a_redcliffe_sound_object_stops_all_its_spawned_samples() {
            const RATE: u32 = 44_100;
            const FADE_OUT_MS: u32 = 34;
            const RELEASE_FRAMES: usize = (RATE * FADE_OUT_MS / 1000) as usize;
            let dir = game_dir().expect("DAO_PATH");
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let rm = Arc::new(rm);
            let world = World::new(rm.clone());
            let (mut audio, rx) = AppAudio::offline(rm, Arc::new(names), BusGains::default());
            audio.rng = 1;
            audio.enter_area("arl101ar_redcliffe_night");
            let tag = "amb_wallcrk_sgl";
            let entry = audio
                .ambient
                .iter()
                .position(|entry| entry.tag == tag)
                .unwrap();
            assert_eq!(audio.ambient[entry].fade_out_ms, Some(FADE_OUT_MS));
            let first = audio.ambient[entry]
                .voice
                .expect("placed sample starts on area entry");
            let clock = audio.ambient[entry]
                .spawn
                .as_mut()
                .expect("authored spawn clock");
            // Choose the 600 ms gap from the authored 500–10000 ms range for a deterministic overlap.
            let gap = 0.600;
            assert!((clock.min_ms..=clock.max_ms).contains(&600));
            clock.left = gap;

            // Feed the real, overlapping waveforms into an isolated mixer so other emitters and
            // the scene's music do not obscure the sample that survives the stop.
            let mut mixer = Mixer::new(RATE, 2);
            let retain = |voice, mixer: &mut Mixer| {
                for command in rx.try_iter() {
                    if let Command::Play { id, ref params, .. } = command {
                        if id == voice {
                            mixer.apply(Command::SetListener(Listener {
                                position: params.emitter.expect("placed emitter").position,
                                ..Default::default()
                            }));
                            mixer.apply(command);
                            return;
                        }
                    }
                }
                panic!("missing Play for {voice:?}");
            };
            retain(first, &mut mixer);
            let mut prior = vec![0.0; (gap * RATE as f32) as usize * 2];
            mixer.render(&mut prior);
            assert_eq!(
                mixer.active_voices(),
                1,
                "the first retail sample outlasts its spawn gap"
            );

            audio.last_tick = Instant::now() - Duration::from_secs_f32(gap + 0.001);
            audio.apply(Vec::new(), &world);
            let next = *audio.ambient[entry]
                .spawned
                .last()
                .expect("next sample started");
            assert_ne!(first, next);
            retain(next, &mut mixer);
            assert_eq!(mixer.active_voices(), 2);
            audio.apply(vec![SoundRequest::StopObject { tag: tag.into() }], &world);
            let mut released = Vec::new();
            for command in rx.try_iter() {
                if let Command::Release(id, FADE_OUT_MS) = command {
                    if id == first || id == next {
                        released.push(id);
                        mixer.apply(command);
                    }
                }
            }
            assert_eq!(released.len(), 2);
            assert!(released.contains(&first) && released.contains(&next));
            let mut tail = vec![0.0; (RELEASE_FRAMES + 512) * 2];
            mixer.render(&mut tail);
            let (release, silence) = tail.split_at(RELEASE_FRAMES * 2);
            let peak = release
                .iter()
                .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
            eprintln!(
                "{tag}: {gap:.3}s spawn gap, two releases lasting {RELEASE_FRAMES} frames, peak {peak:.6}"
            );
            assert!(peak > 0.0);
            assert_eq!(mixer.active_voices(), 0);
            assert!(silence.iter().all(|&s| s == 0.0));
        }

        /// The phase sounds of `vfx_base`, as the effects play them: how many of the named events
        /// resolve to a sample, and which banks the others are in. The fireball conjure names three
        /// events in `vfx_spells`, a bank whose sound definitions do not decode (a waveform selector
        /// 1 generator, see `media::fev`), so its events have no sample here.
        #[test]
        #[ignore]
        fn visual_row_sounds_resolve_where_the_bank_decodes() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let gda = filetype::from_extension("gda").expect("gda type");
            let rows = dragonage::vfx::parse_visual_effects(&rm.get("vfx_base", gda).unwrap())
                .expect("vfx_base");
            let (mut audio, _rx) =
                AppAudio::offline(Arc::new(rm), Arc::new(names), BusGains::default());
            let (mut total, mut resolved) = (0usize, 0usize);
            let mut missing: HashMap<String, usize> = HashMap::default();
            for row in &rows {
                for event in [&row.sound_impact, &row.sound_duration, &row.sound_cessation] {
                    if event.is_empty() {
                        continue;
                    }
                    total += 1;
                    if audio.index().resolve(event).is_some() {
                        resolved += 1;
                    } else {
                        let bank = event.split('/').next().unwrap_or_default().to_string();
                        eprintln!("unresolved: row {} {event}", row.id);
                        *missing.entry(bank).or_default() += 1;
                    }
                }
            }
            eprintln!(
                "vfx_base phase sounds: {resolved} of {total} resolve; unresolved by bank {missing:?}"
            );
            // 1,042 of 1,083 in the install. The 41 others: 35 name events that are in no installed
            // FEV, 5 name a bank spelt `x_spells` (the event is `vfx_spells/...`), and 1 is a
            // `glo_fly_plc` event that is in its bank but does not resolve (cause not checked).
            assert!(
                resolved >= 1042,
                "only {resolved} of {total} visual sounds resolve"
            );
        }

        /// A door's state change, made by the same path the scripts use, plays the door's sound
        /// from `placeable_types`, and that event resolves in the install. The campaign's first
        /// area with the castle storage door (`arl220ip_door_storage`) is loaded.
        #[test]
        #[ignore]
        fn door_state_change_plays_its_sound() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let campaigns = dragonage::campaigns::Campaigns::discover(&dir);
            let campaign = campaigns.playable.first().expect("a campaign");
            let area = campaign
                .areas()
                .into_iter()
                .find(|n| n.area.eq_ignore_ascii_case("arl220ar_castle_main_floor"))
                .expect("the castle main floor is in the campaign");
            let mut world = World::new(rm.clone());
            world.set_resource_names(&names);
            world.load_module(campaign).expect("load the module");
            let pc = world.create_fake_pc();
            world.enter_module(pc);
            let area_data = dragonage::area::load_area(&rm, &area.area, &area.environment)
                .expect("load the area");
            world.enter_area(&area_data).expect("enter the area");
            let door = *world
                .objects_with_tag("arl220ip_door_storage")
                .first()
                .expect("the storage door");
            world.take_sound_requests();

            // Open the door, or close it when it is open already: either is a state change. The
            // states are numbers of the door's state table, found by their labels.
            let states = dragonage::placeable_state::StateTable::load(&rm, "StateCnt_Door")
                .expect("the door's state table");
            let open = states.state_of_label("Open").expect("an Open state");
            let closed = states
                .state_of_label("Closed_Unlocked")
                .expect("a closed state");
            world.set_placeable_state(door, open);
            let mut requests = world.take_sound_requests();
            if requests.is_empty() {
                world.set_placeable_state(door, closed);
                requests = world.take_sound_requests();
            }
            eprintln!("door requests: {requests:?}");
            let [SoundRequest::Play { source, sound }] = requests.as_slice() else {
                panic!("one door sound, got {requests:?}");
            };
            assert_eq!(*source, door);
            assert!(sound.starts_with("glo_fly_plc/da_doors/"), "{sound}");

            let (mut audio, rx) = AppAudio::offline(rm, names, BusGains::default());
            assert!(audio.index().resolve(sound).is_some(), "{sound} resolves");
            audio.apply(requests, &world);
            let mut mixer = Mixer::new(44100, 2);
            mixer.drain(&rx);
            assert_eq!(mixer.active_voices(), 1, "the door sound plays");
        }

        /// Areas name FEV events by file and path. The village's waterwheel loop is one of them.
        #[test]
        #[ignore]
        fn resolves_fev_events_by_file_and_path() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (mut audio, _rx) =
                AppAudio::offline(Arc::new(rm), Arc::new(names), BusGains::default());
            let name = "global_amb_glo/exterior_ambience/3d_placeables/waterwheel_emitter/amb_waterwheel_lp";
            let wave = audio.index().resolve(name);
            eprintln!(
                "{name}: {:?}",
                wave.as_ref().map(|w| (w.bank.as_str(), w.wave.as_str()))
            );
            assert!(wave.is_some(), "the waterwheel loop has no sample");
            for bank in ["global_amb_glo", "tower_level_4"] {
                let event = format!("{bank}/interior_ambience/amb_int_wndystonermtone_lp");
                let wave = audio
                    .index()
                    .event(&event)
                    .expect("authored windy room tone");
                assert_eq!(wave.bank, bank);
                assert!(wave.wave.to_ascii_lowercase().ends_with(".wa"), "{wave:?}");
            }
        }

        /// Census of the FEV events the index does not link (pass 223). Every event of every
        /// installed FEV is classified by why it has no sample in the index: prints the counts by
        /// reason, by top-level group and by category, with examples.
        #[test]
        #[ignore]
        fn census_fev_events_by_link_reason() {
            use media::fev::{Event, EventGroup, FevFile};
            use std::collections::BTreeMap;

            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let index = SoundIndex::build(&rm, &names);
            let fsb = filetype::from_extension("fsb");
            let fev_ty = filetype::from_extension("fev");
            let installed_banks: HashSet<String> = names
                .iter()
                .filter(|(_, ty)| Some(*ty) == fsb)
                .map(|(name, _)| name.to_ascii_lowercase())
                .collect();

            /// Events of a group in the order `FevFile::linked_events` lists them: the group's own
            /// events, then its subgroups. Each with its path and its top-level group.
            fn walk<'a>(
                group: &'a EventGroup,
                prefix: &str,
                top: &str,
                out: &mut Vec<(String, String, &'a Event)>,
            ) {
                let base = if prefix.is_empty() {
                    group.name.clone()
                } else {
                    format!("{prefix}/{}", group.name)
                };
                let top = if top.is_empty() {
                    group.name.clone()
                } else {
                    top.to_string()
                };
                for event in &group.events {
                    out.push((format!("{base}/{}", event.name), top.clone(), event));
                }
                for sub in &group.subgroups {
                    walk(sub, &base, &top, out);
                }
            }

            let mut reasons: BTreeMap<&str, usize> = BTreeMap::new();
            let mut examples: BTreeMap<&str, Vec<String>> = BTreeMap::new();
            let mut by_top: BTreeMap<String, (usize, usize)> = BTreeMap::new();
            let mut by_category: BTreeMap<String, (usize, usize)> = BTreeMap::new();
            let (mut files, mut parse_failures, mut partial_files, mut events, mut linked) =
                (0usize, 0usize, 0usize, 0usize, 0usize);
            let mut multi_wave_events = 0usize;
            let mut partial_names = Vec::new();

            for (name, ty) in &names {
                if Some(*ty) != fev_ty {
                    continue;
                }
                files += 1;
                let Ok(data) = rm.get(name, *ty) else {
                    parse_failures += 1;
                    continue;
                };
                let Ok(file) = FevFile::parse(&data) else {
                    parse_failures += 1;
                    continue;
                };
                if !file.warnings.is_empty() {
                    partial_files += 1;
                    partial_names.push(format!("{name}: {}", file.warnings[0]));
                }
                let voice_file = name.starts_with("ss_")
                    || name.starts_with("vo")
                    || name.contains("/vo/")
                    || name.starts_with("vo_");
                let mut walked = Vec::new();
                for group in &file.event_groups {
                    walk(group, "", "", &mut walked);
                }
                let linked_list = file.linked_events();
                assert_eq!(walked.len(), linked_list.len(), "{name}: event order");
                for ((path, top, event), (linked_path, waves)) in walked.iter().zip(&linked_list) {
                    assert_eq!(path, linked_path, "{name}: event order");
                    events += 1;
                    let key = format!("{name}/{path}").to_ascii_lowercase();
                    let category = event
                        .categories
                        .first()
                        .map(|c| c.split('/').next().unwrap_or(c).to_string())
                        .unwrap_or_else(|| "(none)".to_string());
                    if waves.len() > 1 {
                        multi_wave_events += 1;
                    }
                    let is_linked = index.events.contains_key(&key);
                    let top_entry = by_top.entry(top.clone()).or_default();
                    top_entry.0 += 1;
                    let cat_entry = by_category.entry(category.clone()).or_default();
                    cat_entry.0 += 1;
                    if is_linked {
                        linked += 1;
                        top_entry.1 += 1;
                        cat_entry.1 += 1;
                        *reasons.entry("linked").or_default() += 1;
                        continue;
                    }
                    let reason: &str = if waves.is_empty() {
                        if event.definitions.is_empty() {
                            if path.contains("/stingers/") {
                                "no instance: stinger (name link finds no sample)"
                            } else {
                                "no instance and no name link"
                            }
                        } else if voice_file || category.starts_with("VO") {
                            "instance names soundset or voice placeholders (no sample)"
                        } else {
                            "instance names silent or oscillator entries only"
                        }
                    } else {
                        let first = &waves[0].wave;
                        let stem = first
                            .wave
                            .rsplit(['/', '\\'])
                            .next()
                            .unwrap_or(&first.wave)
                            .trim_end_matches(".wav")
                            .to_ascii_lowercase();
                        let bank_exact = index.banks.get(&first.bank);
                        if bank_exact.is_none() {
                            if installed_banks.contains(&first.bank.to_ascii_lowercase()) {
                                "bank installed under another case"
                            } else {
                                "waveform bank not installed"
                            }
                        } else if index.samples.contains_key(&stem) {
                            "sample named in another installed bank"
                        } else if bank_exact.is_some_and(|bank| {
                            let fam = family(&stem);
                            fam.is_some() && bank.keys().any(|k| family(k) == fam)
                        }) {
                            "sample not in bank, a variant of its family is"
                        } else {
                            "sample not in any installed bank"
                        }
                    };
                    *reasons.entry(reason).or_default() += 1;
                    let list = examples.entry(reason).or_default();
                    if list.len() < 4 {
                        let wave = waves
                            .first()
                            .map(|w| format!("{}/{}", w.wave.bank, w.wave.wave))
                            .unwrap_or_default();
                        list.push(format!("{key} -> [{wave}] cat={category}"));
                    }
                }
            }

            eprintln!(
                "FEV files: {files}, parse failures {parse_failures}, partial {partial_files}"
            );
            eprintln!("  partial: {partial_names:?}");
            eprintln!(
                "events: {events} (index says {}), linked {linked} (index says {})",
                index.stats.events, index.stats.linked_events
            );
            eprintln!("events with more than one waveform: {multi_wave_events}");
            for (reason, count) in &reasons {
                eprintln!("reason {count:6}  {reason}");
                for ex in examples.get(reason).into_iter().flatten() {
                    eprintln!("          e.g. {ex}");
                }
            }
            eprintln!("by top-level group (events, linked):");
            for (top, (n, l)) in &by_top {
                eprintln!("  {n:6} {l:6}  {top}");
            }
            eprintln!("by first category (events, linked):");
            for (cat, (n, l)) in &by_category {
                eprintln!("  {n:6} {l:6}  {cat}");
            }
            assert_eq!(
                events, index.stats.events,
                "the census walks every decoded event"
            );
            assert_eq!(
                linked, index.stats.linked_events,
                "the census agrees with the index"
            );
        }

        /// Sound sets of the creatures in the install, resolved to their voice samples. Counts the
        /// creatures whose set has a table, and for some sound types, the creatures with a sample of
        /// the type, and its variants that have one. Plays one creature's death line.
        #[test]
        #[ignore]
        fn resolves_creature_sound_sets_to_real_voice_lines() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let (mut audio, rx) = AppAudio::offline(rm.clone(), names.clone(), BusGains::default());
            audio.ensure_index();
            // Sound types and their entry numbers, from ss_types.gda.
            const TYPES: [(&str, i32); 8] = [
                ("COMBAT ATTACK", 100),
                ("COMBAT BATTLE CRY", 200),
                ("COMBAT TAUNT", 1400),
                ("COMBAT ATTACK GRUNT", 1500),
                ("COMBAT PAIN GRUNT", 1600),
                ("COMBAT NEAR DEATH", 1700),
                ("COMBAT DEATH", 1800),
                ("WARCRY", 6100),
            ];
            let utc = filetype::from_extension("utc").expect("UTC file type");
            let (mut creatures, mut with_set, mut with_table) = (0, 0, 0);
            // Per type: creatures with a sample, variants, variants with a sample.
            let mut per_type = [(0usize, 0usize, 0usize); TYPES.len()];
            let mut suffixes = [0usize; 2];
            let mut unresolved: Vec<String> = Vec::new();
            for (name, ty) in names.iter().filter(|(_, ty)| *ty == utc) {
                creatures += 1;
                let Ok(data) = rm.get(name, *ty) else {
                    continue;
                };
                let Ok(gff) = Gff3::parse_expecting(&data, u32::from_be_bytes(*b"UTC ")) else {
                    continue;
                };
                let set = gff
                    .top()
                    .get_string("SoundSet")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                if set.is_empty() {
                    continue;
                }
                with_set += 1;
                let Some(entries) = audio.set_entries(&set) else {
                    continue;
                };
                with_table += 1;
                for (t, (_, entry)) in TYPES.iter().enumerate() {
                    let strrefs = soundset::variants(&entries, *entry);
                    let mut with_sample = 0;
                    for &s in &strrefs {
                        let waves = audio.voices(&set, s);
                        if let Some(first) = waves.first() {
                            with_sample += 1;
                            suffixes[usize::from(first.wave.ends_with("_f.wav"))] += 1;
                        }
                    }
                    per_type[t].1 += strrefs.len();
                    per_type[t].2 += with_sample;
                    if with_sample > 0 {
                        per_type[t].0 += 1;
                    } else if t == 0
                        && !strrefs.is_empty()
                        && unresolved.len() < 5
                        && !unresolved.contains(&set)
                    {
                        unresolved.push(set.clone());
                    }
                }
            }
            eprintln!(
                "UTC {creatures}, with a sound set {with_set}, whose table is in the install {with_table}"
            );
            for (t, (label, _)) in TYPES.iter().enumerate() {
                let (creatures, variants, found) = per_type[t];
                eprintln!(
                    "{label}: {creatures} creatures with a sample, {found} of {variants} variants have one"
                );
            }
            eprintln!(
                "variant samples by suffix: _m {} _f {}",
                suffixes[0], suffixes[1]
            );
            eprintln!("sets whose attack variants have no sample (first 5): {unresolved:?}");
            assert!(with_table > 0, "no creature's sound set has a table");

            // A known creature (arl100cr_militia_1, sound set ss_g_male_high_6): its death line plays.
            let death = audio.voices("ss_g_male_high_6", 371802);
            eprintln!(
                "ss_g_male_high_6 variant 371802: {:?}",
                death.iter().map(|w| w.wave.as_str()).collect::<Vec<_>>()
            );
            assert_eq!(death.first().map(|w| w.wave.as_str()), Some("371802_m.wav"));
            let set = audio
                .set_entries("ss_g_male_high_6")
                .expect("the table of ss_g_male_high_6");
            let variants = soundset::variants(&set, 1800);
            eprintln!("COMBAT DEATH of ss_g_male_high_6: strrefs {variants:?}");
            assert!(!variants.is_empty(), "the set has death variants");
            let mut mixer = Mixer::new(44100, 2);
            let id = audio.play_set(
                &World::new(rm.clone()),
                nwscript::ObjectId::INVALID,
                "ss_g_male_high_6",
                1800,
            );
            assert!(id.is_some(), "a death line of ss_g_male_high_6 plays");
            mixer.drain(&rx);
            assert_eq!(mixer.active_voices(), 1);
        }

        /// Conversation lines of the install with a voice-over: every line that is not the player's,
        /// is not marked no-voice, and has a talk string, against the samples of its voice bank.
        #[test]
        #[ignore]
        fn resolves_conversation_lines_to_real_voice_lines() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let (mut audio, _rx) =
                AppAudio::offline(rm.clone(), names.clone(), BusGains::default());
            audio.ensure_index();
            let dlg = filetype::from_extension("dlg").expect("DLG file type");
            let (mut conversations, mut voiced_lines, mut lines) = (0, 0, 0);
            let mut suffixes = [0usize; 2];
            let mut sample_lines = 0;
            for (name, ty) in names.iter().filter(|(_, ty)| *ty == dlg) {
                let Ok(data) = rm.get(name, *ty) else {
                    continue;
                };
                let Ok(conv) = dragonage::conversation::Conversation::parse(&data) else {
                    continue;
                };
                conversations += 1;
                for node in &conv.nodes {
                    if node
                        .speaker
                        .eq_ignore_ascii_case(dragonage::conversation::PLAYER)
                        || node.no_vo_ingame
                        || node.text.strref == u32::MAX
                    {
                        continue;
                    }
                    lines += 1;
                    if let Some(wave) = audio.voices(&conv.vo_bank, node.text.strref).first() {
                        voiced_lines += 1;
                        suffixes[usize::from(wave.wave.ends_with("_f.wav"))] += 1;
                    }
                }
                if name.eq_ignore_ascii_case("alistair_main") {
                    sample_lines = conv
                        .nodes
                        .iter()
                        .filter(|n| n.text.strref == 234578)
                        .count();
                }
            }
            eprintln!(
                "conversations {conversations}, lines {lines} (not the player's, not no-voice), with a voice sample {voiced_lines}"
            );
            eprintln!(
                "voice samples by suffix: _m {} _f {}",
                suffixes[0], suffixes[1]
            );
            assert!(voiced_lines > 0, "no conversation line has a voice sample");
            assert!(sample_lines > 0, "alistair_main has the line 234578");
            let waves = audio.voices("alistair_main", 234578);
            assert_eq!(waves.first().map(|w| w.wave.as_str()), Some("234578_m.wav"));
            // A monster's line is a definition with several samples (ss_abomination, `/280639_m`).
            let monster = audio.voices("ss_abomination", 280639);
            eprintln!(
                "ss_abomination line 280639: {:?}",
                monster.iter().map(|w| w.wave.as_str()).collect::<Vec<_>>()
            );
            assert!(monster.len() > 1, "the line is one of several variants");
        }

        #[test]
        #[ignore = "needs DAO_PATH with Redcliffe and Alistair voice samples"]
        fn redcliffe_barks_overlap_and_leave_the_foreground_voice_clock_alone() {
            let dir = game_dir().expect("DAO_PATH");
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
            let rm = Arc::new(rm);
            let world = World::new(rm.clone());
            let (mut audio, rx) = AppAudio::offline(rm, Arc::new(names), BusGains::default());
            let mut mixer = Mixer::new(44_100, 2);
            let a = ObjectId(17);
            let b = ObjectId(19);
            audio.play_line(&world, ObjectId(11), "alistair_main", 234578);
            let foreground_seconds = audio.line_voice_left;
            let first = audio
                .play_bark(&world, a, "arl100cr_doomsayer", 165760)
                .unwrap();
            let second = audio
                .play_bark(&world, b, "arl100cr_doomsayer", 165759)
                .unwrap();
            assert!(first > 0.0 && second > 0.0 && first != second);
            assert_eq!(audio.bark_voices[&a].fade_out_ms, 100);
            assert_eq!(audio.line_voice_left, foreground_seconds);
            mixer.drain(&rx);
            assert_eq!(mixer.active_voices(), 3);
            let mut pcm = vec![0.0f32; 44_100];
            mixer.render(&mut pcm);
            assert!(
                pcm.iter().any(|s| s.abs() > 0.001),
                "retail voice samples reach the mixer"
            );
            audio
                .play_bark(&world, a, "arl100cr_doomsayer", 165758)
                .unwrap();
            mixer.drain(&rx);
            assert_eq!(
                mixer.active_voices(),
                4,
                "old bark releases under its replacement"
            );
            mixer.render(&mut pcm[..4410 * 2]);
            assert_eq!(
                mixer.active_voices(),
                3,
                "replacing A leaves B and the modal line playing"
            );
            audio.stop_bark(a);
            assert!(!audio.bark_playing(a));
            mixer.drain(&rx);
            mixer.render(&mut pcm[..4409 * 2]);
            assert_eq!(mixer.active_voices(), 3, "the old bark is still fading");
            mixer.render(&mut pcm[..2]);
            assert_eq!(mixer.active_voices(), 2);
            assert!(audio
                .play_bark(&world, a, "arl100cr_doomsayer", u32::MAX)
                .is_none());
            assert_eq!(audio.line_voice_left, foreground_seconds);
            assert!(!audio.take_line_voice_end());
            let remaining = audio.bark_voices[&b].left;
            audio.pause_barks(true);
            audio.advance_line_voice(0.1);
            assert_eq!(audio.bark_voices[&b].left, remaining);
            assert!(audio.line_voice_left < foreground_seconds, "the foreground clock is independent");
            audio.pause_barks(false);
            audio.advance_line_voice(0.1);
            assert!(audio.bark_voices[&b].left < remaining);
            println!(
                "Redcliffe voiced durations {first:.3}s and {second:.3}s; concurrent modal line {foreground_seconds:.3}s"
            );
        }

        #[test]
        #[ignore = "uses the installed sound settings"]
        fn listener_interpolates_from_the_controlled_characters_head() {
            let dir = game_dir().expect("DAO_PATH");
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
            let rm = Arc::new(rm);
            let mut world = World::new(rm.clone());
            let hero = world.create_fake_pc();
            world.enter_module(hero);
            world.object_mut(hero).unwrap().position = [10.0, 20.0, 2.0];
            let (audio, rx) = AppAudio::offline(rm, Arc::new(names), BusGains::default());
            let mut camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 10.0, 50.0);
            camera.eye = Vec3::new(20.0, 10.0, 13.8);
            let read = |world: &World| {
                audio.set_listener(&camera, world);
                rx.try_iter()
                    .find_map(|cmd| match cmd {
                        Command::SetListener(listener) => Some(Vec3::from_array(listener.position)),
                        _ => None,
                    })
                    .expect("listener position sent to mixer")
            };
            assert!(read(&world).abs_diff_eq(Vec3::new(11.7, 18.3, 5.5), 0.0001));
            world.set_talk_running(true);
            assert_eq!(read(&world), camera.eye);
        }

        #[test]
        #[ignore = "needs DAO_PATH with the retail sound settings and voice projects"]
        fn ambient_voice_limit_counts_the_retail_categories_at_the_audio_update() {
            let dir = game_dir().expect("DAO_PATH");
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
            let rm = Arc::new(rm);
            let world = World::new(rm.clone());
            let (mut audio, rx) = AppAudio::offline(rm, Arc::new(names), BusGains::default());
            let mut mixer = Mixer::new(44_100, 2);
            assert_eq!(audio.ambient_voice_limit, 5);
            let mut projects = std::collections::BTreeMap::<String, usize>::new();
            for path in audio.index().mixes.keys() {
                if let Some((bank, event)) = path.split_once("/vo/") {
                    if ["voambient_ss", "voambient", "voconversation", "vonarration"]
                        .contains(&event)
                    {
                        *projects.entry(bank.to_string()).or_default() += 1;
                    }
                }
            }
            println!(
                "Origins base resource index: {} FEV voice projects with a generic event, {} with multiple generic events",
                projects.len(),
                projects.values().filter(|n| **n > 1).count()
            );
            let bank = "arl100cr_doomsayer";
            assert!(
                audio
                    .index()
                    .voice_event(bank, 165760, false)
                    .unwrap()
                    .0
                    .ambient_voice
            );
            for id in 0..5 {
                assert!(audio
                    .play_bark(&world, ObjectId(id), bank, 165760)
                    .is_some());
                audio.advance_line_voice(0.001);
            }
            assert!(
                audio.play_bark(&world, ObjectId(9), bank, 165760).is_none(),
                "the sixth ambient-category voice is refused, leaving those already playing"
            );
            audio.play_line(&world, ObjectId(11), "alistair_main", 234578);
            assert!(
                audio.line_voice_playing(),
                "a conversation-category line is admitted at the cap"
            );
            mixer.drain(&rx);
            assert_eq!(mixer.active_voices(), 6);
            audio.advance_line_voice(60.0);
            assert!(audio.play_bark(&world, ObjectId(9), bank, 165760).is_some());
            // The manager takes the count once per update, so starts in the same update see the same count.
            for id in 20..26 {
                assert!(audio
                    .play_bark(&world, ObjectId(id), bank, 165760)
                    .is_some());
            }
            audio.advance_line_voice(0.001);
            assert_eq!(audio.ambient_voice_count, 7);
            audio.ambient_voice_limit = -1;
            assert!(audio
                .play_bark(&world, ObjectId(27), bank, 165760)
                .is_some());
        }

        /// A conversation line's voice-over holds the talk while it plays: `alistair_main` line 234578 (`234578_m.wav`)
        /// is said at once, still holds a tenth of a second later, and is over once the clock has moved past its length.
        #[test]
        #[ignore]
        fn line_voice_holds_the_talk_for_its_sample() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let world = World::new(rm.clone());
            let (mut audio, _rx) = AppAudio::offline(rm, names, BusGains::default());
            assert!(!audio.line_voice_playing(), "nothing is said yet");
            audio.apply(
                vec![SoundRequest::LineVoice {
                    source: ObjectId::INVALID,
                    bank: "alistair_main".into(),
                    str_ref: 234578,
                }],
                &world,
            );
            assert!(audio.line_voice_playing(), "the voice-over holds the talk");
            assert!(audio.line_has_voice("alistair_main", 234578));
            audio.advance_line_voice(0.1);
            assert!(
                audio.line_voice_playing(),
                "still speaking a tenth of a second on"
            );
            assert!(!audio.take_line_voice_end(), "not ended yet");
            let voice = audio.line_voice;
            let remaining = audio.line_voice_left;
            audio.play_line(&world, ObjectId::INVALID, "alistair_main", 234578);
            assert_eq!(audio.line_voice, voice);
            assert_eq!(audio.line_voice_left, remaining);
            audio.advance_line_voice(600.0);
            assert!(!audio.line_voice_playing(), "the voice-over has ended");
            assert!(audio.take_line_voice_end(), "the end is told once");
            assert!(!audio.take_line_voice_end());
            // Pass 782: Escape cuts a playing line short and tells the talk it ended, once; with none playing it does nothing.
            assert!(!audio.skip_line_voice());
            audio.apply(
                vec![SoundRequest::LineVoice {
                    source: ObjectId::INVALID,
                    bank: "alistair_main".into(),
                    str_ref: 234578,
                }],
                &world,
            );
            assert!(audio.skip_line_voice());
            assert!(!audio.line_voice_playing());
            assert!(audio.take_line_voice_end());
        }

        /// Why dialogue lines have no sample, and whether cutscene voice lines find theirs.
        #[test]
        #[ignore]
        fn classifies_lines_without_a_voice_sample() {
            use dragonage::cutscene::{Action, Cutscene};
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (rm, names) = (Arc::new(rm), Arc::new(names));
            let (mut audio, _rx) =
                AppAudio::offline(rm.clone(), names.clone(), BusGains::default());
            audio.ensure_index();
            let dlg = filetype::from_extension("dlg").expect("DLG file type");
            // [with a sample, no sample: has cutscene, has cut_resref, no bank file, text only]
            let mut c = [0usize; 6];
            let mut examples = Vec::new();
            let mut missing = std::collections::BTreeMap::new();
            let mut empty_text = 0usize;
            for (name, ty) in names.iter().filter(|(_, ty)| *ty == dlg) {
                let Ok(data) = rm.get(name, *ty) else {
                    continue;
                };
                let Ok(conv) = dragonage::conversation::Conversation::parse(&data) else {
                    continue;
                };
                let bank_exists = audio.index().has_bank(&conv.vo_bank);
                for node in &conv.nodes {
                    if node
                        .speaker
                        .eq_ignore_ascii_case(dragonage::conversation::PLAYER)
                        || node.no_vo_ingame
                        || node.text.strref == u32::MAX
                    {
                        continue;
                    }
                    if !audio.voices(&conv.vo_bank, node.text.strref).is_empty() {
                        c[0] += 1;
                    } else if node.has_cut {
                        c[1] += 1;
                    } else if !node.cut_resref.is_empty() {
                        c[2] += 1;
                    } else if !bank_exists {
                        c[3] += 1;
                        *missing.entry(conv.vo_bank.clone()).or_insert(0usize) += 1;
                    } else {
                        empty_text += usize::from(node.text.text.is_empty());
                        c[4] += 1;
                        if examples.len() < 6 {
                            examples.push(format!(
                                "{name}: bank {} strref {} text {:?}",
                                conv.vo_bank,
                                node.text.strref,
                                node.text.text.chars().take(40).collect::<String>()
                            ));
                        }
                    }
                }
            }
            eprintln!(
                "NPC lines: sample {}, none because of a cutscene {}, a cut_resref {}, no bank in the install {}, bank present but no sample {}",
                c[0], c[1], c[2], c[3], c[4]
            );
            for e in &examples {
                eprintln!("  no sample: {e}");
            }
            let mut top: Vec<_> = missing.iter().collect();
            top.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
            eprintln!(
                "banks named by DLGs but absent from the install: {} ({} lines); top {:?}; lines with a bank but no sample whose text is empty: {empty_text}",
                top.len(),
                top.iter().map(|(_, n)| **n).sum::<usize>(),
                top.iter().take(10).collect::<Vec<_>>()
            );
            // Cutscene spoken lines
            let cut = filetype::from_extension("cut").expect("CUT file type");
            let (mut lines, mut by_resref, mut by_strref, mut none, mut no_bank) = (0, 0, 0, 0, 0);
            let mut misses = Vec::new();
            for (name, ty) in names.iter().filter(|(_, ty)| *ty == cut) {
                let Ok(data) = rm.get(name, *ty) else {
                    continue;
                };
                let Ok(cs) = Cutscene::parse(&data) else {
                    continue;
                };
                for t in cs.actors.iter().flat_map(|a| &a.tracks) {
                    let Action::SpokenLine(l) = &t.action else {
                        continue;
                    };
                    lines += 1;
                    if !audio.index().has_bank(&l.vobank) {
                        no_bank += 1;
                    } else if audio
                        .index()
                        .sample_in_bank(&l.vobank, &l.vo_resref)
                        .is_some()
                    {
                        by_resref += 1;
                    } else if !audio.voices(&l.vobank, l.text.strref).is_empty() {
                        by_strref += 1;
                    } else {
                        none += 1;
                        if misses.len() < 6 {
                            misses.push(format!(
                                "{name}: resref {} bank {} strref {}",
                                l.vo_resref, l.vobank, l.text.strref
                            ));
                        }
                    }
                }
            }
            eprintln!(
                "cutscene spoken lines {lines}: sample named by the resref {by_resref}, by the strref {by_strref}, none {none}, bank not in the install {no_bank}"
            );
            for m in &misses {
                eprintln!("  cutscene miss: {m}");
            }
        }

        #[test]
        #[ignore]
        fn enters_an_area_and_starts_its_ambience() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (mut audio, rx) =
                AppAudio::offline(Arc::new(rm), Arc::new(names), BusGains::default());
            let start = Instant::now();
            audio.enter_area("arl100ar_redcliffe_village");
            eprintln!(
                "entered area in {:.2?}: {} ambient voices",
                start.elapsed(),
                audio.ambient.iter().filter(|e| e.voice.is_some()).count()
            );
            let mut mixer = Mixer::new(44100, 2);
            mixer.drain(&rx);
            eprintln!("mixer has {} voices", mixer.active_voices());
            // The one-shot calls of the area (`_sgl` events) spawn at intervals: their clocks are armed and run
            let armed: Vec<(String, f32)> = audio
                .ambient
                .iter()
                .filter_map(|e| Some((e.sound.clone(), e.spawn?.left)))
                .collect();
            eprintln!("ambient entries on a spawn clock: {armed:?}");
            assert!(
                !armed.is_empty(),
                "the village has calls that spawn at intervals"
            );
        }

        /// Pass 662: the "most spawned" word (template word 3) of the events that spawn at intervals. Prints the
        /// distribution; the limit is applied by `spawn_ambient` (0 is no limit).
        #[test]
        #[ignore]
        fn the_most_spawned_limits_of_the_calls() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (mut audio, _rx) =
                AppAudio::offline(Arc::new(rm), Arc::new(names), BusGains::default());
            let index = audio.index();
            let mut counts = std::collections::BTreeMap::<u32, usize>::new();
            for key in index
                .spawns
                .keys()
                .filter(|k| index.spawn_range(k).is_some())
            {
                *counts.entry(index.spawn_limit(key)).or_default() += 1;
            }
            eprintln!(
                "most spawned of the {} spawning events: {counts:?}",
                counts.values().sum::<usize>()
            );
            assert!(!counts.is_empty());
        }

        /// The census of the spawn rule: the continuous loops of `global_amb_glo` are not on a clock, the one-shot calls
        /// are, with the range their template holds (`amb_ext_crow_sgl`: 2000 to 20000 ms).
        #[test]
        #[ignore]
        fn spawn_ranges_split_loops_from_calls() {
            let Some(dir) = game_dir() else { return };
            let (rm, names) = aurora::dao::index_dao_with_names(&dir).expect("index game data");
            let (mut audio, _rx) =
                AppAudio::offline(Arc::new(rm), Arc::new(names), BusGains::default());
            let index = audio.index();
            let range = |tail: &str| {
                let mut hits: Vec<_> = index
                    .spawns
                    .iter()
                    .filter(|(k, _)| k.starts_with("global_amb_glo/") && k.ends_with(tail))
                    .map(|(k, _)| index.spawn_range(k))
                    .collect();
                hits.sort();
                hits
            };
            eprintln!("crow {:?}", range("/amb_ext_crow_sgl"));
            eprintln!("adayair {:?}", range("/amb_ext_adayair_lp"));
            assert!(range("/amb_ext_crow_sgl").contains(&Some((2000, 20000))));
            assert!(range("/amb_ext_adayair_lp").iter().all(Option::is_none));
            assert!(range("/amb_ext_adaybirds_lp").iter().all(Option::is_none));
        }
    }
}

// Low-level layers under the authored material event. The water entries in the
// original footstep table have no wave. Generate short, band-limited splashes and
// a quieter equipment rustle once, reusing the buffers across actors.
fn contact_layer(water: bool) -> Arc<media::fsb::PcmBuffer> {
    static CLIPS: [std::sync::OnceLock<Arc<media::fsb::PcmBuffer>>; 2] =
        [const { std::sync::OnceLock::new() }; 2];
    CLIPS[usize::from(water)]
        .get_or_init(|| {
            let mut seed = 73235u32;
            let mut low = 0f32;
            let mut mid = 0f32;
            let samples = (0..if water { 6100 } else { 3100 })
                .map(|i| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let t = i as f32 / 24000.;
                    let noise = seed as f32 / 2147483648. - 1.;
                    low += 0.05 * (noise - low);
                    mid += 0.43 * (noise - mid);
                    let wave = if water {
                        (mid * 0.41 + low * 1.4) * (1. + 0.35 * (127. * t).sin()) * (-16. * t).exp()
                    } else {
                        (noise - mid) * (0.6 + 0.4 * (203. * t).cos()) * (-31. * t).exp()
                    };
                    (wave * (400. * t).min(1.) * 26000.) as i16
                })
                .collect();
            Arc::new(media::fsb::PcmBuffer {
                channels: 1,
                sample_rate: 24000,
                samples,
            })
        })
        .clone()
}
impl AppAudio {
    pub fn foot_contact(&self, p: Vec3, wet: f32, gear: usize, running: bool) {
        let weight = (gear as f32 / 6.).min(1.);
        for (water, amount) in [(true, wet * 0.64), (false, weight * 0.13)] {
            if amount < 0.015 {
                continue;
            }
            self.commands.play(
                Source::Buffer(contact_layer(water)),
                PlayParams {
                    bus: Bus::Sfx,
                    gain: amount * if running { 1. } else { 0.72 },
                    pitch: 0.94 + 0.08 * (p.x * 4.1 + p.y).sin(),
                    emitter: Some(Emitter {
                        position: p.to_array(),
                        min_distance: 1.,
                        max_distance: 14.,
                        cone: None,
                    }),
                    ..Default::default()
                },
            );
        }
    }
}
#[test]
fn contact_layers_are_reused_and_decay() {
    for water in [false, true] {
        let a = contact_layer(water);
        assert!(Arc::ptr_eq(&a, &contact_layer(water)));
        let peak = |s: &[i16]| s.iter().map(|x| x.unsigned_abs()).max().unwrap();
        assert!(peak(&a.samples[..800]) > 5 * peak(&a.samples[a.samples.len() - 800..]));
    }
}
