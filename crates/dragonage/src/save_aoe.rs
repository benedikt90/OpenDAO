//! The persistent location AOEs of a save: the area's `SAVEGAME_AREA_AOES` list (16013), one record per live zone.
//!
//! The fields are the ones the real saves hold (their 4197 records, all 21 saves; `gaps/persistent-aoe.md`, pass 465):
//! the object id (23), the position (4) and orientation (5), the persistent row (`AOEID`, 16603, the row's ID column),
//! the shape (16604: 83 = 'S' for a sphere, 82 = 'R' for a rectangle), the radius, width and length (16605 to 16607), the
//! creator (16608), the duration (16609) and its type (16610: 3 permanent, as every real record has, 2 temporary), the
//! link (16611), the application ability (16750), the flags (16751) and the stationary flag (16752). The event script
//! (16221) and the tag (16222, the row's label) are the zone's two names.
//!
//! A port save marks its live zones. Original saves identify a creature's aura by the type-5 effect
//! on its bearer, which holds the zone object in parameter 0. Native circular spell areas can continue
//! sending heartbeats even without that effect, as the two Death Syphon areas in Slot 14 do.

use aurora::gff4::FieldType;
use aurora::gff4_write::{Record, Value};

use crate::aoe::ZoneSave;

/// `SAVEGAME_AREA_AOES`: the area's AOE records (a list of records).
pub const AREA_AOES: u32 = 16013;
const OBJECT_ID: u32 = 23;
const POSITION: u32 = 4;
const ORIENTATION: u32 = 5;
const ROW: u32 = 16603;
const SHAPE: u32 = 16604;
const RADIUS: u32 = 16605;
const WIDTH: u32 = 16606;
const LENGTH: u32 = 16607;
const CREATOR: u32 = 16608;
const DURATION: u32 = 16609;
const DURATION_TYPE: u32 = 16610;
const LINKED: u32 = 16611;
const ABILITY: u32 = 16750;
const FLAGS: u32 = 16751;
const STATIONARY: u32 = 16752;
const EVENT_SCRIPT: u32 = 16221;
const TAG: u32 = 16222;
/// The port's own marker (in the port's block, 90000 to 90999): this AOE record is a zone the port made and restores.
pub const PORT_ZONE: u32 = 90040;
/// The port's own flag: the zone's first pulse has not gone out yet (a zone made in the tick the save was made in).
const PORT_FIRST_PULSE: u32 = 90041;
/// Exact remaining milliseconds in older port saves, which stored rounded seconds in the native field.
const PORT_REMAINING_MS: u32 = 90042;
/// The port's own list of the zone's occupants at the save, by their object ids (`ZoneSave::occupants`).
const PORT_OCCUPANTS: u32 = 90043;
/// The shape code of a sphere (`'S'`), which every circular row is saved as.
const SHAPE_SPHERE: u8 = 83;
/// `DURATION_TYPE` of a temporary zone and of a permanent one.
const TEMPORARY: i32 = 2;
const PERMANENT: i32 = 3;

/// Whether an AOE record is a zone the port made (its load restores it). The marker is read by its value: the writer
/// adds the port's labels to the struct's template and writes 0 in every record that lacks them, so a present field
/// alone means nothing.
pub fn is_port_zone(record: &Record) -> bool {
    int(record, PORT_ZONE) == Some(1)
}

