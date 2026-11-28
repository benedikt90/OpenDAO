//! Area and scripted music: which FSB track each music preset plays, and the crossfade between
//! two tracks.
//!
//! A preset (`music\Human_noble_origin` in an ARE, or the argument of `PlayMusic`) names a
//! top-level group of `music.fev`. The group's `main` event names its track through its sound
//! definition instances (decoded in `media::fev`): `Human_noble_origin/main` plays
//! `ingame_music/DA_m_human_noble_a.wav` from `music_bank_strm_new`.
//!
//! Groups whose `main` event has no decoded track are matched by name, as before: a group is
//! matched to the sound definition whose name has the same key: the name with its prefixes,
//! its `_origin` and its number and mode suffixes removed (`a` ambient, `c` combat). Groups with
//! no such definition have no track and are listed in [`MusicIndex::unmatched`].

use dragonage::det::HashMap;

use aurora::filetype;
use aurora::resman::ResMan;
use media::fev::{EventGroup, FevFile, MusicStateRegions, SoundDefinition, WaveRef};
use media::mixer::VoiceId;

use crate::audio::SoundIndex;

pub const MENU_MUSIC: &str = "music/_menu";
pub const CHARGEN_MUSIC: &str = "music/_menu/chargen";

#[derive(Debug)]
struct MainEvent {
    regions: Option<MusicStateRegions>,
    fade_in: f32,
    fade_out: f32,
}

/// The tracks of the music presets, by preset name.
#[derive(Debug, Default)]
pub struct MusicIndex {
    /// Lowercase group name to the track its `main` event plays (bank and exact sample name).
    tracks: HashMap<String, WaveRef>,
    main_events: HashMap<String, MainEvent>,
    /// The named character-creation event in the menu music group.
    menu_chargen: Option<(WaveRef, MainEvent)>,
    /// Lowercase group name to the track of its `combat` event: the layer that plays over the
    /// main track while the music is intensified (see `SetMusicIntensity`).
    combat: HashMap<String, WaveRef>,
    /// Lowercase group name to the track of its `death` event: what plays when the party dies.
    death: HashMap<String, WaveRef>,
    death_regions: HashMap<String, MusicStateRegions>,
    /// Lowercase group name to the lowercase names of the events in its `stingers` subgroup
    /// (`from_main`, `to_main`, `to_death`).
    stingers: HashMap<String, Vec<String>>,
    /// Groups that have a `main` event but no track.
    pub unmatched: Vec<String>,
    /// Groups that have a `main` event.
    pub groups: usize,
}

