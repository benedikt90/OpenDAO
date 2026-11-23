//! FMOD event files (FEV1), as used by Dragon Age: Origins. Partial port of
//! src/sound/fmodeventfile.cpp for file version 0x3a0000.
//!
//! Layout, read from the EventSystemI::load and event group reader code in fmod_event.dll
//! (FMOD Ex 4.24), the C++ reader, and checked against the Dragon Age: Origins files:
//!
//! - All integers are little-endian. An `lstr` is a u32 length (counting the trailing NUL)
//!   followed by that many bytes.
//! - Header: "FEV1", u32 version, u32 (not used here), 4 bytes skipped. The bank name lstr starts
//!   at offset 16.
//! - Wave banks: u32 count; per bank u32 max streams, u32 streaming type, lstr name.
//! - Category tree: lstr name, f32 volume, f32 pitch, 8 bytes, u32 child count, children.
//!   Event categories name a node by its path below the root (`vfxambient/vfxamb_combat`).
//! - Event groups: u32 count; per group: lstr name, u32 property count (each property: lstr
//!   name, u32 type 0 int / 1 float / 2 string, then a 4-byte value or an lstr), u32 subgroup
//!   count, u32 event count, the subgroups (recursively), then the events.
//! - Event: u32 flags, lstr name, 16-byte GUID (u32, u16, u16, 8 bytes), f32 volume, f32 pitch,
//!   two f32, four u32, f32 min 3D distance, f32 max 3D distance, then 92 bytes of fixed fields
//!   (not named here). The event sub-object follows: a u32 layer count, the layers, then the
//!   user properties, a u32 that is 1, and the category as u32 count (1) and lstr path.
//!   The layers are partially decoded. The programmer-voice string property is read by length,
//!   and the category is recognized as a
//!   u32 count of 1 to 4 followed by that many names of known categories and groups.
//! - Sound definition instances: inside the sub-object, each instance of a sound definition in
//!   a layer starts with the bytes `02 00 ff ff 00 00 01 00`. The u16 at +10 is the index of the
//!   sound definition it plays. The bytes at +12 and +14 are zero in 98% of the instances in the
//!   install, but not in music (`Human_noble_origin/main`), so they are not checked. The marker
//!   is found by scanning the sub-object. Music groups use the same index position.
//! - Stinger events (`stingers/from_main`, `to_main`, `to_death` of a music group) have no marker
//!   (pass 227). From the start of the sub-object: the layer count u32 (1), then the sound
//!   definition index as a u16, two zero u16 and the f32 1.0, which is the normal instance's
//!   layout from +10 on without the 10 bytes before it. `from_main` names `/music_ingame/DA_m_tran_in`
//!   (16 hit samples), `to_main` and `to_death` `DA_m_tran1` (18). Some voice files still have a
//!   layout of their own (name links are used).
//! - Sound definition templates: u32 count, then count records of 15 u32 words (60 bytes, kept
//!   raw in [`SoundTemplate`]). Word 0 is the play mode ([`PlayMode`]: 0 sequential, 1 random,
//!   2 random no repeat, 3 sequential no repeat, 4 shuffle, 5 programmer selected; the install's
//!   definitions use 0, 1, 2, 3 and 5, none uses 4), words 1 and 2 the spawn time
//!   range in ms, word 3 the most spawned sounds, word 4 the volume (f32), word 8 the lowest
//!   volume factor of the volume randomisation (f32, 1.0 = none), word 9 the pitch and word 13
//!   the pitch randomisation (f32, in units of 4 octaves), word 14 the 3D position
//!   randomisation. Words 5, 6, 7, 10, 11, 12 are the same in every record (1, 1.0, 1.0, 1, 0, 0).
//!   Checked against `fmod_event.dll` (FMOD Ex 4.24): the choice code at 0x1002edf0 reads the
//!   mode from a field built from word 0, the entry weights from the definition, and the
//!   volume and pitch functions at 0x1002e9f0 and 0x1002eb00 read the fields named here.
//!   [`pick_entry`] and [`variation`] are that logic.
//! - Sound definitions: u32 count, then per definition an lstr name, u32 template index, u32
//!   waveform count, and per waveform a u32 selector and u32 weight (kept in
//!   [`SoundDefinition::entries`]; 100 for 314,750 entries of the multi-entry definitions, the
//!   others 0 to 84, 2,876 of them 60), then: for selector 0 (a sample) an lstr wave, an lstr
//!   bank and two u32 (the first is 0, the second a number up to about 290, probably the
//!   sample's index in the bank, not checked; kept in [`WaveEntry::extra`]); for selector 1 (an
//!   oscillator, `/sweeteners/white_noise` in vfx_spells.fev) a u32 kind (5) and an f32
//!   frequency (440.0), no sample; for selector 2 nothing more (a silent entry). Selectors 1
//!   and 2 are kept out of `waves` but are entries. Other selectors are not supported.
//! - Reverb definitions: u32 count, then per reverb an lstr name and 14 fixed fields, then 76
//!   bytes. The first twelve fields are FMOD's reverb properties (verified on `master_reverb.fev`: "Padded cell" reads
//!   room -1000, room HF -6000, decay 0.17 s, decay HF ratio 0.1, the EAX values), see [`Reverb`]; the rest is not decoded.
//! - The file ends with a block whose first u32 is its own length: 8 bytes (the u32 value 8) in
//!   most files. vfx_spells.fev has a 121-byte block of FMOD Designer metadata (`comp`, `prms`,
//!   `prmh`, `prmd`, `entl` "New Parameter", `thms`, `thmh`, `thm `, `thmd` tags), which is not
//!   decoded. The parse checks that the block fills the rest of the file.
//!
//! Links: an event's sound definition instances give the waveforms it plays
//! ([`Confidence::Instance`]). Events with no instance fall back to the name
//! rule: a sound definition named after the event (`/event`, [`Confidence::Exact`]), or one in a
//! folder whose last component is the event name ([`Confidence::NameMatch`]).
//!
//! Waveform references: `waveform_refs` scans the whole file for an lstr ending in ".wav"
//! immediately followed by an lstr naming one of this file's wave banks. It is kept for
//! diagnostics only.
//!
//! When the event tree or the sound definitions cannot be decoded, the parse still succeeds:
//! the affected part is empty and `warnings` says why. Wave banks, categories and waveform
//! references are still returned.

use std::collections::HashSet;

use aurora::error::format_err;
use aurora::Result;
use byteorder::{ByteOrder, LittleEndian};

use crate::reader::Reader;

const MAGIC: &[u8; 4] = b"FEV1";
/// Category trees are a few levels deep in practice. Deeper nesting means corrupt data.
const MAX_CATEGORY_DEPTH: usize = 64;
/// Event groups nest one level deeper per folder. Deeper nesting means corrupt data.
const MAX_GROUP_DEPTH: usize = 64;
/// Maximum unknown bytes searched after the event fields, excluding decoded user properties.
const CATEGORY_SEARCH_WINDOW: usize = 8192;
/// Most categories an event lists. Real files list one.
const MAX_EVENT_CATEGORIES: u32 = 4;
/// Bytes per sound definition template record.
const TEMPLATE_SIZE: usize = 60;
/// Smallest trailing block: its first u32 is the block's own length (8 in most files).
const TRAILER_SIZE: usize = 8;
/// Bytes of the fixed part of a reverb definition after its name.
const REVERB_FIXED_SIZE: usize = 14 * 4 + 76;
/// Start of a sound definition instance in an event layer, see the module docs.
const INSTANCE_MARK: [u8; 4] = [0x02, 0x00, 0xff, 0xff];
/// Offset of the sound definition index from the start of an instance.
const INSTANCE_INDEX_OFFSET: usize = 10;
/// Bytes of a stinger event's layer count and instance up to the f32 1.0.
const STINGER_RECORD_SIZE: usize = 14;
/// Sanity limits on counts read from the file. Real files stay far below these.
const MAX_TEMPLATES: u32 = 100_000;
const MAX_SOUND_DEFINITIONS: u32 = 100_000;
const MAX_REVERBS: u32 = 10_000;

/// A wave bank that the event file refers to by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveBank {
    pub max_streams: u32,
    /// Raw streaming field. Dragon Age: Origins files use small values such as 0x2 here, not the
    /// load-mode constants the C++ compares against, so it is kept as read.
    pub streaming_type: u32,
    pub name: String,
}

/// A node of the mixer category tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Category {
    pub name: String,
    pub volume: f32,
    pub pitch: f32,
    pub children: Vec<Category>,
}

impl Category {
    pub fn child(&self, name: &str) -> Option<&Self> {
        self.children
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }
}

/// An FMOD event.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub flags: u32,
    pub name: String,
    pub guid: [u8; 16],
    /// Linear event gain (FMOD EventI::getVolume, 0x10010200).
    pub volume: f32,
    /// Normalized event pitch. One unit is four octaves (EventI::getPitch, 0x100103e0).
    pub pitch: f32,
    /// FMOD_MODE, including FMOD_2D (0x08) and FMOD_3D (0x10).
    pub mode: u32,
    pub min_distance_3d: f32,
    pub max_distance_3d: f32,
    /// Authored speaker mix for the front left and right outputs.
    pub front_mix: [f32; 2],
    /// Time from event start to its authored volume in milliseconds (FMOD event property 36).
    pub fade_in_ms: u32,
    /// Graceful-stop release in milliseconds (FMOD event property 37).
    pub fade_out_ms: u32,
    /// Category paths listed after the event's sub-object.
    pub categories: Vec<String>,
    /// The generic event's semicolon-separated programmer voice names, from its string user property.
    pub all_lines_list: Option<String>,
    /// Indices into [`FevFile::sound_definitions`], one per sound definition instance in the
    /// event's layers, in file order. Indices past the end of the definition table are dropped.
    pub definitions: Vec<usize>,
    /// The positions where the event's `music_state` parameter can play a sound.
    pub music_state_regions: Option<MusicStateRegions>,
    /// An authored gain curve controlled by the event's automatic 3D distance parameter.
    pub distance_gain: Option<DistanceGain>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DistanceGain {
    pub limits: [f32; 2],
    knots: Vec<[f32; 2]>,
}

