//! The area's sound objects (`AREA_SOUNDS`, 16019 of an area record). Measured on the 21 retail saves (pass 799): the list
//! holds records for the area's own `SoundList`. Audio volumes save their separate lists in the
//! trigger records under label 16111. A sound record keeps the sound labels 16900 to
//! 16919 (tag, Active, sound, position, orientation, volume, pitch, fades, MaxDistanceMult, cone, priority, occludable), the
//! position again under 4, the tag again under 16222, and the object's id under 23.
//!
//! The port keeps the list from the area file ([`sound_records`]) and the `ActivateSoundByTag` states a script set
//! (`World::sound_states`), and writes them for an area its loaded save held no record of. A loaded area's own record is kept
//! (it holds the exe's own ids and states). The original area loader reads the two lists at
//! `0x683d9b` and `0x683df3`, and the audio-volume loader reads its placements at `0x79a656`.

use crate::save_session::OBJECT_ID;
use crate::world::World;
use aurora::gff3::Struct;
use aurora::gff4::FieldType;
use aurora::gff4_write::{Record, Value};

pub(crate) const AREA_SOUNDS: u32 = 16019;
/// Area names whose original audio records remain authoritative in the port's save.
pub(crate) const PORT_RESTORED_AUDIO_AREAS: u32 = 90010;
const TAG: u32 = 16900;
const ACTIVE: u32 = 16901;
const SOUND: u32 = 16902;
const OBJECT_TAG: u32 = 16222;

/// An area file `SoundList` entry as a save record, with its id left for [`World::area_sounds_value`] to give.
fn sound_record(entry: &Struct<'_>) -> Record {
    let f = |label: &str| entry.get_double(label).ok().flatten().unwrap_or(0.0) as f32;
    let i = |label: &str| entry.get_sint(label).ok().flatten().unwrap_or(0) as i32;
    let tag = entry.get_string("Tag").ok().flatten().unwrap_or_default();
    let (x, y, z) = (f("XPosition"), f("YPosition"), f("ZPosition"));
    let mut r = Record::new();
    r.set(crate::das::label::POSITION, Value::Vector3f([x, y, z]));
    r.set(OBJECT_TAG, Value::String(tag.clone()));
    r.set(TAG, Value::String(tag));
    r.set(ACTIVE, Value::Sint32(i("Active")));
    r.set(
        SOUND,
        Value::String(entry.get_string("Sound").ok().flatten().unwrap_or_default()),
    );
    for (label, v) in [(16903, x), (16904, y), (16905, z)] {
        r.set(label, Value::Float32(v));
    }
    for (label, name) in [
        (16906, "XOrientation"),
        (16907, "YOrientation"),
        (16908, "ZOrientation"),
        (16909, "WOrientation"),
        (16910, "Volume"),
        (16911, "Pitch"),
    ] {
        r.set(label, Value::Float32(f(name)));
    }
    r.set(16912, Value::Sint32(i("FadeIn")));
    r.set(16913, Value::Sint32(i("FadeOut")));
    for (label, name) in [
        (16914, "MaxDistanceMult"),
        (16915, "ConeInside"),
        (16916, "ConeOutside"),
        (16917, "ConeVolume"),
    ] {
        r.set(label, Value::Float32(f(name)));
    }
    r.set(16918, Value::Sint32(i("Priority")));
    r.set(16919, Value::Sint32(i("Occludable")));
    r
}

/// The records of an area file's own `SoundList`, in its order.
pub(crate) fn sound_records(top: &Struct<'_>) -> Vec<Record> {
    top.list("SoundList")
        .map(|list| list.iter().map(|e| sound_record(&e)).collect())
        .unwrap_or_default()
}

fn tag_of(record: &Record) -> String {
    match record.get(TAG) {
        Some(Value::String(s)) => s.to_ascii_lowercase(),
        _ => String::new(),
    }
}

impl World {
    /// The original save supplies the placements and audio volumes of a visited area. Older
    /// port saves wrote generic trigger rows, so they still use the authored ARE for audio.
    pub fn saved_area_audio(&self, area: &str) -> Option<&Record> {
        let root = self.loaded.tree.as_ref()?;
        if let Some(port) = root.get(crate::save_snapshot::PORT_STATE) {
            let (Value::Struct(port) | Value::Generic(port)) = port else {
                return None;
            };
            let Some(Value::List(_, names)) = port.get(PORT_RESTORED_AUDIO_AREAS) else {
                return None;
            };
            if !names
                .iter()
                .any(|value| matches!(value, Value::String(name) if name == area))
            {
                return None;
            }
        }
        let entry = crate::save_session::current_area_entry(root, area)?;
        matches!(entry.get(AREA_SOUNDS), Some(Value::List(_, _))).then_some(entry)
    }

    /// The current area's sound records with the states scripts set (`ActivateSoundByTag`).
    pub(crate) fn current_sound_records(&self) -> Vec<Record> {
        let mut records = self.area_sounds.clone();
        for r in &mut records {
            if let Some(&on) = self.sound_states.get(&tag_of(r)) {
                r.set(ACTIVE, Value::Sint32(i32::from(on)));
            }
        }
        records
    }

    /// `AREA_SOUNDS` of the area `resref` as the port writes it: the current area's, or the one `leave_area` kept. None for an
    /// area with no sound entries (the loaded record, if any, stays as it is).
    pub(crate) fn area_sounds_value(&self, resref: &str, current: bool) -> Option<Value> {
        let records = if current {
            self.current_sound_records()
        } else {
            self.visited_sounds.get(resref)?.clone()
        };
        if records.is_empty() {
            return None;
        }
        let first = self
            .searchable_ids()
            .iter()
            .chain(self.current_area.iter())
            .map(|id| id.0)
            .max()
            .unwrap_or(0)
            + 1;
        let rows = records
            .into_iter()
            .zip(first..)
            .map(|(mut r, id)| {
                r.set(OBJECT_ID, Value::Sint32(id as i32));
                Value::Struct(r)
            })
            .collect();
        Some(Value::List(FieldType::Struct, rows))
    }

