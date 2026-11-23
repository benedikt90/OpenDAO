//! The audio triggers of an area: the `TriggerList` structs with a `Type` (3 reverb, 4 audio volume, 5 music volume;
//! the exe's `CCTriggerAudioReverb`, `CCTriggerAudioVolume`, `CCTriggerAudioMusicVolume`, loaders `0x7999f8`, `0x799b12`,
//! `0x799ad0`). Each is a polygon like a script trigger's (`dragonage::trigger::Volume`) that the party's leader stands
//! in or not:
//!
//! - type 3 and 4 carry a `ReverbPreset`, the name of a reverb of `master_reverb.fev` (38 of them: FMOD's presets and the
//!   "DA custom ..." ones); the reverb of the highest-`Priority` zone the party stands in is on, else the area's own
//!   `ReverbPreset`, else none.
//! - type 4 also carries a `SoundList` (6,403 entries over the install) with the layout of the area's list: those entries
//!   sound while the party stands in the zone (see `AppAudio::sync_zones`).
//! - type 5 carries music volume states (see [`MusicZone`]).

use aurora::gff3::Struct;
use aurora::gff4_write::{Record, Value};
use dragonage::trigger::Volume;

/// What a zone does while the party is in it.
pub(super) enum ZoneKind {
    /// Type 3: a reverb alone.
    Reverb,
    /// Type 4: a reverb and the ambient entries `first..first + count` of the app's list.
    Sounds { first: usize, count: usize },
    /// Type 5: music volume states.
    Music(MusicZone),
}

/// The fields of a `Type` 5 trigger. The delays are in seconds (the exe's loader multiplies the stored milliseconds by
/// 0.001, `0x799ad0`).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct MusicZone {
    pub enter_state: i32,
    pub exit_state: i32,
    pub enter_delay: f32,
    pub exit_delay: f32,
}

pub(super) struct Zone {
    pub volume: Volume,
    pub kind: ZoneKind,
    pub tag: String,
    /// `ReverbPreset`; empty for none.
    pub preset: String,
    /// `Priority` (type 3 only; 0 where the struct has none).
    pub priority: i32,
    /// The party's leader stood inside at the last update.
    pub inside: bool,
}

/// What a `TriggerList` struct of `Type` 3 to 5 holds, apart from the sound entries (the caller reads those with the
/// area's own reader). None for a script trigger or another type.
pub(super) fn read_zone<'a>(
    trigger: &Struct<'a>,
) -> Option<(Zone, Option<aurora::gff3::List<'a>>)> {
    let kind = trigger.get_sint("Type").ok().flatten()?;
    if !(3..=5).contains(&kind) {
        return None;
    }
    let coord = |label: &str| trigger.get_double(label).ok().flatten().unwrap_or(0.0) as f32;
    let mut geometry = Vec::new();
    if let Ok(list) = trigger.list("Geometry") {
        for point in list.iter() {
            let p = |label: &str| point.get_double(label).ok().flatten().unwrap_or(0.0) as f32;
            geometry.push([p("XPoint"), p("YPoint"), p("ZPoint")]);
        }
    }
    let volume = Volume::new(
        [coord("XPosition"), coord("YPosition"), coord("ZPosition")],
        [
            coord("XOrientation"),
            coord("YOrientation"),
            coord("ZOrientation"),
            coord("WOrientation"),
        ],
        &geometry,
    );
    let int = |label: &str| trigger.get_sint(label).ok().flatten().unwrap_or(0) as i32;
    // The delays are stored as integers or floats, depending on the file
    let ms = |label: &str| {
        let v = trigger.get_double(label).ok().flatten();
        v.or_else(|| trigger.get_sint(label).ok().flatten().map(|i| i as f64))
            .unwrap_or(0.0) as f32
            * 0.001
    };
    let zone_kind = match kind {
        5 => ZoneKind::Music(MusicZone {
            enter_state: int("EnterState"),
            exit_state: int("ExitState"),
            enter_delay: ms("EnterStateDelay"),
            exit_delay: ms("ExitStateDelay"),
        }),
        4 => ZoneKind::Sounds { first: 0, count: 0 },
        _ => ZoneKind::Reverb,
    };
    let sounds = if kind == 4 {
        trigger.list("SoundList").ok()
    } else {
        None
    };
    Some((
        Zone {
            volume,
            kind: zone_kind,
            tag: trigger.get_string("Tag").ok().flatten().unwrap_or_default(),
            preset: trigger
                .get_string("ReverbPreset")
                .ok()
                .flatten()
                .unwrap_or_default(),
            priority: int("Priority"),
            inside: false,
        },
        sounds,
    ))
}

pub(super) fn saved_record(value: &Value) -> Option<&Record> {
    match value {
        Value::Struct(record) | Value::Generic(record) => Some(record),
        _ => None,
    }
}