impl DistanceGain {
    /// Evaluate the measured smoothstep interpolation at a normalized distance.
    pub fn at(&self, position: f32) -> f32 {
        let index = self.knots.partition_point(|&[at, _]| at < position);
        if index == 0 {
            return self.knots[0][1];
        }
        let [start, from] = self.knots[index - 1];
        let Some(&[end, to]) = self.knots.get(index) else {
            return from;
        };
        let t = (position - start) / (end - start);
        from + (to - from) * (t * t * (3.0 - 2.0 * t))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MusicStateRegions {
    pub limits: [f32; 2],
    /// Normalized start and length of each of the layer's sound instances.
    pub regions: Vec<[f32; 2]>,
}

impl MusicStateRegions {
    pub fn audible(&self, state: f32) -> bool {
        let [low, high] = self.limits;
        let at = ((state - low) / (high - low)).clamp(0.0, 1.0);
        self.regions.iter().any(|&[start, length]| {
            let end = start + length;
            at >= start && (at < end || (at == 1.0 && end == 1.0 && length > 0.0))
        })
    }
}

/// An event group. Groups nest, and events live in groups.
#[derive(Debug, Clone, PartialEq)]
pub struct EventGroup {
    pub name: String,
    pub subgroups: Vec<EventGroup>,
    pub events: Vec<Event>,
}

/// A waveform reference: a sample named `wave` in the wave bank `bank`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveRef {
    pub bank: String,
    pub wave: String,
}

/// A sound definition: a named list of samples. Silent entries are not listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundDefinition {
    pub name: String,
    /// Index of the template record this definition is built from (`FevFile::templates`).
    pub template: u32,
    pub waves: Vec<WaveRef>,
    /// Every waveform entry in file order, with its weight. Silent and oscillator entries are
    /// here (they take part in the play mode's choice) and are not in `waves`.
    pub entries: Vec<WaveEntry>,
}

/// What a waveform entry of a sound definition plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaveKind {
    /// A sample of a wave bank.
    Sample(WaveRef),
    /// A generated tone (selector 1). No sample.
    Oscillator,
    /// A silent entry (selector 2).
    Silent,
}

/// One waveform entry of a sound definition: what it plays, and its weight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveEntry {
    pub kind: WaveKind,
    pub weight: u32,
    /// The two u32 after a sample's bank name (selector 0), zero for the other kinds.
    pub extra: [u32; 2],
}

/// A sound definition template: the play mode and randomisation shared by the definitions built
/// from it. `words` holds all 15 u32 fields of the record raw.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundTemplate {
    pub words: [u32; 15],
}

/// How a sound definition picks among its waveform entries each time it plays. The values are the
/// first word of the template; the choice logic is [`pick_entry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayMode {
    /// The next entry in file order, wrapping.
    Sequential,
    /// A weighted random entry.
    Random,
    /// A weighted random entry, moved to the next one when it is the last played.
    RandomNoRepeat,
    /// The same walk as `Sequential` (the engine's code treats the two alike).
    SequentialNoRepeat,
    /// Every entry once in a random order, then a new order.
    Shuffle,
    /// The game chooses by callback; with none, the first entry.
    ProgrammerSelected,
}

impl SoundTemplate {
    /// The play mode, or None for a value the engine has no mode for.
    pub fn play_mode(&self) -> Option<PlayMode> {
        Some(match self.words[0] {
            0 => PlayMode::Sequential,
            1 => PlayMode::Random,
            2 => PlayMode::RandomNoRepeat,
            3 => PlayMode::SequentialNoRepeat,
            4 => PlayMode::Shuffle,
            5 => PlayMode::ProgrammerSelected,
            _ => return None,
        })
    }

    /// Spawn time range in milliseconds (words 1 and 2) and the most sounds spawned at once
    /// (word 3). The engine's loop scheduler uses them; the port does not.
    pub fn spawn(&self) -> (u32, u32, u32) {
        (self.words[1], self.words[2], self.words[3])
    }

    /// The definition's volume (word 4, linear 0 to 1).
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.words[4])
    }

    /// The lowest volume factor of the randomisation (word 8): each play scales the volume by a
    /// factor between this and 1. 1 means no randomisation.
    pub fn volume_random_min(&self) -> f32 {
        f32::from_bits(self.words[8])
    }

    /// The pitch (word 9) and the pitch randomisation (word 13), both in units of 4 octaves.
    pub fn pitch(&self) -> (f32, f32) {
        (
            f32::from_bits(self.words[9]),
            f32::from_bits(self.words[13]),
        )
    }
}

/// What `pick_entry` remembers between plays of one sound definition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PickState {
    last: Option<usize>,
    order: Vec<usize>,
    pos: usize,
}

/// A random number source for [`pick_entry`]: values in 0 to 32767, as the C runtime's `rand`.
pub type RandFn<'a> = &'a mut dyn FnMut() -> u32;

/// Choose the entry of a definition with the given entry `weights` to play next, as
/// `fmod_event.dll` does (decompiled at 0x1002edf0, with the shuffle at 0x1002e960): `mode` and the
/// weights come from the file, `state` is the definition's memory. Returns None when there are no
/// entries.
pub fn pick_entry(
    mode: PlayMode,
    weights: &[u32],
    state: &mut PickState,
    rand: RandFn<'_>,
) -> Option<usize> {
    let n = weights.len();
    if n == 0 {
        return None;
    }
    let pick = match mode {
        PlayMode::Sequential | PlayMode::SequentialNoRepeat => {
            state.last.map_or(0, |l| if l + 1 >= n { 0 } else { l + 1 })
        }
        PlayMode::Random | PlayMode::RandomNoRepeat if n > 1 => {
            let total: u64 = weights.iter().map(|&w| u64::from(w)).sum();
            let mut i = 0;
            if total != 0 {
                let r = u64::from(rand()) % total;
                let mut cum = 0u64;
                for (k, &w) in weights.iter().enumerate() {
                    cum += u64::from(w);
                    i = k;
                    if r < cum {
                        break;
                    }
                }
            }
            if mode == PlayMode::RandomNoRepeat && state.last == Some(i) {
                (i + 1) % n
            } else {
                i
            }
        }
        PlayMode::Shuffle if n > 1 => {
            if state.order.len() != n {
                state.order = (0..n).collect();
                shuffle(&mut state.order, None, rand);
                // The engine starts the walk after the first slot of the new order.
                state.pos = 0;
            }
            state.pos += 1;
            if state.pos >= n {
                state.pos = 0;
                let previous = state.order[n - 1];
                shuffle(&mut state.order, Some(previous), rand);
            }
            state.order[state.pos]
        }
        _ => 0,
    };
    state.last = Some(pick);
    Some(pick)
}

/// The engine's shuffle: a forward pass swapping each slot with a random later one, then, when
/// the first slot repeats `previous` (the last of the old order), a swap of it with another slot.
fn shuffle(order: &mut [usize], previous: Option<usize>, rand: RandFn<'_>) {
    let n = order.len();
    for i in 0..n {
        let j = rand() as usize % (n - i) + i;
        order.swap(i, j);
    }
    if n > 1 && previous == Some(order[0]) {
        let j = rand() as usize % (n - 1);
        order.swap(0, j + 1);
    }
}

/// The volume and pitch multipliers of one play of a definition, from its template. `rand` gives
/// values from 0 to 32767. The volume scales between `volume_random_min` and 1 (decompiled at
/// 0x1002e9f0); the pitch is 2 to the power of 4 times the pitch plus or minus its randomisation
/// (0x1002eb00).
pub fn variation(template: &SoundTemplate, rand: RandFn<'_>) -> (f32, f32) {
    let mut gain = template.volume();
    let min = template.volume_random_min();
    if min < 1.0 {
        gain *= min + (1.0 - min) * rand() as f32 / 32767.0;
    }
    let (pitch, spread) = template.pitch();
    let mut octaves = pitch * 4.0;
    if spread > 0.0 {
        octaves += (2.0 * rand() as f32 / 32767.0 - 1.0) * spread * 4.0;
    }
    (gain.clamp(0.0, 1.0), 2f32.powf(octaves.clamp(-16.0, 16.0)))
}

/// How an event was linked to a waveform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    /// The event's sound definition instance names the definition, and the definition names
    /// the sample. Decoded from the file.
    Instance,
    /// The sound definition is named after the event at the top level: `/event`. A name rule,
    /// used only for events with no instance.
    Exact,
    /// A sound definition in a folder has the event's name as its last path component. A name
    /// rule, used only for events with no instance.
    NameMatch,
}

/// A waveform linked to an event, and how the link was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedWave {
    pub confidence: Confidence,
    pub wave: WaveRef,
}

/// The decoded parts of an FEV file.
#[derive(Debug, Clone, PartialEq)]
pub struct FevFile {
    pub bank_name: String,
    pub wave_banks: Vec<WaveBank>,
    /// The root of the category tree (the file's "master" category).
    pub root_category: Category,
    /// Top-level event groups. Empty when the event tree did not decode (see `warnings`).
    pub event_groups: Vec<EventGroup>,
    /// Sound definitions after the event groups. Empty when they did not decode (see `warnings`).
    pub sound_definitions: Vec<SoundDefinition>,
    /// The reverb definitions at the end (`master_reverb.fev` holds the 38 the areas' `ReverbPreset` names).
    pub reverbs: Vec<Reverb>,
    /// Sound definition templates, indexed by `SoundDefinition::template`. Empty with the
    /// definitions.
    pub templates: Vec<SoundTemplate>,
    /// Waveform references found by scanning the file, in file order. See the module docs.
    pub waveform_refs: Vec<WaveRef>,
    /// Why part of the file could not be decoded. Empty when the file decodes completely.
    pub warnings: Vec<String>,
}