impl MusicIndex {
    /// Build from `music.fev` in the install, if there is one.
    pub fn build(rm: &ResMan, names: &[(String, u16)], sounds: &SoundIndex) -> MusicIndex {
        let mut index = MusicIndex::default();
        let Some(fev_type) = filetype::from_extension("fev") else {
            return index;
        };
        let Some((name, _)) = names
            .iter()
            .find(|(name, ty)| *ty == fev_type && name.eq_ignore_ascii_case("music"))
        else {
            return index;
        };
        let Ok(data) = rm.get(name, fev_type) else {
            return index;
        };
        let Ok(fev) = FevFile::parse(&data) else {
            return index;
        };
        for group in &fev.event_groups {
            let Some(main) = group
                .events
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case("main"))
            else {
                continue;
            };
            index.main_events.insert(
                group.name.to_ascii_lowercase(),
                MainEvent {
                    regions: main.music_state_regions.clone(),
                    fade_in: main.fade_in_ms as f32 / 1000.0,
                    fade_out: main.fade_out_ms as f32 / 1000.0,
                },
            );
            if group.name.eq_ignore_ascii_case("_menu") {
                if let Some((event, wave)) = group
                    .events
                    .iter()
                    .find(|event| event.name.eq_ignore_ascii_case("chargen"))
                    .zip(decoded_event_track(group, &fev, sounds, "chargen"))
                {
                    index.menu_chargen = Some((
                        wave,
                        MainEvent {
                            regions: event.music_state_regions.clone(),
                            fade_in: event.fade_in_ms as f32 / 1000.0,
                            fade_out: event.fade_out_ms as f32 / 1000.0,
                        },
                    ));
                }
            }
            index.groups += 1;
            if let Some(wave) = decoded_event_track(group, &fev, sounds, "combat") {
                index.combat.insert(group.name.to_ascii_lowercase(), wave);
            }
            if let Some(wave) = decoded_event_track(group, &fev, sounds, "death") {
                index.death.insert(group.name.to_ascii_lowercase(), wave);
                if let Some(regions) = group
                    .events
                    .iter()
                    .find(|event| event.name.eq_ignore_ascii_case("death"))
                    .and_then(|event| event.music_state_regions.as_ref())
                {
                    index
                        .death_regions
                        .insert(group.name.to_ascii_lowercase(), regions.clone());
                }
            }
            if let Some(sub) = group
                .subgroups
                .iter()
                .find(|g| g.name.eq_ignore_ascii_case("stingers"))
            {
                let names = sub
                    .events
                    .iter()
                    .map(|e| e.name.to_ascii_lowercase())
                    .collect();
                index
                    .stingers
                    .insert(group.name.to_ascii_lowercase(), names);
            }
            let wave = decoded_event_track(group, &fev, sounds, "main").or_else(|| {
                pick_track(&group.name, &fev.sound_definitions)
                    .and_then(|def| def.waves.first())
                    .and_then(|wave| sounds.exact_sample(wave))
            });
            match wave {
                Some(wave) => {
                    index.tracks.insert(group.name.to_ascii_lowercase(), wave);
                }
                None => index.unmatched.push(group.name.clone()),
            }
        }
        index
    }

    /// The track of a preset: `music\Name` or `Name`, in any case.
    #[cfg(test)]
    pub fn track(&self, preset: &str) -> Option<&WaveRef> {
        self.track_event(preset, false).map(|(_, wave)| wave)
    }

    #[cfg(test)]
    pub fn combat_track(&self, preset: &str) -> Option<&WaveRef> {
        self.track_event(preset, true).map(|(_, wave)| wave)
    }

    /// The actual group and waveform, including preset aliases.
    pub fn track_event(&self, preset: &str, combat: bool) -> Option<(&String, &WaveRef)> {
        let key = preset_key(preset);
        let tracks = if combat { &self.combat } else { &self.tracks };
        tracks.get_key_value(&key).or_else(|| {
            let (_, alias) = PRESET_ALIASES.iter().find(|(from, _)| *from == key)?;
            tracks.get_key_value(*alias)
        })
    }

    /// Event path and fallback sample for a music preset.
    pub fn main_playback(&self, preset: &str) -> Option<(String, &WaveRef)> {
        if preset == CHARGEN_MUSIC {
            return Some((CHARGEN_MUSIC.to_owned(), &self.menu_chargen.as_ref()?.0));
        }
        let (group, wave) = self.track_event(preset, false)?;
        Some((format!("music/{group}/main"), wave))
    }

    pub fn main_audible(&self, preset: &str, state: f32) -> bool {
        self.main_event(preset)
            .and_then(|main| main.regions.as_ref())
            .is_none_or(|regions| regions.audible(state))
    }

    pub fn main_fade_in(&self, preset: &str) -> Option<f32> {
        self.main_event(preset).map(|main| main.fade_in)
    }

    pub fn main_fade_out(&self, preset: &str) -> Option<f32> {
        self.main_event(preset).map(|main| main.fade_out)
    }

    fn main_event(&self, preset: &str) -> Option<&MainEvent> {
        if preset == CHARGEN_MUSIC {
            return self.menu_chargen.as_ref().map(|(_, event)| event);
        }
        self.track_event(preset, false)
            .and_then(|(group, _)| self.main_events.get(group))
    }

    /// The track of a preset's `death` event: the trail that plays when the party dies.
    #[cfg(test)]
    pub fn death_track(&self, preset: &str) -> Option<&WaveRef> {
        let key = self.group_key(preset, |k| self.death.contains_key(k))?;
        self.death.get(&key)
    }

    /// The event path of a preset's `death` event, as the sound index names it.
    pub fn death_event(&self, preset: &str) -> Option<String> {
        let key = self.group_key(preset, |k| self.death.contains_key(k))?;
        Some(format!("music/{key}/death"))
    }

    pub fn death_audible(&self, preset: &str, state: f32) -> bool {
        self.group_key(preset, |k| self.death.contains_key(k))
            .and_then(|key| self.death_regions.get(&key))
            .is_none_or(|regions| regions.audible(state))
    }

    /// The event path of a preset's stinger `kind` (`from_main`, `to_main`, `to_death`), as the
    /// sound index names it (`music/<group>/stingers/<kind>`). None when the group has none.
    pub fn stinger_event(&self, preset: &str, kind: &str) -> Option<String> {
        let has = |key: &str| {
            self.stingers
                .get(key)
                .is_some_and(|names| names.iter().any(|name| name == kind))
        };
        let key = self.group_key(preset, has)?;
        Some(format!("music/{key}/stingers/{kind}"))
    }

    /// The group key of a preset (its name, or its alias) for which `has` holds.
    fn group_key(&self, preset: &str, has: impl Fn(&str) -> bool) -> Option<String> {
        let key = preset_key(preset);
        if has(&key) {
            return Some(key);
        }
        let alias = PRESET_ALIASES
            .iter()
            .find(|(from, _)| *from == key)
            .map(|(_, to)| to.to_string())?;
        has(&alias).then_some(alias)
    }

    /// Number of groups with a track.
    pub fn matched(&self) -> usize {
        self.tracks.len()
    }
}