/// The record a zone is saved as.
pub fn zone_record(zone: &ZoneSave) -> Record {
    let mut r = Record::new();
    r.set(OBJECT_ID, Value::Sint32(zone.id as i32));
    r.set(POSITION, Value::Vector3f(zone.position));
    r.set(ORIENTATION, Value::Quaternionf(zone.orientation));
    r.set(ROW, Value::Sint32(zone.row));
    // The types are the save's template's (`das_schema.bin`): the shape, the type and the link are bytes, the duration
    // an unsigned int, the radius and the sizes floats.
    r.set(SHAPE, Value::Uint8(SHAPE_SPHERE));
    r.set(RADIUS, Value::Float32(zone.radius));
    r.set(WIDTH, Value::Float32(0.0));
    r.set(LENGTH, Value::Float32(0.0));
    r.set(CREATOR, Value::Sint32(zone.creator as i32));
    let (duration, duration_type) = match zone.remaining {
        Some(seconds) => {
            let ms = (seconds.max(0.0) * 1000.0).round() as u32;
            r.set(PORT_REMAINING_MS, Value::Uint32(ms));
            (ms, TEMPORARY)
        }
        None => (0, PERMANENT),
    };
    r.set(DURATION, Value::Uint32(duration));
    r.set(DURATION_TYPE, Value::Uint8(duration_type as u8));
    r.set(LINKED, Value::Uint8(0));
    r.set(ABILITY, Value::Sint32(zone.ability));
    r.set(FLAGS, Value::Sint32(zone.flags));
    r.set(STATIONARY, Value::Uint8(u8::from(zone.stationary)));
    r.set(EVENT_SCRIPT, Value::String(zone.script.clone()));
    r.set(TAG, Value::String(zone.label.clone()));
    r.set(PORT_ZONE, Value::Sint32(1));
    if zone.first_heartbeat {
        r.set(PORT_FIRST_PULSE, Value::Sint32(1));
    }
    let occupants = zone.occupants.iter().map(|&id| Value::Uint32(id)).collect();
    r.set(PORT_OCCUPANTS, Value::List(FieldType::Uint32, occupants));
    r
}