/// One reverb definition: FMOD's reverb properties (EAX units: levels in millibels, times in seconds).
#[derive(Debug, Clone, PartialEq)]
pub struct Reverb {
    pub name: String,
    pub room: i32,
    pub room_hf: i32,
    pub decay_time: f32,
    pub decay_hf_ratio: f32,
    pub reflections: i32,
    pub reflections_delay: f32,
    pub reverb: i32,
    pub reverb_delay: f32,
    pub diffusion: f32,
    pub density: f32,
}

impl FevFile {
    /// Parse the file. Fails only when the header, wave banks or category tree are malformed.
    pub fn parse(data: &[u8]) -> Result<FevFile> {
        let mut r = Reader::new(data);
        let magic = r.take(4)?;
        if magic != MAGIC {
            return format_err(format!("not an FEV1 file (magic {magic:02x?})"));
        }
        r.skip(12)?; // version, then a u32 that is not used here, then 4 skipped bytes

        let bank_name = r.lstr()?;
        let wave_bank_count = r.u32_le()?;
        let mut wave_banks = Vec::new();
        for _ in 0..wave_bank_count {
            let max_streams = r.u32_le()?;
            let streaming_type = r.u32_le()?;
            let name = r.lstr()?;
            wave_banks.push(WaveBank {
                max_streams,
                streaming_type,
                name,
            });
        }

        let root_category = read_category(&mut r, 0)?;

        let mut names = HashSet::new();
        names.insert(bank_name.clone());
        for wb in &wave_banks {
            names.insert(wb.name.clone());
        }
        names.insert(root_category.name.clone());
        collect_category_names(&root_category, "", &mut names);

        let mut warnings = Vec::new();
        let mut sound_definitions = Vec::new();
        let mut reverbs = Vec::new();
        let mut templates = Vec::new();
        let mut event_groups = match read_event_groups(&mut r, &mut names) {
            Ok(groups) => {
                match read_sound_definitions(data, r.position(), &mut warnings) {
                    Ok((defs, tpls, revs)) => {
                        sound_definitions = defs;
                        templates = tpls;
                        reverbs = revs;
                    }
                    Err(e) => warnings.push(e.to_string()),
                }
                groups
            }
            Err(e) => {
                warnings.push(e.to_string());
                Vec::new()
            }
        };
        for group in &mut event_groups {
            drop_missing_definitions(group, sound_definitions.len());
        }

        let bank_refs: Vec<&str> = wave_banks.iter().map(|wb| wb.name.as_str()).collect();
        let waveform_refs = scan_waveform_refs(data, &bank_refs);

        Ok(FevFile {
            bank_name,
            wave_banks,
            root_category,
            event_groups,
            sound_definitions,
            reverbs,
            templates,
            waveform_refs,
            warnings,
        })
    }

    /// Every event with the waveforms it links to, keyed by its path (`group/subgroup/event`).
    /// Events with no linked sound definition have an empty list. Order is file order.
    pub fn linked_events(&self) -> Vec<(String, Vec<LinkedWave>)> {
        let mut out = Vec::new();
        for group in &self.event_groups {
            collect_linked(group, "", &self.sound_definitions, &mut out);
        }
        out
    }

    /// Every event with its path (`group/subgroup/event`), in the order of `linked_events`.
    pub fn events(&self) -> Vec<(String, &Event)> {
        fn walk<'a>(group: &'a EventGroup, prefix: &str, out: &mut Vec<(String, &'a Event)>) {
            let base = if prefix.is_empty() {
                group.name.clone()
            } else {
                format!("{prefix}/{}", group.name)
            };
            for event in &group.events {
                out.push((format!("{base}/{}", event.name), event));
            }
            for sub in &group.subgroups {
                walk(sub, &base, out);
            }
        }
        let mut out = Vec::new();
        for group in &self.event_groups {
            walk(group, "", &mut out);
        }
        out
    }

    /// The waveforms of the event at `event_path` (`group/subgroup/event`, case-insensitive).
    /// Empty when the event is unknown or has no linked sound definition.
    pub fn event_samples(&self, event_path: &str) -> Vec<LinkedWave> {
        let wanted = event_path.replace('\\', "/");
        self.linked_events()
            .into_iter()
            .find(|(path, _)| path.eq_ignore_ascii_case(&wanted))
            .map(|(_, waves)| waves)
            .unwrap_or_default()
    }

    /// Number of events in the decoded event tree, including nested groups.
    pub fn event_count(&self) -> usize {
        fn count(groups: &[EventGroup]) -> usize {
            groups
                .iter()
                .map(|g| g.events.len() + count(&g.subgroups))
                .sum()
        }
        count(&self.event_groups)
    }
}

fn read_category(r: &mut Reader, depth: usize) -> Result<Category> {
    if depth > MAX_CATEGORY_DEPTH {
        return format_err("FEV category tree is nested too deeply");
    }
    let name = r.lstr()?;
    let volume = r.f32_le()?;
    let pitch = r.f32_le()?;
    r.skip(8)?; // unknown
    let child_count = r.u32_le()?;
    let mut children = Vec::new();
    for _ in 0..child_count {
        children.push(read_category(r, depth + 1)?);
    }
    Ok(Category {
        name,
        volume,
        pitch,
        children,
    })
}

/// Every category path below the root (`vfxambient`, `vfxambient/vfxamb_combat`).
fn collect_category_names(category: &Category, prefix: &str, names: &mut HashSet<String>) {
    for child in &category.children {
        let path = format!("{prefix}{}", child.name);
        names.insert(path.clone());
        collect_category_names(child, &format!("{path}/"), names);
    }
}

fn read_event_groups(r: &mut Reader, names: &mut HashSet<String>) -> Result<Vec<EventGroup>> {
    let count = r.u32_le()?;
    let mut groups = Vec::new();
    for _ in 0..count {
        groups.push(read_group(r, names, 0)?);
    }
    Ok(groups)
}

fn read_group(r: &mut Reader, names: &mut HashSet<String>, depth: usize) -> Result<EventGroup> {
    if depth > MAX_GROUP_DEPTH {
        return format_err("FEV event groups are nested too deeply");
    }
    let name = r.lstr()?;
    names.insert(name.clone());

    let property_count = r.u32_le()?;
    for _ in 0..property_count {
        skip_property(r)?;
    }
    let subgroup_count = r.u32_le()?;
    let event_count = r.u32_le()?;

    let mut subgroups = Vec::new();
    for _ in 0..subgroup_count {
        subgroups.push(read_group(r, names, depth + 1)?);
    }
    let mut events = Vec::new();
    for _ in 0..event_count {
        events.push(read_event(r, names)?);
    }
    Ok(EventGroup {
        name,
        subgroups,
        events,
    })
}

/// A user property: a name, a type (0 int, 1 float, 2 string) and the value.
fn skip_property(r: &mut Reader) -> Result<()> {
    r.lstr()?;
    match r.u32_le()? {
        0 | 1 => r.skip(4),
        2 => r.lstr().map(|_| ()),
        t => format_err(format!("unknown FEV property type {t}")),
    }
}

fn read_event(r: &mut Reader, names: &HashSet<String>) -> Result<Event> {
    let flags = r.u32_le()?;
    let name = r.lstr()?;
    let mut guid = [0u8; 16];
    guid.copy_from_slice(r.take(16)?);
    let volume = r.f32_le()?;
    let pitch = r.f32_le()?;
    r.skip(8)?; // two floats
    r.skip(12)?;
    let mode = r.u32_le()?;
    let min_distance_3d = r.f32_le()?;
    let max_distance_3d = r.f32_le()?;
    r.skip(4)?;
    let front_mix = [r.f32_le()?, r.f32_le()?];
    r.skip(56)?; // the remaining speaker and event fields
    let fade_in_ms = r.u32_le()?;
    let fade_out_ms = r.u32_le()?;
    r.skip(16)?;

    let data = r.data();
    let sub_start = r.position();
    let tail = find_event_categories(data, sub_start, names)?;
    let sub_end = tail.property_at.unwrap_or(tail.category_at);
    let definitions = instance_definitions(data, sub_start, sub_end);
    let music_state_regions = read_music_state_regions(&data[sub_start..sub_end]);
    let distance_gain = (mode & 0x0400_0010 == 0x0400_0010)
        .then(|| read_distance_gain(&data[sub_start..sub_end]))
        .flatten();
    r.set_position(tail.end);

    Ok(Event {
        flags,
        name,
        guid,
        volume,
        pitch,
        mode,
        min_distance_3d,
        max_distance_3d,
        front_mix,
        fade_in_ms,
        fade_out_ms,
        categories: tail.categories,
        all_lines_list: tail.lines.map(str::to_owned),
        definitions,
        music_state_regions,
        distance_gain,
    })
}

/// One-layer events with the named music parameter put all the instances first, followed by
/// the parameter range. Each instance carries its definition index, then a normalized start
/// and length. The original FMOD playback verifies the silent and active regions.
fn read_music_state_regions(data: &[u8]) -> Option<MusicStateRegions> {
    const PATTERN: &[u8] = b"\x01\0\0\0\x02\0\xff\xff\0\0";
    const PARAMETER: &[u8] = b"\x01\0\0\0\x0c\0\0\0music_state\0";
    const INSTANCE_SIZE: usize = 58;
    if !data.starts_with(PATTERN) {
        return None;
    }
    let count = read_u32_at(data, PATTERN.len())? as usize;
    let bytes = count.checked_mul(INSTANCE_SIZE)?;
    let (instances, parameter) = data.get(PATTERN.len() + 4..)?.split_at_checked(bytes)?;
    let parameter = parameter.strip_prefix(PARAMETER)?;
    let read_float = |bytes, offset| read_u32_at(bytes, offset).map(f32::from_bits);
    let low = read_float(parameter, 4)?;
    let high = read_float(parameter, 8)?;
    if count == 0 || !low.is_finite() || !high.is_finite() || high <= low {
        return None;
    }
    let regions = instances
        .chunks_exact(INSTANCE_SIZE)
        .map(|instance| {
            let start = read_float(instance, 2)?;
            let length = read_float(instance, 6)?;
            ((0.0..=1.0).contains(&start) && (0.0..=1.0).contains(&length))
                .then_some([start, length])
        })
        .collect::<Option<_>>()?;
    Some(MusicStateRegions {
        limits: [low, high],
        regions,
    })
}