/// The key a preset is looked up by: its path without the `music\` folder, lowercase.
pub fn preset_key(preset: &str) -> String {
    let path = preset.replace('\\', "/").to_ascii_lowercase();
    path.strip_prefix("music/").unwrap_or(&path).to_string()
}

/// The track a group's event `name` (`main`, `combat`) plays, from the sound definition instances
/// its layers name: the first sample of the first of those definitions that is in an installed
/// bank.
fn decoded_event_track(
    group: &EventGroup,
    fev: &FevFile,
    sounds: &SoundIndex,
    name: &str,
) -> Option<WaveRef> {
    let event = group
        .events
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(name))?;
    event
        .definitions
        .iter()
        .filter_map(|&index| fev.sound_definitions.get(index))
        .flat_map(|def| def.waves.iter())
        .find_map(|wave| sounds.exact_sample(wave))
}

/// Presets whose group has a different name, looked up by the group name. These are guesses from
/// the names, not from the data. `pre_camp` is left out: two Prelude groups could be meant.
const PRESET_ALIASES: &[(&str, &str)] = &[
    ("city_elf", "city_elf_origin"),
    ("pre_kwilds", "prelude_kwilds"),
];

/// Groups whose track has a different name. These are guesses from the names, not from the data.
/// Each is the track of the area that the group's name points at.
const TRACK_ALIASES: &[(&str, &str)] = &[
    ("players_camp", "party_camp"),
    ("lothering", "lot_village"),
    ("arl_eamon_village_day", "arl_village"),
    ("arl_eamon_village_night", "arl_village"),
];

/// The sound definition that plays the `main` track of group `group`, if any. Ambient (`a`)
/// definitions are preferred over the ones without a mode, and combat (`c`) ones are never used.
pub fn pick_track<'a>(group: &str, defs: &'a [SoundDefinition]) -> Option<&'a SoundDefinition> {
    let (key, _) = music_name(group);
    let want = TRACK_ALIASES
        .iter()
        .find(|(from, _)| *from == key)
        .map_or(key, |(_, to)| to.to_string());
    let mut plain = None;
    for def in defs.iter().filter(|d| !d.waves.is_empty()) {
        let leaf = def.name.rsplit('/').next().unwrap_or(&def.name);
        let (key, mode) = music_name(leaf);
        if key != want {
            continue;
        }
        match mode {
            Some('a') => return Some(def),
            Some('c') => {}
            _ => plain = plain.or(Some(def)),
        }
    }
    plain
}

/// The key of a music name and its mode letter (`a`, `c`, or none).
///
/// `DA_music_human_noble_a` and `Human_noble_origin` both give `human_noble`. Spaces and hyphens
/// count as underscores.
pub fn music_name(name: &str) -> (String, Option<char>) {
    let mut key = name.to_ascii_lowercase().replace([' ', '-'], "_");
    for prefix in ["da_music_", "da_m_", "da_", "music_", "conv_"] {
        if let Some(rest) = key.strip_prefix(prefix) {
            key = rest.to_string();
            break;
        }
    }
    let mut mode = None;
    loop {
        if let Some(rest) = key.strip_suffix("_origin") {
            key = rest.to_string();
        } else if let Some(rest) = strip_number(&key) {
            key = rest.to_string();
        } else if let Some((rest, letter)) = strip_mode(&key) {
            key = rest.to_string();
            mode = mode.or(Some(letter));
        } else {
            return (key, mode);
        }
    }
}

/// `name_02` becomes `name`.
fn strip_number(key: &str) -> Option<&str> {
    let digits = key.trim_end_matches(|c: char| c.is_ascii_digit());
    if digits.len() == key.len() {
        return None;
    }
    digits.strip_suffix('_')
}

