//! Waypoint instance record (WPT fields in an ARE `WaypointList`).
//!
//! Port of `src/engines/dragonage/waypoint.cpp`, without the map-note icon lookup, which needs
//! the waypoint worksheet GDA.

use aurora::gff3::Struct;
use aurora::gff4_write::{Record, Value};
use aurora::locstring::LocString;
use aurora::Result;

use crate::object;

#[derive(Debug, Clone, PartialEq)]
pub struct Waypoint {
    pub tag: String,
    /// `Group`, -1 if absent.
    pub group: i64,
    pub has_map_note: bool,
    pub map_note_enabled: bool,
    pub map_note: LocString,
    /// `MapNoteType`, -1 if absent.
    pub map_note_type: i64,
    pub position: [f32; 3],
    /// Quaternion `[x, y, z, w]`.
    pub orientation: [f32; 4],
    pub script: Option<String>,
}

impl Waypoint {
    /// Read one element of an ARE `WaypointList`.
    pub fn from_gff3(gff: &Struct<'_>) -> Result<Waypoint> {
        Ok(Waypoint {
            tag: gff.get_string("Tag")?.unwrap_or_default(),
            group: gff.get_sint("Group")?.unwrap_or(-1),
            has_map_note: gff.get_bool("HasMapNote")?.unwrap_or(false),
            map_note_enabled: gff.get_bool("MapNoteEnabled")?.unwrap_or(false),
            map_note: object::locstring(gff, "MapNote"),
            map_note_type: gff.get_sint("MapNoteType")?.unwrap_or(-1),
            position: object::position(gff)?,
            orientation: object::orientation(gff)?,
            script: object::script(gff)?,
        })
    }
}

/// What an area file says of a waypoint's map note, kept per waypoint object for the save's waypoint record (`WPT1`:
/// 16710 has a note, 16711 enabled, 16713 type, 16714 the text reference).
#[derive(Debug, Clone, PartialEq)]
pub struct WaypointNote {
    pub has: bool,
    pub enabled: bool,
    pub kind: i64,
    pub text_ref: u32,
}

impl WaypointNote {
    /// The original's WPT1 entry for an area's named waypoint.
    pub(crate) fn save_record(
        &self,
        id: u32,
        tag: &str,
        position: [f32; 3],
        orientation: [f32; 4],
        enabled: bool,
    ) -> Record {
        use crate::save_session as S;
        let mut record = Record::new();
        record.set_tag(u32::from_be_bytes(*b"WPT1"));
        record.set(crate::das::label::POSITION, Value::Vector3f(position));
        record.set(
            crate::das::label::ORIENTATION,
            Value::Quaternionf(orientation),
        );
        record.set(S::OBJECT_ID, Value::Sint32(id as i32));
        record.set(S::OBJECT_ACTIVE, Value::Uint8(1));
        record.set(S::PLACEABLE_TAG, Value::String(tag.into()));
        record.set(S::WAYPOINT_HAS_NOTE, Value::Uint8(u8::from(self.has)));
        record.set(S::WAYPOINT_NOTE_ENABLED, Value::Uint8(u8::from(enabled)));
        record.set(S::WAYPOINT_16712, Value::String(String::new()));
        // The original uses note type 0 and no text when the waypoint has no note.
        let (kind, text) = if self.has {
            (self.kind.max(0) as u32, self.text_ref)
        } else {
            (0, u32::MAX)
        };
        record.set(S::WAYPOINT_NOTE_TYPE, Value::Uint32(kind));
        record.set(S::WAYPOINT_NOTE_TEXT, Value::TlkString(text, String::new()));
        record
    }
}

impl Waypoint {
    pub fn note(&self) -> WaypointNote {
        WaypointNote {
            has: self.has_map_note,
            enabled: self.map_note_enabled,
            kind: self.map_note_type,
            text_ref: self.map_note.str_ref,
        }
    }
}

impl crate::world::World {
    /// Put a save's waypoint notes back: a waypoint whose saved enabled flag differs from its area file's gets the pin state
    /// the save holds (what `SetMapPinState` set), so the map shows the note the story turned on and not the one it turned
    /// off. A waypoint that agrees with its file is left untouched (`GetMapPinState` still answers as before).
    pub fn restore_waypoint_notes(&mut self, notes: &[(String, bool)]) {
        for (tag, enabled) in notes {
            for id in self.objects_with_tag(tag).to_vec() {
                if self
                    .waypoint_notes
                    .get(&id)
                    .is_some_and(|n| n.has && n.enabled != *enabled)
                {
                    self.set_map_pin_state(id, i32::from(*enabled));
                }
            }
        }
    }

    /// The waypoints of the current area as the save's waypoint records (`AREA_WAYPOINTS`): the position and the note, enabled
    /// as the area file says unless a script set the pin.
    pub fn waypoint_records(&self) -> Vec<Record> {
        let mut ids: Vec<_> = self
            .area_instances()
            .into_iter()
            .filter(|id| self.waypoint_notes.contains_key(id))
            .collect();
        ids.sort_by_key(|id| id.0);
        ids.into_iter()
            .filter_map(|id| {
                let object = self.object(id)?;
                let note = self.waypoint_notes.get(&id)?;
                let enabled = self
                    .map_pin_state(id)
                    .map_or(note.enabled, |state| state != 0);
                Some(note.save_record(
                    id.0,
                    &object.tag,
                    object.position,
                    object.orientation,
                    enabled,
                ))
            })
            .collect()
    }
}
