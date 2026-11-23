//! The story so far (16008, `SSF1`; reader `0x643f30`, writers `0x643bf0` and `0x646740`): the event list 16970 and the
//! level-up list 16975. Measured on the 21 retail saves (pass 783): every save holds the same first events, then more (54
//! in slot 2, 421 in slot 21); an event is (16971 id, 16972 game time in seconds, 16973 UTC as a Unix time, 16974
//! screenshot name, empty in all). The id is the talk-table string of a codex entry's text (`<summary>On political structure
//! of Orzammar.</summary> ...` for 310774, checked with `tools tlk`), so an event is a codex entry the party unlocked.
//! The level-ups are one snapshot per level gained (level - 1 of them), numbered from 100001.
//!
//! A level-up snapshot (measured on Slot_2, whose five hold levels 1 to 5, the hero's own lists at the last one): id 100000 +
//! the level just reached, the time and UTC, the area's name (16976, empty at the creation's), the level (16977), the money, the
//! current and total health and stamina (16979 to 16982), the XP (16983), the hero's spell, talent and skill lists (16984 to
//! 16986: the lists of its stat sheet, 16305 to 16307), the six attributes as (base, modifier) in the order Strength to
//! Constitution (16987), and the worn items as (slot, template, stack) (16990). Taken after the level rose (the second one
//! holds a total health of 105 against the first's 100 and a current of 96) and with the XP the hero then had, a little above the
//! `exptable` threshold of the level (2,151 at level 2 for 2,001). The `ItemData` list 16996 of a worn item (retail: one
//! (10000, 0) pair on armor) is written empty (GUESSED), and the creation's snapshot 100001 is not made.
//!
//! GUESSED (the exe's trigger is not traced): an event is added when a codex plot's flag is first set (`signal_flag_events`),
//! its id the flag's journal text reference, its time the world clock, its UTC the wall clock. The level-up snapshots are
//! kept as the save had them, and a level the hero gains in the port adds one (`World::add_level_up_snapshot`, pass 799).

use crate::world::World;
use aurora::gff4::FieldType;
use aurora::gff4_write::{Record, Value};

const STORY_SO_FAR: u32 = 16008;
const EVENTS: u32 = 16970;
const EVENT_ID: u32 = 16971;
const EVENT_TIME: u32 = 16972;
const EVENT_UTC: u32 = 16973;
const EVENT_SCREENSHOT: u32 = 16974;
const LEVEL_UPS: u32 = 16975;
const EQUIPMENT_ITEMS: u32 = 16219;

/// One ambient conversation under way (`AMBIENT_DIALOGS`, 16530; pass 799): the creature that holds it (16531), the one
/// speaking its line (16532), the dialog (16533, `orz550_kardol.dlg` in Slot_11, its one entry, the owner and speaker the same
/// object) and the line's talk string (16534). The play layer keeps the list current (`World::set_ambient_dialogs`) and
/// restarts the loaded entries (`World::take_saved_ambient_dialogs`). GUESSED: the roles of 16531 and 16532 (equal in the one
/// entry of the 21 saves) and that the exe restarts the line from its string.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct AmbientDialog {
    pub owner: nwscript::ObjectId,
    pub speaker: nwscript::ObjectId,
    pub resref: String,
    pub strref: u32,
}

const AMBIENT_OWNER: u32 = 16531;
const AMBIENT_SPEAKER: u32 = 16532;
const AMBIENT_RESREF: u32 = 16533;
const AMBIENT_LINE: u32 = 16534;
pub(crate) const AMBIENT_DIALOGS: u32 = 16530;

/// The story so far a game holds: the events as (id, game seconds, UTC) and the level-up snapshots as the save had them.
#[derive(Debug, Default, Clone)]
pub struct StorySoFar {
    pub(crate) events: Vec<(u32, u32, u64)>,
    pub(crate) level_ups: Vec<Value>,
}

fn story_of(root: &Record) -> Option<&Record> {
    match root.get(STORY_SO_FAR)? {
        Value::Struct(r) | Value::Generic(r) => Some(r),
        _ => None,
    }
}

impl World {
    /// Take the story so far out of a save's tree.
    pub(crate) fn restore_story_so_far(&mut self, root: &Record) {
        let Some(story) = story_of(root) else {
            return;
        };
        if let Some(Value::List(_, rows)) = story.get(EVENTS) {
            self.game.story.events = rows
                .iter()
                .filter_map(|row| {
                    let Value::Struct(r) = row else { return None };
                    let n = |l| r.get(l).and_then(crate::save_session::int_of);
                    Some((
                        n(EVENT_ID)? as u32,
                        n(EVENT_TIME)? as u32,
                        n(EVENT_UTC)? as u64,
                    ))
                })
                .collect();
        }
        if let Some(Value::List(_, rows)) = story.get(LEVEL_UPS) {
            self.game.story.level_ups = rows.clone();
        }
    }