/// `name_a` or `name_c2` becomes `name`, with its mode letter.
fn strip_mode(key: &str) -> Option<(&str, char)> {
    let letters = key.trim_end_matches(|c: char| c.is_ascii_digit());
    let letter = letters.chars().last()?;
    if letter != 'a' && letter != 'c' {
        return None;
    }
    let rest = letters[..letters.len() - 1].strip_suffix('_')?;
    Some((rest, letter))
}

/// A crossfade from one voice to another, with equal-power gains so the level stays even.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crossfade {
    pub from: Option<VoiceId>,
    pub to: Option<VoiceId>,
    elapsed: f32,
    out_length: f32,
    in_length: f32,
    out_initial_gain: f32,
}

impl Crossfade {
    /// Each voice takes its own event's fade time. An interrupted incoming voice starts its
    /// outgoing fade at the current level.
    pub fn new(
        from: Option<VoiceId>,
        to: Option<VoiceId>,
        out_length: f32,
        in_length: f32,
        out_initial_gain: f32,
    ) -> Crossfade {
        Crossfade {
            from,
            to,
            elapsed: 0.0,
            out_length: if from.is_some() { out_length } else { 0.0 },
            in_length: if to.is_some() { in_length } else { 0.0 },
            out_initial_gain,
        }
    }

    /// Move the fade on by `dt` seconds. Returns the gains of `from` and `to` now, and whether
    /// the fade is over.
    pub fn advance(&mut self, dt: f32) -> (f32, f32, bool) {
        let length = self.out_length.max(self.in_length);
        self.elapsed = (self.elapsed + dt.max(0.0)).min(length);
        let out = self.out_initial_gain * (1.0 - Self::progress(self.elapsed, self.out_length));
        (out, self.incoming_gain(), self.elapsed >= length)
    }

    /// The gain of the incoming voice now.
    pub fn incoming_gain(&self) -> f32 {
        Self::progress(self.elapsed, self.in_length)
    }