pub(super) fn saved_int(record: &Record, label: u32) -> Option<i32> {
    match record.get(label)? {
        Value::Uint8(value) => Some(i32::from(*value)),
        Value::Sint8(value) => Some(i32::from(*value)),
        Value::Uint16(value) => Some(i32::from(*value)),
        Value::Sint16(value) => Some(i32::from(*value)),
        Value::Uint32(value) => i32::try_from(*value).ok(),
        Value::Sint32(value) => Some(*value),
        _ => None,
    }
}

pub(super) fn saved_float(record: &Record, label: u32) -> Option<f32> {
    match record.get(label)? {
        Value::Float32(value) => Some(*value),
        Value::Float64(value) => Some(*value as f32),
        _ => None,
    }
}

pub(super) fn saved_text(record: &Record, label: u32) -> Option<&str> {
    match record.get(label)? {
        Value::String(text) => Some(text),
        _ => None,
    }
}

pub(super) fn saved_list(record: &Record, label: u32) -> &[Value] {
    match record.get(label) {
        Some(Value::List(_, values)) => values,
        _ => &[],
    }
}

/// The save loader dispatches the trigger class by label 16112 and reads the volume's
/// own sound list at `0x79a656`. Music delays in the save are already in seconds.
pub(super) fn read_saved_zone(trigger: &Record) -> Option<(Zone, &[Value])> {
    if saved_int(trigger, 16201) == Some(0) {
        return None;
    }
    let kind = saved_int(trigger, 16112)?;
    let zone = match kind {
        3 => ZoneKind::Reverb,
        4 => ZoneKind::Sounds { first: 0, count: 0 },
        5 => ZoneKind::Music(MusicZone {
            enter_state: saved_int(trigger, 16113).unwrap_or_default(),
            exit_state: saved_int(trigger, 16114).unwrap_or_default(),
            enter_delay: saved_float(trigger, 16115).unwrap_or_default(),
            exit_delay: saved_float(trigger, 16116).unwrap_or_default(),
        }),
        _ => return None,
    };
    let Value::Vector3f(position) = trigger.get(4)? else {
        return None;
    };
    let orientation = match trigger.get(5) {
        Some(Value::Quaternionf(q)) => *q,
        _ => [0.0, 0.0, 0.0, 1.0],
    };
    let geometry: Vec<_> = saved_list(trigger, 16101)
        .iter()
        .filter_map(|point| match point {
            Value::Vector3f(p) => Some(*p),
            _ => None,
        })
        .collect();
    Some((
        Zone {
            volume: Volume::new(*position, orientation, &geometry),
            kind: zone,
            tag: saved_text(trigger, 16222).unwrap_or_default().to_owned(),
            preset: saved_text(trigger, 16108).unwrap_or_default().to_owned(),
            priority: 0,
            inside: false,
        },
        saved_list(trigger, 16111),
    ))
}