/// Locate the volume effect driven by parameter zero, followed by its named `(distance)`
/// parameter. Its 12-byte keys carry normalized position, gain, and interpolation mode 1.
fn read_distance_gain(data: &[u8]) -> Option<DistanceGain> {
    const PARAMETER: &[u8] = b"\x01\0\0\0\x0b\0\0\0(distance)\0";
    const VOLUME: &[u8] = b"\xff\xff\xff\xff\0\0\0\0\0\0\0\0\x0c\0\0\0\0\0\0\0";
    let split = data
        .windows(PARAMETER.len())
        .position(|part| part == PARAMETER)?;
    let parameter = data.get(split + PARAMETER.len()..)?;
    let read_float = |bytes, offset| read_u32_at(bytes, offset).map(f32::from_bits);
    let low = read_float(parameter, 4)?;
    let high = read_float(parameter, 8)?;
    if !low.is_finite() || !high.is_finite() || high <= low {
        return None;
    }
    let effects = &data[..split];
    let start = effects
        .windows(VOLUME.len())
        .position(|part| part == VOLUME)?
        + VOLUME.len();
    let count = read_u32_at(effects, start)? as usize;
    let length = count.checked_mul(12)?;
    let keys = effects.get(start + 4..)?.get(..length)?;
    let knots: Vec<_> = keys
        .chunks_exact(12)
        .map(|key| {
            let at = read_float(key, 0)?;
            let gain = read_float(key, 4)?;
            (read_u32_at(key, 8)? == 1 && (0.0..=1.0).contains(&at) && (0.0..=1.0).contains(&gain))
                .then_some([at, gain])
        })
        .collect::<Option<_>>()?;
    if count < 2 || knots.windows(2).any(|keys| keys[0][0] >= keys[1][0]) {
        return None;
    }
    Some(DistanceGain {
        limits: [low, high],
        knots,
    })
}

struct EventTail<'a> {
    categories: Vec<String>,
    category_at: usize,
    end: usize,
    lines: Option<&'a str>,
    property_at: Option<usize>,
}

/// Skip the length-prefixed programmer-voice property in one step. Party banter's list is
/// 19,934 bytes; it is data, not an opaque layer to search for a category or an instance.
fn find_event_categories<'a>(
    data: &'a [u8],
    start: usize,
    names: &HashSet<String>,
) -> Result<EventTail<'a>> {
    const VOICE_PROPERTY: &[u8] = b"\x0f\0\0\0all_lines_list\0\x02\0\0\0";
    let mut offset = start;
    let mut lines = None;
    let mut property_at = None;
    for _ in 0..CATEGORY_SEARCH_WINDOW {
        let Some(count) = read_u32_at(data, offset) else {
            break;
        };
        if count == 15 && data[offset..].starts_with(VOICE_PROPERTY) {
            let mut property = Reader::new(&data[offset + VOICE_PROPERTY.len()..]);
            let len = property.u32_le()? as usize;
            let value = property.take(len)?;
            let Some(value) = value
                .strip_suffix(b"\0")
                .and_then(|s| std::str::from_utf8(s).ok())
            else {
                return format_err("invalid FEV all_lines_list");
            };
            property_at = Some(offset);
            lines = Some(value);
            offset += VOICE_PROPERTY.len() + property.position();
            continue;
        }
        if (1..=MAX_EVENT_CATEGORIES).contains(&count) {
            if let Some((categories, end)) = match_names(data, offset + 4, count, names) {
                return Ok(EventTail {
                    categories,
                    category_at: offset,
                    end,
                    lines,
                    property_at,
                });
            }
        }
        offset += 1;
    }
    format_err(format!(
        "no category list found after the event fields at offset {start:#x}"
    ))
}

/// Read `count` lstr names starting at `pos`, each of which must be a known name. Returns the
/// names and the offset just past them.
fn match_names(
    data: &[u8],
    mut pos: usize,
    count: u32,
    names: &HashSet<String>,
) -> Option<(Vec<String>, usize)> {
    let mut out = Vec::new();
    for _ in 0..count {
        let (text, next) = lstr_at(data, pos)?;
        if !names.contains(text) {
            return None;
        }
        out.push(text.to_string());
        pos = next;
    }
    Some((out, pos))
}

/// The sound definition indices named by the instances between `start` and `end` (the event's
/// sub-object). See the module docs for the record layout.
fn instance_definitions(data: &[u8], start: usize, end: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let end = end.min(data.len());
    let mut at = start;
    while at + INSTANCE_INDEX_OFFSET + 2 <= end {
        if data[at..at + INSTANCE_MARK.len()] == INSTANCE_MARK {
            let index = LittleEndian::read_u16(&data[at + INSTANCE_INDEX_OFFSET..]);
            out.push(index as usize);
            at += INSTANCE_MARK.len();
        } else {
            at += 1;
        }
    }
    if out.is_empty() {
        out.extend(stinger_definition(data, start, end));
    }
    out
}

/// The sound definition of a music stinger event (`stingers/from_main`, `to_main`, `to_death`).
/// Its sub-object has no instance marker: after the layer count (1) comes the definition index as
/// a u16, two zero u16 and the f32 1.0 that the normal instance has at +16.
fn stinger_definition(data: &[u8], start: usize, end: usize) -> Option<usize> {
    if end > data.len() || start + STINGER_RECORD_SIZE > end {
        return None;
    }
    let layers = read_u32_at(data, start)?;
    let index = LittleEndian::read_u16(&data[start + 4..]);
    let zeros = LittleEndian::read_u32(&data[start + 6..]);
    let one = LittleEndian::read_f32(&data[start + 10..]);
    (layers == 1 && zeros == 0 && one == 1.0).then_some(index as usize)
}

/// Remove the instances that name a definition the file does not have.
fn drop_missing_definitions(group: &mut EventGroup, definition_count: usize) {
    for sub in &mut group.subgroups {
        drop_missing_definitions(sub, definition_count);
    }
    for event in &mut group.events {
        event.definitions.retain(|&index| index < definition_count);
    }
}

/// Sound definitions after the event groups: templates, then the definitions, then the reverbs
/// and the trailing block. Problems after the definitions are reported in `warnings`, and the
/// definitions read so far are kept.
fn read_sound_definitions(
    data: &[u8],
    pos: usize,
    warnings: &mut Vec<String>,
) -> Result<(Vec<SoundDefinition>, Vec<SoundTemplate>, Vec<Reverb>)> {
    let mut r = Reader::new(data);
    r.set_position(pos);
    let templates = r.u32_le()?;
    if templates > MAX_TEMPLATES {
        return format_err(format!("FEV template count {templates} is too large"));
    }
    let mut template_table = Vec::new();
    for _ in 0..templates {
        let mut words = [0u32; TEMPLATE_SIZE / 4];
        for w in &mut words {
            *w = r.u32_le()?;
        }
        template_table.push(SoundTemplate { words });
    }

    let count = r.u32_le()?;
    if count > MAX_SOUND_DEFINITIONS {
        return format_err(format!("FEV sound definition count {count} is too large"));
    }
    let mut defs = Vec::new();
    for _ in 0..count {
        let name = r.lstr()?;
        let template = r.u32_le()?;
        let wave_count = r.u32_le()?;
        // A silent entry is the smallest possible record: its selector and weight.
        // Shipped programmer-voice definitions can contain over 2,200 entries.
        if wave_count as usize > (data.len() - r.position()) / 8 {
            return format_err(format!(
                "FEV sound definition {name} lists {wave_count} waveforms"
            ));
        }
        let mut waves = Vec::new();
        let mut entries = Vec::new();
        for _ in 0..wave_count {
            let selector = r.u32_le()?;
            let weight = r.u32_le()?;
            match selector {
                0 => {
                    let wave = r.lstr()?;
                    let bank = r.lstr()?;
                    let extra = [r.u32_le()?, r.u32_le()?];
                    let wave = WaveRef { bank, wave };
                    waves.push(wave.clone());
                    entries.push(WaveEntry {
                        kind: WaveKind::Sample(wave),
                        weight,
                        extra,
                    });
                }
                1 => {
                    // oscillator: a u32 kind (5 in vfx_spells.fev, `/sweeteners/white_noise`)
                    // and an f32 frequency (440.0). No sample.
                    r.skip(8)?;
                    entries.push(WaveEntry {
                        kind: WaveKind::Oscillator,
                        weight,
                        extra: [0; 2],
                    });
                }
                2 => {
                    // silent entry: selector and weight only
                    entries.push(WaveEntry {
                        kind: WaveKind::Silent,
                        weight,
                        extra: [0; 2],
                    });
                }
                other => {
                    return format_err(format!(
                        "unsupported FEV waveform selector {other} in {name}"
                    ));
                }
            }
        }
        defs.push(SoundDefinition {
            name,
            template,
            waves,
            entries,
        });
    }

    let reverbs = r.u32_le()?;
    if reverbs > MAX_REVERBS {
        return format_err(format!("FEV reverb count {reverbs} is too large"));
    }
    let mut reverb_defs = Vec::new();
    for _ in 0..reverbs {
        let name = r.lstr()?;
        let fixed = r.take(REVERB_FIXED_SIZE)?;
        let int = |i: usize| i32::from_le_bytes(fixed[i * 4..i * 4 + 4].try_into().unwrap());
        let float = |i: usize| f32::from_bits(int(i) as u32);
        reverb_defs.push(Reverb {
            name,
            room: int(0),
            room_hf: int(1),
            decay_time: float(3),
            decay_hf_ratio: float(4),
            reflections: int(5),
            reflections_delay: float(6),
            reverb: int(7),
            reverb_delay: float(8),
            diffusion: float(9),
            density: float(10),
        });
    }
    let rest = &data[r.position()..];
    if rest.len() < TRAILER_SIZE || read_u32_at(rest, 0).map(|n| n as usize) != Some(rest.len()) {
        warnings.push(format!(
            "{} bytes after the reverb table, not one block of its own length",
            rest.len()
        ));
    }
    Ok((defs, template_table, reverb_defs))
}