    fn progress(elapsed: f32, length: f32) -> f32 {
        if length > 0.0 {
            (elapsed / length).min(1.0)
        } else {
            1.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_music_theme_only_uses_its_groups_cues() {
        let wave = |w: &str| WaveRef {
            bank: "b".into(),
            wave: w.into(),
        };
        let mut index = MusicIndex::default();
        index.tracks.insert("tavern".into(), wave("t"));
        index.tracks.insert("village_day".into(), wave("v"));
        index.tracks.insert("village_night".into(), wave("n"));
        index.combat.insert("village_day".into(), wave("vc"));
        index.combat.insert("human_noble_origin".into(), wave("dc"));
        index.death.insert("human_noble_origin".into(), wave("dd"));
        index.stingers.insert(
            "human_noble_origin".into(),
            vec!["from_main".into(), "to_main".into()],
        );
        index
            .stingers
            .insert("tavern".into(), vec!["to_death".into()]);
        assert_eq!(index.combat_track("village_day").unwrap().wave, "vc");
        assert!(index.combat_track("village_night").is_none());
        assert!(index.combat_track("tavern").is_none());
        assert_eq!(index.death_event("tavern"), None);
        assert_eq!(index.stinger_event("tavern", "from_main"), None);
        assert_eq!(
            index.stinger_event("tavern", "to_death").unwrap(),
            "music/tavern/stingers/to_death"
        );
        assert_eq!(index.stinger_event("tavern", "no_such_cue"), None);
    }

    fn def(name: &str, wave: &str) -> SoundDefinition {
        SoundDefinition {
            name: name.to_string(),
            template: 0,
            waves: vec![WaveRef {
                bank: "music_bank_strm_new".to_string(),
                wave: wave.to_string(),
            }],
            entries: Vec::new(),
        }
    }

    #[test]
    fn groups_match_their_ambient_definitions() {
        let defs = [
            def(
                "/music_ingame/DA_music_human_noble_a",
                "ingame_music/DA_m_human_noble_a.wav",
            ),
            def(
                "/music_ingame/DA_music_mage_origin_a",
                "ingame_music/DA_m_mage_origin_aV3.wav",
            ),
            def(
                "/music_ingame/DA_music_dwarf_commoner_a",
                "ingame_music/DA_m_dwarf_commoner_a.wav",
            ),
        ];
        assert_eq!(
            pick_track("Human_noble_origin", &defs).map(|d| d.name.as_str()),
            Some(defs[0].name.as_str())
        );
        assert_eq!(
            pick_track("Mage Origin", &defs).map(|d| d.name.as_str()),
            Some(defs[1].name.as_str())
        );
        assert_eq!(
            pick_track("Dwarf_Commoner_Origin", &defs).map(|d| d.name.as_str()),
            Some(defs[2].name.as_str())
        );
        assert!(pick_track("ARL_Eamon_village_day", &defs).is_none());
    }

    #[test]
    fn combat_and_death_definitions_are_not_the_main_track() {
        let defs = [
            def(
                "/music_ingame/DA_music_denerim_c",
                "ingame_music/DA_m_denerim_c.wav",
            ),
            def(
                "/music_ingame/da_death_denerim",
                "ingame_music/denerim_c1_trail.wav",
            ),
        ];
        assert!(
            pick_track("Denerim", &defs).is_none(),
            "a combat track is not the main track"
        );
        assert!(pick_track("Death", &defs).is_none());
    }

    #[test]
    fn ambient_is_preferred_over_plain_names() {
        let defs = [
            def("/music_ingame/dalish", "ingame_music/dalish.wav"),
            def(
                "/music_ingame/DA_music_dalish_elf_a",
                "ingame_music/DA_m_dalish_elf_a.wav",
            ),
        ];
        assert_eq!(
            pick_track("Dalish_Elf_Origin", &defs).map(|d| d.name.as_str()),
            Some(defs[1].name.as_str())
        );
        assert_eq!(
            pick_track("dalish", &defs).map(|d| d.name.as_str()),
            Some(defs[0].name.as_str())
        );
    }

    #[test]
    fn music_names_drop_prefixes_numbers_and_modes() {
        assert_eq!(
            music_name("DA_m_denerim_a_01"),
            ("denerim".to_string(), Some('a'))
        );
        assert_eq!(
            music_name("arl_village_a1"),
            ("arl_village".to_string(), Some('a'))
        );
        assert_eq!(
            music_name("Landsmeet_denerim_1"),
            ("landsmeet_denerim".to_string(), None)
        );
        assert_eq!(music_name("Mage Origin"), ("mage".to_string(), None));
        assert_eq!(
            music_name("lot_village_a3"),
            ("lot_village".to_string(), Some('a'))
        );
    }

    #[test]
    fn presets_are_looked_up_without_their_folder_and_case() {
        assert_eq!(
            preset_key("music\\Human_noble_origin"),
            "human_noble_origin"
        );
        assert_eq!(preset_key("Mage Origin"), "mage origin");
    }

    #[test]
    fn index_maps_presets_to_exact_sample_names() {
        let mut index = MusicIndex::default();
        index.tracks.insert(
            "human_noble_origin".to_string(),
            WaveRef {
                bank: "music_bank_strm_new".to_string(),
                wave: "DA_m_human_noble_a.wav".to_string(),
            },
        );
        assert_eq!(
            index
                .track("music\\Human_noble_origin")
                .map(|w| w.wave.as_str()),
            Some("DA_m_human_noble_a.wav")
        );
        assert!(index.track("music\\Nowhere").is_none());
    }

    #[test]
    fn presets_fall_back_to_their_alias_group() {
        let mut index = MusicIndex::default();
        let wave = WaveRef {
            bank: "music_bank_strm_new".to_string(),
            wave: "DA_m_city_elf_a.wav".to_string(),
        };
        index
            .tracks
            .insert("city_elf_origin".to_string(), wave.clone());
        assert_eq!(index.track("music\\city_elf"), Some(&wave));
        assert_eq!(index.track("music\\City_Elf_Origin"), Some(&wave));
        assert!(index.track("music\\pre_camp").is_none());
    }

    #[test]
    fn crossfade_uses_the_two_event_durations_and_current_outgoing_gain() {
        let mut fade = Crossfade::new(Some(VoiceId(1)), Some(VoiceId(2)), 2.0, 4.0, 0.5);
        assert_eq!(fade.advance(0.0), (0.5, 0.0, false));
        assert_eq!(fade.advance(1.0), (0.25, 0.25, false));
        assert_eq!(fade.advance(1.0), (0.0, 0.5, false));
        assert_eq!(fade.advance(2.0), (0.0, 1.0, true));
        assert_eq!(fade.from, Some(VoiceId(1)));
        assert_eq!(fade.to, Some(VoiceId(2)));
    }

    #[test]
    fn crossfade_with_no_voices_and_zero_length_still_finishes() {
        let mut fade = Crossfade::new(None, None, 0.0, 0.0, 1.0);
        assert!(fade.advance(0.01).2);
        assert_eq!(fade.incoming_gain(), 1.0);
    }
}