    /// Record that the party unlocked the codex entry whose text is `strref` (once per entry).
    pub fn add_story_event(&mut self, strref: u32) {
        if strref == 0 || self.game.story.events.iter().any(|e| e.0 == strref) {
            return;
        }
        let utc = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let seconds = self.now().as_secs() as u32;
        self.game.story.events.push((strref, seconds, utc));
    }

    /// The ambient conversations the play layer runs, for the save.
    pub fn set_ambient_dialogs(&mut self, dialogs: Vec<AmbientDialog>) {
        self.game.ambient_dialogs = dialogs;
    }

    /// The ambient conversations a load restored, once (the play layer restarts them), their ids the port's.
    pub fn take_saved_ambient_dialogs(&mut self) -> Vec<AmbientDialog> {
        let mut dialogs = std::mem::take(&mut self.game.saved_ambient);
        for d in &mut dialogs {
            for id in [&mut d.owner, &mut d.speaker] {
                *id = self.saved_ids.get(&id.0).copied().unwrap_or(*id);
            }
        }
        dialogs
    }

    /// Take the pending ambient dialogs out of a save's campaign record.
    pub(crate) fn restore_ambient_dialogs(&mut self, campaign: &Record) {
        let Some(Value::List(_, rows)) = campaign.get(AMBIENT_DIALOGS) else {
            return;
        };
        let n = |r: &Record, l| r.get(l).and_then(crate::save_session::int_of);
        let dialogs: Vec<AmbientDialog> = rows
            .iter()
            .filter_map(|row| {
                let Value::Struct(r) = row else { return None };
                Some(AmbientDialog {
                    owner: nwscript::ObjectId(n(r, AMBIENT_OWNER)? as u32),
                    speaker: nwscript::ObjectId(n(r, AMBIENT_SPEAKER)? as u32),
                    resref: match r.get(AMBIENT_RESREF) {
                        // The save names the resource with its extension (`orz550_kardol.dlg`)
                        Some(Value::String(s)) => s.strip_suffix(".dlg").unwrap_or(s).to_string(),
                        _ => return None,
                    },
                    strref: n(r, AMBIENT_LINE)? as u32,
                })
            })
            .collect();
        self.game.ambient_dialogs = dialogs.clone();
        self.game.saved_ambient = dialogs;
    }

    /// The ambient dialog list as the save writes it, the objects' ids mapped as the rest of the save's are.
    pub(crate) fn ambient_dialog_list(&self, ids: &std::collections::HashMap<u32, u32>) -> Value {
        let id =
            |o: nwscript::ObjectId| Value::Sint32(ids.get(&o.0).copied().unwrap_or(o.0) as i32);
        let rows = self
            .game
            .ambient_dialogs
            .iter()
            .map(|d| {
                let mut r = Record::new();
                r.set(AMBIENT_OWNER, id(d.owner));
                r.set(AMBIENT_SPEAKER, id(d.speaker));
                r.set(AMBIENT_RESREF, Value::String(format!("{}.dlg", d.resref)));
                r.set(AMBIENT_LINE, Value::Uint32(d.strref));
                Value::Struct(r)
            })
            .collect();
        Value::List(FieldType::Struct, rows)
    }