/// The reverb that is on for a party at `point`: the preset of the highest-priority zone that contains it and names a
/// preset (the later zone wins a tie), else the area's `area_preset`. Empty for none. GUESSED: the exe's `Priority` rule is
/// not read; type 4 zones, which have no `Priority`, count as 0.
pub(super) fn reverb_preset<'a>(zones: &'a [Zone], area_preset: &'a str) -> &'a str {
    zones
        .iter()
        .filter(|z| z.inside && !z.preset.is_empty() && !matches!(z.kind, ZoneKind::Music(_)))
        .max_by_key(|z| z.priority)
        .map_or(area_preset, |z| z.preset.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora::gff3::Gff3;

    fn zone(kind: ZoneKind, preset: &str, priority: i32, inside: bool) -> Zone {
        Zone {
            volume: Volume::new([0.0; 3], [0.0; 4], &[]),
            kind,
            tag: String::new(),
            preset: preset.into(),
            priority,
            inside,
        }
    }

    #[test]
    fn the_highest_priority_zone_the_party_is_in_sets_the_reverb() {
        let zones = vec![
            zone(ZoneKind::Reverb, "Cave", 10, true),
            zone(ZoneKind::Reverb, "Hangar", 128, true),
            zone(ZoneKind::Reverb, "Arena", 200, false),
            zone(
                ZoneKind::Sounds { first: 0, count: 0 },
                "Stone room",
                0,
                true,
            ),
        ];
        assert_eq!(reverb_preset(&zones, "Plain"), "Hangar");
        assert_eq!(reverb_preset(&zones[2..3], "Plain"), "Plain");
        assert_eq!(reverb_preset(&[], ""), "");
    }

    #[test]
    fn a_trigger_struct_reads_as_its_zone_kind() {
        let mut w = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"ARE "),
            u32::from_be_bytes(*b"V3.2"),
        );
        let list = w.top().add_list("TriggerList");
        let t = list.add_struct(1);
        t.add_sint32("Type", 5);
        t.add_sint32("EnterState", 2);
        t.add_sint32("ExitState", 1);
        t.add_sint32("EnterStateDelay", 1500);
        let bytes = w.to_bytes();
        let gff = Gff3::parse(&bytes).expect("parse");
        let list = gff.top().list("TriggerList").expect("list");
        let entry = list.iter().next().expect("entry");
        let (zone, sounds) = read_zone(&entry).expect("a zone");
        assert!(sounds.is_none());
        let ZoneKind::Music(m) = zone.kind else {
            panic!("music zone")
        };
        assert_eq!((m.enter_state, m.exit_state), (2, 1));
        assert!((m.enter_delay - 1.5).abs() < 1e-6);
    }

    /// Needs a Dragon Age: Origins install in `DAO_PATH`. The install's audio triggers: how many of each kind, whether every
    /// `ReverbPreset` is in `master_reverb.fev`, the `Active` of the in-trigger entries, the states of the type 5 triggers.
    #[test]
    #[ignore]
    fn audio_triggers_in_install() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let (rm, names) =
            aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).expect("index");
        let are = aurora::filetype::from_extension("are").expect("are type");
        let fev = aurora::filetype::from_extension("fev").expect("fev type");
        let file =
            media::fev::FevFile::parse(&rm.get("master_reverb", fev).expect("fev")).expect("parse");
        let known: Vec<String> = file
            .reverbs
            .iter()
            .map(|r| r.name.to_ascii_lowercase())
            .collect();
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        let mut bump = |k: String| *counts.entry(k).or_default() += 1;
        for (name, _) in names.iter().filter(|(_, t)| *t == are) {
            let Ok(data) = rm.get(name, are) else {
                continue;
            };
            let Ok(gff) = Gff3::parse(&data) else {
                continue;
            };
            let top = gff.top();
            let area_preset = top
                .get_string("ReverbPreset")
                .ok()
                .flatten()
                .unwrap_or_default();
            if !area_preset.is_empty() {
                bump(format!(
                    "area preset {}",
                    if known.contains(&area_preset.to_ascii_lowercase()) {
                        "known"
                    } else {
                        "UNKNOWN"
                    }
                ));
            }
            let Ok(list) = top.list("TriggerList") else {
                continue;
            };
            for t in list.iter() {
                let Some((zone, sounds)) = read_zone(&t) else {
                    continue;
                };
                bump(format!(
                    "zone type {}",
                    match zone.kind {
                        ZoneKind::Reverb => 3,
                        ZoneKind::Sounds { .. } => 4,
                        ZoneKind::Music(_) => 5,
                    }
                ));
                if zone.volume.contains([0.0; 3]) && false {
                    bump("never".into());
                }
                if !zone.preset.is_empty() {
                    bump(format!(
                        "zone preset {}",
                        if known.contains(&zone.preset.to_ascii_lowercase()) {
                            "known"
                        } else {
                            "UNKNOWN"
                        }
                    ));
                    if !known.contains(&zone.preset.to_ascii_lowercase()) {
                        eprintln!("ZONES unknown preset {:?} in {name}", zone.preset);
                    }
                }
                if let Some(sounds) = sounds {
                    for e in sounds.iter() {
                        let active = e.get_sint("Active").ok().flatten().unwrap_or(-1);
                        bump(format!("zone entry Active {active}"));
                    }
                }
                if let ZoneKind::Music(m) = zone.kind {
                    if m.enter_state != 1 || m.exit_state != 1 {
                        eprintln!(
                            "MZONE {name} tag {:?} enter {} exit {} delays {} {}",
                            t.get_string("Tag").ok().flatten(),
                            m.enter_state,
                            m.exit_state,
                            m.enter_delay,
                            m.exit_delay
                        );
                    }
                    bump(format!(
                        "music enter {} exit {} delays {:.1} {:.1} script {:?} {:?}",
                        m.enter_state,
                        m.exit_state,
                        m.enter_delay,
                        m.exit_delay,
                        t.get_string("ScriptResRefID")
                            .ok()
                            .flatten()
                            .unwrap_or_default()
                            .is_empty(),
                        t.get_double("ScriptDelay").ok().flatten()
                    ));
                }
            }
        }
        for (k, v) in &counts {
            eprintln!("ZONES {k}: {v}");
        }
        let names: Vec<&str> = file.reverbs.iter().map(|r| r.name.as_str()).collect();
        eprintln!("ZONES {} reverbs: {names:?}", names.len());
        for r in &file.reverbs {
            eprintln!("ZONES {r:?}");
        }
    }
}