    /// The tags and states the loaded save holds for the current area's sound objects, for the audio layer to apply to the
    /// entries the area file started (an entry a script switched is not as the file has it).
    pub fn saved_sound_states(&self) -> Vec<(String, bool)> {
        let Some(tree) = self.loaded.tree.as_ref() else {
            return Vec::new();
        };
        let Some(area) = self
            .current_area
            .and_then(|id| self.object(id))
            .map(|o| o.resref.clone())
        else {
            return Vec::new();
        };
        let Some(Value::List(_, rows)) = crate::save_session::current_area_entry(tree, &area)
            .and_then(|entry| entry.get(AREA_SOUNDS))
        else {
            return Vec::new();
        };
        let file: std::collections::HashMap<String, bool> = self
            .area_sounds
            .iter()
            .map(|r| {
                (
                    tag_of(r),
                    matches!(r.get(ACTIVE), Some(Value::Sint32(v)) if *v != 0),
                )
            })
            .collect();
        rows.iter()
            .filter_map(|row| {
                let Value::Struct(r) = row else { return None };
                let on = crate::save_session::int_of(r.get(ACTIVE)?)? != 0;
                let tag = tag_of(r);
                (file.get(&tag) != Some(&on)).then_some((tag, on))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn are_sounds() -> Vec<Record> {
        let mut w = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"ARE "),
            u32::from_be_bytes(*b"V3.2"),
        );
        let list = w.top().add_list("SoundList");
        let e = list.add_struct(0);
        e.add_exostring("Tag", "Amb_Fire");
        e.add_sint32("Active", 0);
        e.add_exostring("Sound", "global/fire_lp");
        e.add_float("XPosition", 3.0);
        e.add_float("Volume", -6.0);
        e.add_float("MaxDistanceMult", 0.5);
        e.add_sint32("FadeOut", 34);
        e.add_sint32("Priority", 61);
        let data = w.to_bytes();
        let gff = aurora::gff3::Gff3::parse(&data).expect("parse");
        sound_records(&gff.top())
    }

    /// An area file's sounds are written as the retail saves hold them (labels 16900 to 16919, the position under 4, the tag
    /// under 16222), with the state a script gave an entry and an id of its own; an area with none writes no list.
    #[test]
    fn an_areas_sound_objects_are_written_as_the_saves_hold_them() {
        let records = are_sounds();
        assert_eq!(records.len(), 1);
        let r = &records[0];
        assert_eq!(r.get(16900), Some(&Value::String("Amb_Fire".into())));
        assert_eq!(r.get(16222), Some(&Value::String("Amb_Fire".into())));
        assert_eq!(r.get(16901), Some(&Value::Sint32(0)));
        assert_eq!(r.get(16903), Some(&Value::Float32(3.0)));
        assert_eq!(r.get(4), Some(&Value::Vector3f([3.0, 0.0, 0.0])));
        assert_eq!(r.get(16910), Some(&Value::Float32(-6.0)));
        assert_eq!(r.get(16913), Some(&Value::Sint32(34)));
        assert_eq!(r.get(16918), Some(&Value::Sint32(61)));
        let rm = aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64);
        let mut world = World::new(std::sync::Arc::new(rm));
        assert!(world.area_sounds_value("a", true).is_none());
        world.area_sounds = records;
        world.sound_states.insert("amb_fire".into(), true);
        let Some(Value::List(_, rows)) = world.area_sounds_value("a", true) else {
            panic!("a list")
        };
        let Some(Value::Struct(row)) = rows.first() else {
            panic!("a record")
        };
        assert_eq!(row.get(ACTIVE), Some(&Value::Sint32(1)));
        assert!(matches!(row.get(OBJECT_ID), Some(Value::Sint32(id)) if *id > 0));
        // an area the session left writes what `leave_area` kept
        world
            .visited_sounds
            .insert("b".into(), world.current_sound_records());
        assert!(world.area_sounds_value("b", false).is_some());
        assert!(world.area_sounds_value("c", false).is_none());
    }

    #[test]
    fn an_empty_original_sound_catalog_stays_authoritative_when_resaved() {
        let rm = aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64);
        let mut world = World::new(std::sync::Arc::new(rm));
        let mut entry = Record::new();
        entry.set(1, Value::String("chantry".into()));
        entry.set(AREA_SOUNDS, Value::List(FieldType::Struct, Vec::new()));
        let mut areas = Record::new();
        areas.set(0, Value::Struct(entry));
        let mut root = Record::new();
        root.set(crate::das::label::SAVEGAME_AREALIST, Value::Generic(areas));
        world.loaded.tree = Some(root.clone());
        assert!(world.saved_area_audio("chantry").is_some());

        root.set(
            crate::save_snapshot::PORT_STATE,
            Value::Struct(Record::new()),
        );
        world.loaded.tree = Some(root.clone());
        assert!(world.saved_area_audio("chantry").is_none());

        let mut port = Record::new();
        port.set(
            PORT_RESTORED_AUDIO_AREAS,
            Value::List(FieldType::String, vec![Value::String("chantry".into())]),
        );
        root.set(crate::save_snapshot::PORT_STATE, Value::Struct(port));
        world.loaded.tree = Some(root);
        assert!(world.saved_area_audio("chantry").is_some());
    }
}