fn collect_linked(
    group: &EventGroup,
    prefix: &str,
    defs: &[SoundDefinition],
    out: &mut Vec<(String, Vec<LinkedWave>)>,
) {
    let base = if prefix.is_empty() {
        group.name.clone()
    } else {
        format!("{prefix}/{}", group.name)
    };
    for event in &group.events {
        out.push((format!("{base}/{}", event.name), link_event(event, defs)));
    }
    for sub in &group.subgroups {
        collect_linked(sub, &base, defs, out);
    }
}

/// The waveforms of an event: those of its sound definition instances, which may be none when
/// the definitions have no samples. An event with no instance falls back to the name rule.
fn link_event(event: &Event, defs: &[SoundDefinition]) -> Vec<LinkedWave> {
    if event.definitions.is_empty() {
        return link_by_name(&event.name, defs);
    }
    event
        .definitions
        .iter()
        .filter_map(|&index| defs.get(index))
        .flat_map(|def| def.waves.iter())
        .map(|wave| LinkedWave {
            confidence: Confidence::Instance,
            wave: wave.clone(),
        })
        .collect()
}

/// Every waveform of a sound definition whose last name component is `name`.
fn link_by_name(name: &str, defs: &[SoundDefinition]) -> Vec<LinkedWave> {
    let mut out = Vec::new();
    if name.is_empty() {
        return out;
    }
    for def in defs {
        let leaf = def.name.rsplit('/').next().unwrap_or(&def.name);
        if !leaf.eq_ignore_ascii_case(name) {
            continue;
        }
        let confidence = if def
            .name
            .strip_prefix('/')
            .is_some_and(|rest| rest.eq_ignore_ascii_case(name))
        {
            Confidence::Exact
        } else {
            Confidence::NameMatch
        };
        out.extend(def.waves.iter().map(|wave| LinkedWave {
            confidence,
            wave: wave.clone(),
        }));
    }
    out
}

/// Find every lstr ending in ".wav" that is immediately followed by an lstr naming one of the
/// wave banks.
fn scan_waveform_refs(data: &[u8], banks: &[&str]) -> Vec<WaveRef> {
    let mut refs = Vec::new();
    for offset in 0..data.len() {
        let Some((wave, next)) = lstr_at(data, offset) else {
            continue;
        };
        if !has_wav_extension(wave) {
            continue;
        }
        let Some((bank, _)) = lstr_at(data, next) else {
            continue;
        };
        if banks.contains(&bank) {
            refs.push(WaveRef {
                bank: bank.to_string(),
                wave: wave.to_string(),
            });
        }
    }
    refs
}

fn has_wav_extension(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".wav")
}

fn read_u32_at(data: &[u8], offset: usize) -> Option<u32> {
    data.get(offset..offset.checked_add(4)?)
        .map(LittleEndian::read_u32)
}