/// The records of an AOE list (`AREA_AOES`), as the list holds them.
pub fn records(list: &Value) -> Vec<&Record> {
    match list {
        Value::List(_, items) => items
            .iter()
            .filter_map(|v| match v {
                Value::Struct(r) | Value::Generic(r) => Some(r),
                _ => None,
            })
            .collect(),
        Value::Struct(table) | Value::Generic(table) => table
            .fields()
            .iter()
            .filter_map(|(_, v)| match v {
                Value::Struct(r) | Value::Generic(r) => Some(r),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Restore identified native auras and circular spell areas, including pulses with no surviving bearer effect.
pub(crate) fn zones_of_area(
    area: &Record,
    bearers: &std::collections::HashMap<u32, u32>,
) -> Vec<ZoneSave> {
    area.get(AREA_AOES)
        .map(records)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| {
            let id = int(r, OBJECT_ID)? as u32;
            let bearer = bearers.get(&id).copied();
            let attached = bearer.is_some() && int(r, STATIONARY) != Some(1);
            let spell_circle = int(r, ABILITY).is_some_and(|ability| ability > 0)
                && int(r, SHAPE) == Some(i64::from(SHAPE_SPHERE))
                && int(r, LINKED) == Some(0);
            if !is_port_zone(r) && !attached && !spell_circle {
                return None;
            }
            let mut zone = read_zone(r)?;
            zone.bearer = bearer;
            Some(zone)
        })
        .collect()
}

fn int(r: &Record, label: u32) -> Option<i64> {
    match r.get(label)? {
        Value::Uint8(v) => Some(i64::from(*v)),
        Value::Sint8(v) => Some(i64::from(*v)),
        Value::Uint16(v) => Some(i64::from(*v)),
        Value::Sint16(v) => Some(i64::from(*v)),
        Value::Uint32(v) => Some(i64::from(*v)),
        Value::Sint32(v) => Some(i64::from(*v)),
        Value::Uint64(v) => i64::try_from(*v).ok(),
        Value::Sint64(v) => Some(*v),
        _ => None,
    }
}

fn float(r: &Record, label: u32) -> Option<f32> {
    match r.get(label)? {
        Value::Float32(v) => Some(*v),
        Value::Float64(v) => Some(*v as f32),
        _ => None,
    }
}

fn read_zone(r: &Record) -> Option<ZoneSave> {
    let position = match r.get(POSITION)? {
        Value::Vector3f(v) => *v,
        _ => return None,
    };
    let orientation = match r.get(ORIENTATION) {
        Some(Value::Quaternionf(v)) => *v,
        _ => [0.0, 0.0, 0.0, 1.0],
    };
    let temporary = int(r, DURATION_TYPE)? == i64::from(TEMPORARY);
    let remaining = match int(r, PORT_REMAINING_MS).filter(|_| is_port_zone(r)) {
        Some(ms) => ms as f32 / 1000.0,
        None => int(r, DURATION).unwrap_or(0) as f32 / 1000.0,
    };
    let text = |label: u32| match r.get(label) {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    Some(ZoneSave {
        bearer: None,
        stationary: int(r, STATIONARY) == Some(1),
        reconstruct_members: !is_port_zone(r),
        id: u32::try_from(int(r, OBJECT_ID)?).ok()?,
        position,
        orientation,
        row: i32::try_from(int(r, ROW)?).ok()?,
        label: text(TAG),
        script: text(EVENT_SCRIPT),
        radius: float(r, RADIUS)?,
        creator: u32::try_from(int(r, CREATOR).unwrap_or(-1)).unwrap_or(u32::MAX),
        ability: i32::try_from(int(r, ABILITY).unwrap_or(0)).ok()?,
        flags: i32::try_from(int(r, FLAGS).unwrap_or(0)).ok()?,
        remaining: temporary.then_some(remaining),
        first_heartbeat: int(r, PORT_FIRST_PULSE) == Some(1),
        occupants: match r.get(PORT_OCCUPANTS) {
            Some(Value::List(_, items)) => items
                .iter()
                .filter_map(|v| match v {
                    Value::Uint32(id) => Some(*id),
                    Value::Sint32(id) => u32::try_from(*id).ok(),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(remaining: Option<f32>, first_heartbeat: bool) -> ZoneSave {
        ZoneSave {
            id: 16_778_223,
            bearer: None,
            stationary: true,
            reconstruct_members: false,
            position: [133.635, 672.576, 0.455],
            orientation: [0.0, 0.0, -0.396, 0.918],
            row: 224,
            label: "AOE_INFERNO".into(),
            script: "spell_aoe_duration".into(),
            radius: 10.0,
            creator: 7166,
            ability: 10002,
            flags: 0,
            remaining,
            first_heartbeat,
            occupants: vec![7, 16_778_100],
        }
    }

    /// A zone is saved as the real records' fields and read back as the same zone.
    #[test]
    fn a_zone_record_reads_back_as_the_same_zone() {
        for z in [zone(Some(12.5), false), zone(None, true)] {
            let mut area = Record::new();
            area.set(
                AREA_AOES,
                Value::List(FieldType::Struct, vec![Value::Struct(zone_record(&z))]),
            );
            assert_eq!(zones_of_area(&area, &Default::default()), vec![z]);
        }
    }

    /// The fields are the real saves': the sphere's shape code, the permanent duration type for a permanent zone, and
    /// the two names (event script 16221, tag 16222).
    #[test]
    fn a_zone_uses_the_real_saves_fields() {
        let r = zone_record(&zone(None, false));
        assert_eq!(int(&r, SHAPE), Some(83));
        assert_eq!(int(&r, DURATION_TYPE), Some(3));
        assert_eq!(int(&r, DURATION), Some(0));
        assert_eq!(
            r.get(EVENT_SCRIPT),
            Some(&Value::String("spell_aoe_duration".into()))
        );
        assert_eq!(r.get(TAG), Some(&Value::String("AOE_INFERNO".into())));
        assert_eq!(int(&r, FLAGS), Some(0));
        assert!(r.get(PORT_FIRST_PULSE).is_none());
    }

    /// An area's own AOE records (no port marker) are not the port's zones.
    #[test]
    fn an_area_record_is_not_a_port_zone() {
        let mut own = zone_record(&zone(None, false));
        own.remove(PORT_ZONE);
        own.set(ABILITY, Value::Sint32(0));
        let mut area = Record::new();
        area.set(
            AREA_AOES,
            Value::List(FieldType::Struct, vec![Value::Struct(own)]),
        );
        assert!(zones_of_area(&area, &Default::default()).is_empty());
    }

    /// The writer fills the port's labels with 0 in the records that are not zones (they share the struct's template):
    /// a 0 marker is not a zone either.
    #[test]
    fn a_zero_marker_is_not_a_port_zone() {
        let mut own = zone_record(&zone(None, false));
        own.set(PORT_ZONE, Value::Sint32(0));
        own.set(ABILITY, Value::Sint32(0));
        let mut area = Record::new();
        area.set(
            AREA_AOES,
            Value::List(FieldType::Struct, vec![Value::Struct(own)]),
        );
        assert!(zones_of_area(&area, &Default::default()).is_empty());
    }
}