    /// Add the snapshot of hero `id` after it reached its new level (see the module's account of the fields).
    pub(crate) fn add_level_up_snapshot(&mut self, id: nwscript::ObjectId) {
        use crate::rules::tables as t;
        let level = self.rules.base(id, t::LEVEL) as i32;
        let number = 100_000 + level;
        if self.game.story.level_ups.iter().any(|row| {
            matches!(row, Value::Struct(r) if r.get(EVENT_ID).and_then(crate::save_session::int_of) == Some(i64::from(number)))
        }) {
            return;
        }
        let utc = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut e = Record::new();
        e.set(EVENT_ID, Value::Uint32(number as u32));
        e.set(EVENT_TIME, Value::Uint32(self.now().as_secs() as u32));
        e.set(EVENT_UTC, Value::Uint64(utc));
        let area = self
            .current_area
            .and_then(|a| self.object(a))
            .map(|o| o.display_name().to_string())
            .unwrap_or_default();
        e.set(16976, Value::String(area));
        e.set(16977, Value::Sint32(level));
        e.set(16978, Value::Sint32(self.party_gold()));
        let whole = |v: f32| Value::Sint32(v.round() as i32);
        for (label, prop, current) in [
            (16979, t::HEALTH, true),
            (16980, t::HEALTH, false),
            (16981, t::MANA_STAMINA, true),
            (16982, t::MANA_STAMINA, false),
        ] {
            e.set(
                label,
                whole(if current {
                    self.rules.script_current(id, prop)
                } else {
                    self.rules.value(id, prop)
                }),
            );
        }
        e.set(16983, whole(self.rules.base(id, t::EXPERIENCE)));
        let sheet = self.character_record(id, true);
        if let Some(Value::Struct(stats)) = sheet.get(crate::das::label::SAVEGAME_CREATURE_STATS) {
            for (from, to) in [
                (crate::das::label::SAVEGAME_SPELLS, 16984),
                (crate::das::label::SAVEGAME_ABILITIES, 16985),
                (crate::das::label::SAVEGAME_SKILLS, 16986),
            ] {
                e.set(
                    to,
                    stats
                        .get(from)
                        .cloned()
                        .unwrap_or(Value::List(FieldType::Uint32, Vec::new())),
                );
            }
        }
        let attributes = [
            t::STRENGTH,
            t::DEXTERITY,
            t::WILLPOWER,
            t::MAGIC,
            t::CUNNING,
            t::CONSTITUTION,
        ]
        .into_iter()
        .map(|prop| {
            let mut a = Record::new();
            a.set(16988, whole(self.rules.base(id, prop)));
            a.set(16989, Value::Sint32(0));
            Value::Struct(a)
        })
        .collect();
        e.set(16987, Value::List(FieldType::Struct, attributes));
        let active = self
            .rules
            .creatures
            .get(&id)
            .and_then(|c| c.weapon_set)
            .unwrap_or(0) as f32;
        let mut worn = Vec::new();
        if let Some(Value::List(_, items)) = sheet.get(EQUIPMENT_ITEMS) {
            for item in items {
                let Value::Struct(i) = item else { continue };
                let Some(Value::Vector3f([slot, set, _])) = i.get(crate::das::label::POSITION)
                else {
                    continue;
                };
                if *set != active {
                    continue;
                }
                let mut w = Record::new();
                w.set(16991, Value::Sint32(*slot as i32));
                w.set(
                    16992,
                    i.get(crate::das::label::TEMPLATERESREF)
                        .cloned()
                        .unwrap_or(Value::String(String::new())),
                );
                w.set(
                    16993,
                    Value::Sint32(
                        i.get(crate::save_session::ITEM_STACK)
                            .and_then(crate::save_session::int_of)
                            .unwrap_or(1) as i32,
                    ),
                );
                w.set(16996, Value::List(FieldType::Struct, Vec::new()));
                worn.push(Value::Struct(w));
            }
        }
        e.set(16990, Value::List(FieldType::Struct, worn));
        self.game.story.level_ups.push(Value::Struct(e));
    }

    /// Put the story so far into `root`'s 16008 (the loaded record's form and other fields stay).
    pub(crate) fn write_story_so_far(&self, root: &mut Record) {
        let story = &self.game.story;
        if story.events.is_empty() && story.level_ups.is_empty() {
            return;
        }
        let generic = matches!(root.get(STORY_SO_FAR), Some(Value::Generic(_)));
        let mut record = story_of(root).cloned().unwrap_or_default();
        let events = story
            .events
            .iter()
            .map(|&(id, seconds, utc)| {
                let mut e = Record::new();
                e.set(EVENT_ID, Value::Uint32(id));
                e.set(EVENT_TIME, Value::Uint32(seconds));
                e.set(EVENT_UTC, Value::Uint64(utc));
                e.set(EVENT_SCREENSHOT, Value::String(String::new()));
                Value::Struct(e)
            })
            .collect();
        record.set(EVENTS, Value::List(FieldType::Struct, events));
        if !story.level_ups.is_empty() {
            record.set(
                LEVEL_UPS,
                Value::List(FieldType::Struct, story.level_ups.clone()),
            );
        }
        root.set(
            STORY_SO_FAR,
            if generic {
                Value::Generic(record)
            } else {
                Value::Struct(record)
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nwscript::ObjectId;

    /// A pending ambient dialog is written as the retail save holds it (the resource with its extension) and read back; the
    /// object ids go through the save's id map on the way out and the load's on the way in.
    #[test]
    fn an_ambient_dialog_round_trips_through_the_campaign_record() {
        let rm = aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64);
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_ambient_dialogs(vec![AmbientDialog {
            owner: ObjectId(5),
            speaker: ObjectId(6),
            resref: "orz550_kardol".into(),
            strref: 353_806,
        }]);
        let ids = std::collections::HashMap::from([(5, 76_838), (6, 76_839)]);
        let list = world.ambient_dialog_list(&ids);
        let Value::List(_, rows) = &list else {
            panic!("a list")
        };
        let Some(Value::Struct(row)) = rows.first() else {
            panic!("a row")
        };
        assert_eq!(
            row.get(AMBIENT_RESREF),
            Some(&Value::String("orz550_kardol.dlg".into()))
        );
        assert_eq!(row.get(AMBIENT_OWNER), Some(&Value::Sint32(76_838)));
        let mut campaign = Record::new();
        campaign.set(AMBIENT_DIALOGS, list);
        world.set_ambient_dialogs(Vec::new());
        world.saved_ids.insert(76_838, ObjectId(5));
        world.restore_ambient_dialogs(&campaign);
        let back = world.take_saved_ambient_dialogs();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].resref, "orz550_kardol");
        assert_eq!(back[0].strref, 353_806);
        assert_eq!(
            back[0].owner,
            ObjectId(5),
            "the saved id maps to the port's"
        );
        assert!(world.take_saved_ambient_dialogs().is_empty(), "once");
    }
}