/// A printable NUL-terminated lstr at `offset`. Returns its text and the offset just past it.
fn lstr_at(data: &[u8], offset: usize) -> Option<(&str, usize)> {
    let len = read_u32_at(data, offset)? as usize;
    if !(2..=256).contains(&len) {
        return None;
    }
    let start = offset + 4;
    let bytes = data.get(start..start + len)?;
    let text = bytes.strip_suffix(b"\0")?;
    if !text.iter().all(|&c| (0x20..0x7f).contains(&c)) {
        return None;
    }
    Some((std::str::from_utf8(text).ok()?, start + len))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::fsb::FsbBank;

    fn push_lstr(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&(s.len() as u32 + 1).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }

    fn push_category(out: &mut Vec<u8>, name: &str, volume: f32, children: u32) {
        push_lstr(out, name);
        out.extend_from_slice(&volume.to_le_bytes());
        out.extend_from_slice(&1.0f32.to_le_bytes());
        out.extend_from_slice(&[0u8; 8]);
        out.extend_from_slice(&children.to_le_bytes());
    }

    /// An event with the fixed fields laid out the way Dragon Age: Origins files have them.
    fn push_event(out: &mut Vec<u8>, name: &str, min: f32, max: f32) {
        out.extend_from_slice(&0x10u32.to_le_bytes()); // flags
        push_lstr(out, name);
        out.extend_from_slice(&[0xab; 16]); // GUID
        out.extend_from_slice(&0.5f32.to_le_bytes()); // volume
        out.extend_from_slice(&0.25f32.to_le_bytes()); // pitch
        out.extend_from_slice(&[0u8; 8]); // two floats
        out.extend_from_slice(&[0u8; 16]); // four u32
        out.extend_from_slice(&min.to_le_bytes());
        out.extend_from_slice(&max.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&0.125f32.to_le_bytes()); // front left
        out.extend_from_slice(&0.75f32.to_le_bytes()); // front right
        out.extend_from_slice(&[0u8; 80]); // the remaining fixed fields
    }

    /// One sound definition instance, as it appears in an event layer. `index` is the definition.
    fn push_instance(out: &mut Vec<u8>, index: u16) {
        out.extend_from_slice(&INSTANCE_MARK);
        out.extend_from_slice(&[0, 0, 1, 0]); // rest of the marker block
        out.extend_from_slice(&3u16.to_le_bytes());
        out.extend_from_slice(&index.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]); // zeros
        out.extend_from_slice(&1.0f32.to_le_bytes()); // volume
    }

    /// Header, one wave bank "fog" and the category tree.
    fn push_header(out: &mut Vec<u8>) {
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&[0u8; 12]);
        push_lstr(out, "fog");
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&512u32.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        push_lstr(out, "fog");
        push_category(out, "master", 1.0, 1);
        push_category(out, "music", 0.5, 0);
    }

    /// The header, the categories and one event "hit" in group "music". The sound definitions
    /// follow it.
    fn synthetic_head() -> Vec<u8> {
        let mut data = Vec::new();
        push_header(&mut data);
        data.extend_from_slice(&1u32.to_le_bytes()); // one event group
        push_lstr(&mut data, "music");
        data.extend_from_slice(&0u32.to_le_bytes()); // properties
        data.extend_from_slice(&0u32.to_le_bytes()); // subgroups
        data.extend_from_slice(&1u32.to_le_bytes()); // events
        push_event(&mut data, "hit", 5.0, 15.0);
        data.extend_from_slice(&[0u8; 8]); // sub-object, skipped by the category search
        data.extend_from_slice(&1u32.to_le_bytes()); // category list: one name
        push_lstr(&mut data, "music");
        data
    }

    fn synthetic_file() -> Vec<u8> {
        let mut data = synthetic_head();
        push_sound_tail(&mut data, &[("/hit", &[("hit.wav", "fog")])]);
        data
    }

    /// Zero templates, then the sound definitions, the zero reverbs and the trailing block.
    /// Each definition is (name, waves), a wave being (name, bank), or None for a silent entry.
    fn push_sound_tail(out: &mut Vec<u8>, defs: &[(&str, &[(&str, &str)])]) {
        out.extend_from_slice(&0u32.to_le_bytes()); // templates
        out.extend_from_slice(&(defs.len() as u32).to_le_bytes());
        for (name, waves) in defs {
            push_lstr(out, name);
            out.extend_from_slice(&0u32.to_le_bytes()); // template index
            out.extend_from_slice(&(waves.len() as u32).to_le_bytes());
            for (wave, bank) in waves.iter() {
                out.extend_from_slice(&0u32.to_le_bytes()); // selector: sample
                out.extend_from_slice(&100u32.to_le_bytes()); // weight
                push_lstr(out, wave);
                push_lstr(out, bank);
                out.extend_from_slice(&[0u8; 8]); // not decoded
            }
        }
        out.extend_from_slice(&0u32.to_le_bytes()); // reverbs
        out.extend_from_slice(&8u32.to_le_bytes()); // trailing block
        out.extend_from_slice(b"comp");
    }

    fn wave(bank: &str, wave: &str) -> WaveRef {
        WaveRef {
            bank: bank.into(),
            wave: wave.into(),
        }
    }

    #[test]
    fn parses_header_wave_banks_and_categories() {
        let mut data = Vec::new();
        push_header(&mut data);

        let fev = FevFile::parse(&data).unwrap();
        assert_eq!(fev.bank_name, "fog");
        assert_eq!(fev.wave_banks.len(), 1);
        assert_eq!(fev.wave_banks[0].max_streams, 512);
        assert_eq!(fev.wave_banks[0].streaming_type, 2);
        assert_eq!(fev.wave_banks[0].name, "fog");
        assert_eq!(fev.root_category.name, "master");
        assert_eq!(fev.root_category.children.len(), 1);
        assert_eq!(fev.root_category.children[0].name, "music");
        assert_eq!(fev.root_category.children[0].volume, 0.5);
        // No event section follows the categories, so the event tree is reported as missing.
        assert!(fev.event_groups.is_empty());
        assert_eq!(fev.warnings.len(), 1);
    }

    #[test]
    fn parses_events_and_waveform_refs() {
        let fev = FevFile::parse(&synthetic_file()).unwrap();
        assert!(fev.warnings.is_empty(), "{:?}", fev.warnings);
        assert_eq!(fev.event_groups.len(), 1);
        let group = &fev.event_groups[0];
        assert_eq!(group.name, "music");
        assert_eq!(group.events.len(), 1);
        let event = &group.events[0];
        assert_eq!(event.name, "hit");
        assert_eq!(event.flags, 0x10);
        assert_eq!(event.guid, [0xab; 16]);
        assert_eq!(event.volume, 0.5);
        assert_eq!(event.pitch, 0.25);
        assert_eq!(event.min_distance_3d, 5.0);
        assert_eq!(event.max_distance_3d, 15.0);
        assert_eq!(event.front_mix, [0.125, 0.75]);
        assert_eq!(event.categories, vec!["music".to_string()]);
        assert!(event.definitions.is_empty());
        assert_eq!(fev.event_count(), 1);
        assert_eq!(fev.sound_definitions.len(), 1);
        assert_eq!(
            fev.event_samples("music/hit"),
            vec![LinkedWave {
                confidence: Confidence::Exact,
                wave: wave("fog", "hit.wav"),
            }]
        );
        assert!(fev.event_samples("music/miss").is_empty());
        assert_eq!(fev.waveform_refs, vec![wave("fog", "hit.wav")]);
    }

    #[test]
    fn instances_link_events_to_their_definitions() {
        let mut data = Vec::new();
        push_header(&mut data);
        data.extend_from_slice(&1u32.to_le_bytes()); // one event group
        push_lstr(&mut data, "day");
        data.extend_from_slice(&0u32.to_le_bytes()); // properties
        data.extend_from_slice(&0u32.to_le_bytes()); // subgroups
        data.extend_from_slice(&1u32.to_le_bytes()); // events
        push_event(&mut data, "birds_lp", 1.0, 2.0);
        data.extend_from_slice(&1u32.to_le_bytes()); // layers
        push_instance(&mut data, 1);
        data.extend_from_slice(&[0u8; 8]); // rest of the sub-object
        data.extend_from_slice(&1u32.to_le_bytes());
        push_lstr(&mut data, "music");
        data.extend_from_slice(&0u32.to_le_bytes()); // templates
        data.extend_from_slice(&2u32.to_le_bytes()); // two definitions
                                                     // Definition 0 is named after the event, but the instance does not point at it.
        for (name, wave_name) in [("/day/birds_lp", "other.wav"), ("/day/flock", "flock1.wav")] {
            push_lstr(&mut data, name);
            data.extend_from_slice(&0u32.to_le_bytes());
            data.extend_from_slice(&1u32.to_le_bytes());
            data.extend_from_slice(&0u32.to_le_bytes());
            data.extend_from_slice(&100u32.to_le_bytes());
            push_lstr(&mut data, wave_name);
            push_lstr(&mut data, "fog");
            data.extend_from_slice(&[0u8; 8]);
        }
        data.extend_from_slice(&0u32.to_le_bytes()); // reverbs
        data.extend_from_slice(&8u32.to_le_bytes());
        data.extend_from_slice(b"comp");

        let fev = FevFile::parse(&data).unwrap();
        assert!(fev.warnings.is_empty(), "{:?}", fev.warnings);
        let event = &fev.event_groups[0].events[0];
        assert_eq!(event.definitions, vec![1]);
        assert_eq!(
            fev.event_samples("day/birds_lp"),
            vec![LinkedWave {
                confidence: Confidence::Instance,
                wave: wave("fog", "flock1.wav"),
            }]
        );
    }

    #[test]
    fn silent_entries_are_not_waves_and_the_trailer_is_checked() {
        let mut data = synthetic_head();
        data.extend_from_slice(&0u32.to_le_bytes()); // templates
        data.extend_from_slice(&1u32.to_le_bytes()); // one definition
        push_lstr(&mut data, "/hit");
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&2u32.to_le_bytes()); // two waveforms
        data.extend_from_slice(&2u32.to_le_bytes()); // silent: selector and weight only
        data.extend_from_slice(&50u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes()); // sample
        data.extend_from_slice(&50u32.to_le_bytes());
        push_lstr(&mut data, "hit.wav");
        push_lstr(&mut data, "fog");
        data.extend_from_slice(&[0u8; 8]);
        data.extend_from_slice(&0u32.to_le_bytes()); // reverbs
        data.extend_from_slice(&8u32.to_le_bytes());
        data.extend_from_slice(b"comp");

        let fev = FevFile::parse(&data).unwrap();
        assert!(fev.warnings.is_empty(), "{:?}", fev.warnings);
        assert_eq!(fev.sound_definitions[0].waves, vec![wave("fog", "hit.wav")]);

        // A file that does not end with the block is still read, with a warning.
        data.extend_from_slice(&[0u8; 4]);
        let fev = FevFile::parse(&data).unwrap();
        assert_eq!(fev.sound_definitions.len(), 1);
        assert_eq!(fev.warnings.len(), 1);
    }

    #[test]
    fn oscillator_entries_are_not_waves_and_keep_the_layout() {
        let mut data = synthetic_head();
        data.extend_from_slice(&0u32.to_le_bytes()); // templates
        data.extend_from_slice(&2u32.to_le_bytes()); // two definitions
        push_lstr(&mut data, "/noise");
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&1u32.to_le_bytes()); // one waveform
        data.extend_from_slice(&1u32.to_le_bytes()); // oscillator: selector and weight
        data.extend_from_slice(&100u32.to_le_bytes());
        data.extend_from_slice(&5u32.to_le_bytes()); // kind (white noise in the install)
        data.extend_from_slice(&440.0f32.to_le_bytes()); // frequency
        push_lstr(&mut data, "/hit");
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&1u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes()); // sample
        data.extend_from_slice(&100u32.to_le_bytes());
        push_lstr(&mut data, "hit.wav");
        push_lstr(&mut data, "fog");
        data.extend_from_slice(&[0u8; 8]);
        data.extend_from_slice(&0u32.to_le_bytes()); // reverbs
        data.extend_from_slice(&8u32.to_le_bytes());
        data.extend_from_slice(b"comp");

        let fev = FevFile::parse(&data).unwrap();
        assert!(fev.warnings.is_empty(), "{:?}", fev.warnings);
        assert_eq!(fev.sound_definitions.len(), 2);
        assert!(fev.sound_definitions[0].waves.is_empty());
        assert_eq!(fev.sound_definitions[1].waves, vec![wave("fog", "hit.wav")]);
    }

    #[test]
    fn trailing_block_is_read_by_its_own_length() {
        // A 20-byte trailing block whose first u32 is 20, as in vfx_spells.fev (there 121 bytes).
        let mut data = synthetic_file();
        data.truncate(data.len() - 8);
        data.extend_from_slice(&20u32.to_le_bytes());
        data.extend_from_slice(&[0x5au8; 16]);
        let fev = FevFile::parse(&data).unwrap();
        assert!(fev.warnings.is_empty(), "{:?}", fev.warnings);
        assert_eq!(fev.sound_definitions.len(), 1);

        // A block whose length does not fill the rest of the file is reported.
        data.truncate(data.len() - 1);
        let fev = FevFile::parse(&data).unwrap();
        assert_eq!(fev.warnings.len(), 1);
    }

    #[test]
    fn parses_nested_groups() {
        let mut data = Vec::new();
        push_header(&mut data);
        data.extend_from_slice(&1u32.to_le_bytes()); // one top-level group
        push_lstr(&mut data, "music");
        data.extend_from_slice(&0u32.to_le_bytes()); // properties
        data.extend_from_slice(&1u32.to_le_bytes()); // one subgroup
        data.extend_from_slice(&0u32.to_le_bytes()); // no events here
                                                     // Subgroup "combat" with one event.
        push_lstr(&mut data, "combat");
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&1u32.to_le_bytes());
        push_event(&mut data, "swing", 1.0, 2.0);
        data.extend_from_slice(&[0u8; 8]);
        data.extend_from_slice(&1u32.to_le_bytes());
        push_lstr(&mut data, "combat");
        push_sound_tail(&mut data, &[]);

        let fev = FevFile::parse(&data).unwrap();
        assert!(fev.warnings.is_empty(), "{:?}", fev.warnings);
        assert_eq!(fev.event_groups[0].subgroups[0].name, "combat");
        assert_eq!(fev.event_groups[0].subgroups[0].events[0].name, "swing");
        assert_eq!(fev.event_count(), 1);
    }

    #[test]
    fn category_paths_name_nested_categories() {
        // master, with one child "music" that has one child "combat".
        let mut data = Vec::new();
        data.extend_from_slice(MAGIC);
        data.extend_from_slice(&[0u8; 12]);
        push_lstr(&mut data, "fog");
        data.extend_from_slice(&1u32.to_le_bytes());
        data.extend_from_slice(&512u32.to_le_bytes());
        data.extend_from_slice(&2u32.to_le_bytes());
        push_lstr(&mut data, "fog");
        push_category(&mut data, "master", 1.0, 1);
        push_category(&mut data, "music", 0.5, 1);
        push_category(&mut data, "combat", 1.0, 0);
        data.extend_from_slice(&1u32.to_le_bytes()); // one event group
        push_lstr(&mut data, "music");
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&1u32.to_le_bytes());
        push_event(&mut data, "swing", 1.0, 2.0);
        data.extend_from_slice(&[0u8; 8]);
        data.extend_from_slice(&1u32.to_le_bytes());
        push_lstr(&mut data, "music/combat");
        push_sound_tail(&mut data, &[]);

        let fev = FevFile::parse(&data).unwrap();
        assert!(fev.warnings.is_empty(), "{:?}", fev.warnings);
        assert_eq!(
            fev.event_groups[0].events[0].categories,
            vec!["music/combat".to_string()]
        );
    }

    #[test]
    fn long_programmer_voice_property_precedes_the_event_category() {
        let mut data = synthetic_head();
        // Insert the real property layout before the category list in the synthetic event.
        let category_at = data.len() - (4 + 4 + "music".len() + 1);
        let mut property = Vec::new();
        push_lstr(&mut property, "all_lines_list");
        property.extend_from_slice(&2u32.to_le_bytes());
        let lines = "141203_m;".repeat(2_200);
        push_lstr(&mut property, &lines);
        data.splice(category_at..category_at, property);
        push_sound_tail(&mut data, &[]);
        let fev = FevFile::parse(&data).unwrap();
        assert!(fev.warnings.is_empty(), "{:?}", fev.warnings);
        let event = &fev.event_groups[0].events[0];
        assert_eq!(event.all_lines_list.as_deref(), Some(lines.as_str()));
        assert_eq!(event.categories, ["music"]);
    }

    #[test]
    fn broken_event_section_keeps_waveform_refs() {
        let mut data = Vec::new();
        push_header(&mut data);
        // The waveform pair comes before the event section, so the scan still finds it.
        push_lstr(&mut data, "hit.wav");
        push_lstr(&mut data, "fog");
        data.extend_from_slice(&1u32.to_le_bytes()); // one event group ...
        data.extend_from_slice(&u32::MAX.to_le_bytes()); // ... with an impossible name length

        let fev = FevFile::parse(&data).unwrap();
        assert!(fev.event_groups.is_empty());
        assert_eq!(fev.warnings.len(), 1);
        assert_eq!(fev.waveform_refs.len(), 1);
    }

    #[test]
    fn rejects_bad_magic() {
        assert!(FevFile::parse(b"FEV2\0\0\0\0\0\0\0\0\0\0\0\0").is_err());
    }

    fn install_dir() -> PathBuf {
        PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH to the install root"))
    }

    /// The sample names of the FSB bank `bank` next to the FEV in `dir`, as the app matches them:
    /// the last path component without its extension, lowercase. A missing or unreadable bank is
    /// cached as None.
    fn fsb_samples<'c>(
        cache: &'c mut HashMap<PathBuf, Option<HashSet<String>>>,
        dir: &Path,
        bank: &str,
    ) -> Option<&'c HashSet<String>> {
        let path = dir.join(format!("{bank}.fsb"));
        let entry = cache.entry(path.clone()).or_insert_with(|| {
            let data = std::fs::read(&path).ok()?;
            let fsb = FsbBank::parse(&data).ok()?;
            Some(fsb.samples().iter().map(|s| sample_stem(&s.name)).collect())
        });
        entry.as_ref()
    }

    /// The last path component of a sample or wave name, without `.wav`, lowercase.
    fn sample_stem(name: &str) -> String {
        let leaf = name.rsplit('/').next().unwrap_or(name);
        leaf.strip_suffix(".wav")
            .unwrap_or(leaf)
            .to_ascii_lowercase()
    }

    /// Every loose FEV in the install decodes completely. Every linked waveform is checked
    /// against the FSB bank with the same
    /// name, next to the FEV. Prints the link rate.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn install_event_files_link_events_to_samples() {
        let paths = crate::reader::files_with_extension(&install_dir(), "fev");

        let mut header_failures: Vec<String> = Vec::new();
        let mut partial_files: Vec<String> = Vec::new();
        let mut events = 0usize;
        let mut instance_events = 0usize;
        let mut placeholder_events = 0usize;
        let mut no_instance_events = 0usize;
        let mut name_events = 0usize;
        let mut instance_links = 0usize;
        let mut sound_definitions = 0usize;
        let mut resolved = 0usize;
        let mut missing_bank = 0usize;
        let mut missing_sample = 0usize;
        let mut missing_examples: Vec<String> = Vec::new();
        let mut cache = HashMap::new();

        for path in &paths {
            let parsed = std::fs::read(path)
                .map_err(|e| e.to_string())
                .and_then(|data| FevFile::parse(&data).map_err(|e| e.to_string()));
            let fev = match parsed {
                Ok(fev) => fev,
                Err(e) => {
                    header_failures.push(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            if !fev.warnings.is_empty() {
                partial_files.push(format!("{}: {}", path.display(), fev.warnings[0]));
            }
            sound_definitions += fev.sound_definitions.len();

            let dir = path.parent().unwrap_or(Path::new("."));
            for group in &fev.event_groups {
                count_groups(group, &mut |event| {
                    events += 1;
                    if event.definitions.is_empty() {
                        no_instance_events += 1;
                    }
                });
            }
            for (_, waves) in fev.linked_events() {
                let instance = waves.iter().any(|w| w.confidence == Confidence::Instance);
                if instance {
                    instance_events += 1;
                } else if !waves.is_empty() {
                    name_events += 1;
                }
                for lw in &waves {
                    if lw.confidence == Confidence::Instance {
                        instance_links += 1;
                    }
                    match fsb_samples(&mut cache, dir, &lw.wave.bank) {
                        None => missing_bank += 1,
                        Some(samples) => {
                            // The app matches samples by their last path component, without
                            // the extension (see audio::SoundIndex).
                            if samples.contains(&sample_stem(&lw.wave.wave)) {
                                resolved += 1;
                            } else {
                                missing_sample += 1;
                                if missing_examples.len() < 8 {
                                    missing_examples
                                        .push(format!("{}/{}", lw.wave.bank, lw.wave.wave));
                                }
                            }
                        }
                    }
                }
            }
            // Events whose instances name only definitions without samples (voice and creature
            // sound sets: the line is chosen at run time, so the file has no sample to link).
            placeholder_events += fev
                .event_groups
                .iter()
                .map(|g| count_placeholders(g, &fev))
                .sum::<usize>();
        }

        eprintln!(
            "FEV files: {}, not decoded completely: {}",
            paths.len(),
            partial_files.len()
        );
        for f in partial_files.iter().take(10) {
            eprintln!("  partial: {f}");
        }
        eprintln!("sound definitions: {sound_definitions}");
        eprintln!("events: {events}");
        eprintln!("events with a sample link (instance): {instance_events}");
        eprintln!("events with only a name link: {name_events}");
        eprintln!(
            "events whose instances name no sample (voice and creature sets): {placeholder_events}"
        );
        eprintln!("events with no instance: {no_instance_events}");
        eprintln!("instance links to samples: {instance_links}");
        eprintln!(
            "linked waves resolved in FSB: {resolved}, missing bank {missing_bank}, missing sample {missing_sample}"
        );
        eprintln!("sample of unresolved: {missing_examples:?}");
        eprintln!("header failures: {}", header_failures.len());
        for f in header_failures.iter().take(20) {
            eprintln!("  {f}");
        }
        assert!(
            header_failures.is_empty(),
            "{} failures",
            header_failures.len()
        );
        assert_eq!(missing_bank, 0, "every linked bank is installed");
        assert!(
            partial_files.is_empty(),
            "{} files do not decode completely",
            partial_files.len()
        );
        assert!(
            no_instance_events * 100 <= events * 5,
            "{no_instance_events} of {events} events have no sound definition instance"
        );
    }

    /// Every loose FEV in the install reaches its declared trailer, including all localized voices.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn install_fevs_consume_fully() {
        let paths = crate::reader::files_with_extension(&install_dir(), "fev");
        let mut partial: Vec<String> = Vec::new();
        let mut lists = 0;
        let mut entries = 0;
        for path in &paths {
            let data = std::fs::read(path).unwrap();
            let fev = FevFile::parse(&data).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            if !fev.warnings.is_empty() {
                partial.push(format!("{}: {}", path.display(), fev.warnings[0]));
                continue;
            }
            for (event_path, event) in fev.events() {
                let Some(lines) = &event.all_lines_list else {
                    continue;
                };
                if !lines
                    .split(';')
                    .any(|s| s.ends_with("_m") || s.ends_with("_f"))
                {
                    continue;
                }
                let definition_name = format!("/{}", event.categories[0]);
                let definition = fev
                    .sound_definitions
                    .iter()
                    .find(|d| d.name == definition_name)
                    .unwrap_or_else(|| {
                        panic!("{} {event_path}: missing {definition_name}", path.display())
                    });
                // 0x5ba8e7 sends the position in the list to the event. Check every shipped
                // localized entry against the sample that the player resolves by its stem.
                assert_eq!(
                    definition.entries.len(),
                    lines.split(';').count(),
                    "{} {event_path}",
                    path.display()
                );
                for (requested, entry) in lines.split(';').zip(&definition.entries) {
                    let WaveKind::Sample(wave) = &entry.kind else {
                        panic!("{} {event_path} {requested} has no sample", path.display())
                    };
                    assert_eq!(
                        requested,
                        sample_stem(&wave.wave),
                        "{} {event_path}",
                        path.display()
                    );
                    entries += 1;
                }
                lists += 1;
            }
        }
        eprintln!(
            "FEV files: {}, consumed exactly: {}",
            paths.len(),
            paths.len() - partial.len()
        );
        eprintln!("Localized programmer-voice lists: {lists}, matching entries: {entries}");
        assert!(entries > 0);
        assert!(partial.is_empty(), "FEVs that did not decode: {partial:?}");
    }

    /// Call `f` on every event of `group` and its subgroups.
    fn count_groups(group: &EventGroup, f: &mut dyn FnMut(&Event)) {
        for event in &group.events {
            f(event);
        }
        for sub in &group.subgroups {
            count_groups(sub, f);
        }
    }

    /// Events of `group` whose instances name definitions, none of which has a sample.
    fn count_placeholders(group: &EventGroup, fev: &FevFile) -> usize {
        let mut n = 0;
        count_groups(group, &mut |event| {
            let has_sample = event
                .definitions
                .iter()
                .filter_map(|&i| fev.sound_definitions.get(i))
                .any(|def| !def.waves.is_empty());
            if !event.definitions.is_empty() && !has_sample {
                n += 1;
            }
        });
        n
    }

    /// A random source that returns `values` in turn, then repeats the last.
    fn rolls(values: &[u32]) -> impl FnMut() -> u32 {
        let values = values.to_vec();
        let mut i = 0;
        move || {
            let v = values[i.min(values.len() - 1)];
            i += 1;
            v
        }
    }

    #[test]
    fn sequential_modes_walk_the_entries_in_file_order_and_wrap() {
        for mode in [PlayMode::Sequential, PlayMode::SequentialNoRepeat] {
            let mut state = PickState::default();
            let mut rand = rolls(&[0]);
            let picks: Vec<usize> = (0..7)
                .map(|_| pick_entry(mode, &[100, 100, 100], &mut state, &mut rand).unwrap())
                .collect();
            assert_eq!(picks, [0, 1, 2, 0, 1, 2, 0], "{mode:?}");
        }
    }

    #[test]
    fn random_mode_follows_the_weights() {
        let weights = [10, 0, 30];
        let mut state = PickState::default();
        // total 40: rolls 0 to 9 pick entry 0, 10 to 39 pick entry 2 (entry 1 has no weight).
        let picks: Vec<usize> = [0u32, 9, 10, 39, 40, 49, 50]
            .iter()
            .map(|&r| {
                let mut rand = rolls(&[r]);
                pick_entry(PlayMode::Random, &weights, &mut state, &mut rand).unwrap()
            })
            .collect();
        assert_eq!(picks, [0, 0, 2, 2, 0, 0, 2]);
    }

    #[test]
    fn random_no_repeat_moves_on_from_the_last_entry() {
        let mut state = PickState::default();
        let mut rand = rolls(&[1]);
        let first = pick_entry(PlayMode::RandomNoRepeat, &[1, 1, 1], &mut state, &mut rand);
        assert_eq!(first, Some(1));
        // The same roll lands on 1 again: the engine takes the next entry.
        let second = pick_entry(PlayMode::RandomNoRepeat, &[1, 1, 1], &mut state, &mut rand);
        assert_eq!(second, Some(2));
        // Plain random may repeat.
        let mut state = PickState::default();
        let a = pick_entry(PlayMode::Random, &[1, 1, 1], &mut state, &mut rand);
        let b = pick_entry(PlayMode::Random, &[1, 1, 1], &mut state, &mut rand);
        assert_eq!((a, b), (Some(1), Some(1)));
    }

    #[test]
    fn shuffle_plays_every_entry_before_reshuffling_and_never_repeats_across_the_seam() {
        let mut state = PickState::default();
        // A deterministic but varied source.
        let mut seed = 12345u32;
        let mut rand = move || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (seed >> 16) & 0x7fff
        };
        let weights = [100; 5];
        let picks: Vec<usize> = (0..60)
            .map(|_| pick_entry(PlayMode::Shuffle, &weights, &mut state, &mut rand).unwrap())
            .collect();
        // After the first (short) round, every window of five consecutive plays that starts at a
        // round boundary holds each entry once; across a seam the same entry never plays twice.
        for w in picks.windows(2).skip(4) {
            assert_ne!(w[0], w[1], "{picks:?}");
        }
        for round in picks[4..].as_chunks::<5>().0 {
            let mut sorted = round.to_vec();
            sorted.sort_unstable();
            assert_eq!(sorted, [0, 1, 2, 3, 4], "{picks:?}");
        }
    }

    #[test]
    fn programmer_selected_and_single_entries_play_the_first() {
        let mut state = PickState::default();
        let mut rand = rolls(&[3]);
        for _ in 0..3 {
            assert_eq!(
                pick_entry(
                    PlayMode::ProgrammerSelected,
                    &[5, 5, 5],
                    &mut state,
                    &mut rand
                ),
                Some(0)
            );
        }
        assert_eq!(
            pick_entry(PlayMode::Random, &[100], &mut state, &mut rand),
            Some(0)
        );
        assert_eq!(
            pick_entry(PlayMode::Shuffle, &[], &mut state, &mut rand),
            None
        );
    }

    fn template(words: &[(usize, u32)]) -> SoundTemplate {
        let mut t = [0u32; 15];
        t[4] = 1.0f32.to_bits();
        t[8] = 1.0f32.to_bits();
        for &(i, w) in words {
            t[i] = w;
        }
        SoundTemplate { words: t }
    }

    #[test]
    fn templates_name_their_play_mode_and_variation() {
        assert_eq!(
            template(&[(0, 2)]).play_mode(),
            Some(PlayMode::RandomNoRepeat)
        );
        assert_eq!(template(&[(0, 9)]).play_mode(), None);
        // No randomisation: unit gain and pitch, and no random numbers are drawn.
        let t = template(&[]);
        let mut calls = 0;
        let mut rand = || {
            calls += 1;
            0
        };
        assert_eq!(variation(&t, &mut rand), (1.0, 1.0));
        assert_eq!(calls, 0);
        // Volume randomised down to 0.5, the roll at the top and bottom of its range.
        let t = template(&[(4, 0.8f32.to_bits()), (8, 0.5f32.to_bits())]);
        let (hi, _) = variation(&t, &mut rolls(&[32767]));
        let (lo, _) = variation(&t, &mut rolls(&[0]));
        assert!(
            (hi - 0.8).abs() < 1e-5 && (lo - 0.4).abs() < 1e-5,
            "{hi} {lo}"
        );
        // Pitch 0.0625 (a quarter octave) and a spread of 0.0625: between 0 and half an octave.
        let t = template(&[(9, 0.0625f32.to_bits()), (13, 0.0625f32.to_bits())]);
        let (_, low) = variation(&t, &mut rolls(&[0]));
        let (_, high) = variation(&t, &mut rolls(&[32767]));
        assert!((low - 1.0).abs() < 1e-5, "{low}");
        assert!((high - 2f32.powf(0.5)).abs() < 1e-4, "{high}");
    }

    #[test]
    fn a_stinger_event_names_its_definition_without_an_instance_marker() {
        // layer count 1, definition 35, two zero u16, the float 1.0
        let mut data = vec![0u8; 8];
        data.extend_from_slice(&1u32.to_le_bytes());
        data.extend_from_slice(&35u16.to_le_bytes());
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&1.0f32.to_le_bytes());
        data.extend_from_slice(&[0; 16]);
        assert_eq!(instance_definitions(&data, 8, data.len()), [35]);
        // Not a stinger: no 1.0 where the record has it.
        let mut bad = data.clone();
        bad[8 + 13] = 0;
        assert!(instance_definitions(&bad, 8, bad.len()).is_empty());
        // A normal instance still wins.
        let mut normal = vec![0u8; 8];
        normal.extend_from_slice(&[2, 0, 0xff, 0xff, 0, 0, 1, 0, 0, 0, 7, 0, 0, 0, 0, 0]);
        assert_eq!(instance_definitions(&normal, 8, normal.len()), [7]);
    }

    fn template_of<'a>(fev: &'a FevFile, def: &SoundDefinition) -> &'a SoundTemplate {
        &fev.templates[def.template as usize]
    }

    /// Play modes, weights and stingers over every FEV of the install (pass 227). The play mode
    /// is the first template word; the distribution is printed for NOTES.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn install_play_mode_census() {
        use std::collections::BTreeMap;
        let paths = crate::reader::files_with_extension(&install_dir(), "fev");
        let mut files = 0;
        let mut defs_by_mode: BTreeMap<String, usize> = BTreeMap::new();
        let mut multi_by_mode: BTreeMap<String, usize> = BTreeMap::new();
        let mut events_by_mode: BTreeMap<String, usize> = BTreeMap::new();
        let mut unknown_modes = 0;
        let mut weights: BTreeMap<u32, usize> = BTreeMap::new();
        let mut vol_random = 0;
        let mut pitch_random = 0;
        let mut pitch_shifted = 0;
        let mut stingers = 0;
        let mut stingers_with_definition = 0;
        let mut stinger_names: BTreeMap<String, usize> = BTreeMap::new();
        for path in &paths {
            let data = std::fs::read(path).unwrap();
            let fev = FevFile::parse(&data).unwrap();
            files += 1;
            for def in &fev.sound_definitions {
                let t = template_of(&fev, def);
                let Some(mode) = t.play_mode() else {
                    unknown_modes += 1;
                    continue;
                };
                *defs_by_mode.entry(format!("{mode:?}")).or_default() += 1;
                if def.entries.len() >= 2 {
                    *multi_by_mode.entry(format!("{mode:?}")).or_default() += 1;
                    for e in &def.entries {
                        *weights.entry(e.weight).or_default() += 1;
                    }
                }
                if t.volume_random_min() < 1.0 {
                    vol_random += 1;
                }
                let (p, spread) = t.pitch();
                if spread > 0.0 {
                    pitch_random += 1;
                }
                if p != 0.0 {
                    pitch_shifted += 1;
                }
            }
            for (event_path, event) in fev.events() {
                let multi = event
                    .definitions
                    .iter()
                    .any(|&i| fev.sound_definitions[i].entries.len() >= 2);
                if multi {
                    let mode =
                        template_of(&fev, &fev.sound_definitions[event.definitions[0]]).play_mode();
                    *events_by_mode.entry(format!("{mode:?}")).or_default() += 1;
                }
                if event_path.to_ascii_lowercase().contains("/stingers/") {
                    stingers += 1;
                    if !event.definitions.is_empty() {
                        stingers_with_definition += 1;
                    }
                    *stinger_names.entry(event.name.clone()).or_default() += 1;
                }
            }
        }
        eprintln!("FEV files: {files}");
        eprintln!("definitions by play mode: {defs_by_mode:?} (unknown mode {unknown_modes})");
        eprintln!("definitions with 2+ entries by play mode: {multi_by_mode:?}");
        eprintln!("events with 2+ entries in their first definition, by mode: {events_by_mode:?}");
        eprintln!("entry weights of multi-entry definitions: {weights:?}");
        eprintln!(
            "volume randomised {vol_random}, pitch randomised {pitch_random}, pitch shifted {pitch_shifted}"
        );
        eprintln!(
            "stinger events {stingers}, with a definition {stingers_with_definition}, names {stinger_names:?}"
        );
        assert_eq!(unknown_modes, 0);
    }
}
