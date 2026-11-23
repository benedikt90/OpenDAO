//! The pending delayed events of a save: the engine's queue, which the real `.das` keeps under the game
//! state (label 16005), the AI master (16636) and the queue list (16630).
//!
//! Each entry (labels from the real Slot_5, round 55): the day (16631), the time (16632), the caller
//! (16633), the recipient (16634), the event class (16635, 10 in every sampled entry), and the event itself
//! (16650): its type (16670), the creator and the target (16671, 16672), the data (16673: ints 16641,
//! floats 16642, booleans 16643, objects 16644, strings 16645, vectors 16646, orientations 16647), the script name (16674) and a resource list (16675).
//! The day and time are the engine's clock; the port writes its own game clock (see `save_snapshot`).
//! Layout beyond these is not read: the port keeps only what a delayed event needs to fire again.

use aurora::gff4::FieldType;
use aurora::gff4_write::{Record, Value};

/// SAVEGAME_GAME_STATE: the root field holding the queue.
pub const GAME_STATE: u32 = 16005;
/// The AI master, which holds the queue.
pub const AI_MASTER: u32 = 16636;
/// The queue list (a generic keyed by index).
pub const EVENT_QUEUE: u32 = 16630;
const DAY: u32 = 16631;
const TIME: u32 = 16632;
const CALLER: u32 = 16633;
const RECIPIENT: u32 = 16634;
const PRIORITY: u32 = 16635;
const EVENT: u32 = 16650;
const SCRIPT_QUEUE_ENTRY: u32 = u32::from_be_bytes(*b"ESCR");
const EVENT_TYPE: u32 = 16670;
const EVENT_CREATOR: u32 = 16671;
const EVENT_TARGET: u32 = 16672;
const EVENT_DATA: u32 = 16673;
const EVENT_SCRIPT: u32 = 16674;
const DATA_INTS: u32 = 16641;
const DATA_FLOATS: u32 = 16642;
const LEGACY_STRINGS: u32 = 16643;
const DATA_STRINGS: u32 = 16645;
const EVENT_RESOURCES: u32 = 16675;
const DATA_OBJECTS: u32 = 16644;

/// One pending event as the save holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedEvent {
    pub day: i64,
    pub time: i64,
    /// Native queue class, historically named priority. Class 10 contains a script event.
    pub priority: i64,
    /// The object that caused the event (the caller, label 16633).
    pub caller: u32,
    /// The object the event is delivered to (16634).
    pub recipient: u32,
    /// The event's type number (16670).
    pub event_type: i64,
    /// The event's creator and target inside its own record (16671, 16672).
    pub creator: u32,
    pub target: u32,
    pub ints: Vec<i32>,
    pub floats: Vec<f32>,
    pub booleans: Vec<u8>,
    pub vectors: Vec<[f32; 3]>,
    pub orientations: Vec<[f32; 4]>,
    pub resources: Vec<String>,
    pub strings: Vec<String>,
    pub objects: Vec<u32>,
    /// The script the event runs in (16674; empty for the target's own script).
    pub script: String,
}

fn int(r: &Record, label: u32) -> i64 {
    match r.get(label) {
        Some(Value::Uint32(v)) => i64::from(*v),
        Some(Value::Sint32(v)) => i64::from(*v),
        Some(Value::Uint64(v)) => *v as i64,
        Some(Value::Sint64(v)) => *v,
        _ => 0,
    }
}

fn items(r: &Record, label: u32) -> &[Value] {
    match r.get(label) {
        Some(Value::List(_, v)) => v,
        _ => &[],
    }
}

fn record(v: &Value) -> Option<&Record> {
    match v {
        Value::Struct(r) | Value::Generic(r) => Some(r),
        _ => None,
    }
}

/// The entries of the queue in `root`, in the save's order. Empty when the save has no queue (the real
/// slots 1, 3 and 4 have none).
pub fn read_queue(root: &Record) -> Vec<SavedEvent> {
    let queue = root
        .get(GAME_STATE)
        .and_then(record)
        .and_then(|g| g.get(AI_MASTER))
        .and_then(record)
        .and_then(|m| m.get(EVENT_QUEUE))
        .and_then(record);
    let Some(queue) = queue else {
        return Vec::new();
    };
    queue
        .fields()
        .iter()
        .filter_map(|(_, v)| read_entry(record(v)?))
        .collect()
}

fn read_entry(r: &Record) -> Option<SavedEvent> {
    let event = r.get(EVENT).and_then(record)?;
    let data = event.get(EVENT_DATA).and_then(record);
    let mut out = SavedEvent {
        day: int(r, DAY),
        time: int(r, TIME),
        priority: int(r, PRIORITY),
        caller: int(r, CALLER) as u32,
        recipient: int(r, RECIPIENT) as u32,
        event_type: int(event, EVENT_TYPE),
        creator: int(event, EVENT_CREATOR) as u32,
        target: int(event, EVENT_TARGET) as u32,
        ints: Vec::new(),
        floats: Vec::new(),
        booleans: Vec::new(),
        vectors: Vec::new(),
        orientations: Vec::new(),
        resources: Vec::new(),
        strings: Vec::new(),
        objects: Vec::new(),
        script: String::new(),
    };
    if let Some(Value::String(s)) = event.get(EVENT_SCRIPT) {
        out.script = s.clone();
    }
    if let Some(data) = data {
        out.ints = items(data, DATA_INTS)
            .iter()
            .filter_map(|v| match v {
                Value::Sint32(i) => Some(*i),
                Value::Uint32(i) => Some(*i as i32),
                _ => None,
            })
            .collect();
        out.floats = items(data, DATA_FLOATS)
            .iter()
            .filter_map(|v| match v {
                Value::Float32(f) => Some(*f),
                _ => None,
            })
            .collect();
        out.booleans = crate::save_effects::read_booleans(data);
        out.vectors = crate::save_effects::read_vectors(data);
        out.orientations = crate::save_effects::read_orientations(data);
        // Early Rust saves wrote their string list at the bool label.
        let string_label = if data.get(DATA_STRINGS).is_none()
            && matches!(
                data.get(LEGACY_STRINGS),
                Some(Value::List(FieldType::String, _))
            ) {
            LEGACY_STRINGS
        } else {
            DATA_STRINGS
        };
        out.strings = items(data, string_label)
            .iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect();
        out.objects = items(data, DATA_OBJECTS)
            .iter()
            .filter_map(|v| match v {
                Value::Uint32(o) => Some(*o),
                _ => None,
            })
            .collect();
    }
    out.resources = items(event, EVENT_RESOURCES)
        .iter()
        .filter_map(|v| match v {
            Value::String(s) => Some(s.clone()),
            _ => None,
        })
        .collect();
    Some(out)
}

/// The game state record `game` (the loaded one, or a new one) with its queue set to `entries`, as the save writes it
/// (the reader is `read_queue`). The queue is replaced, not merged: a loaded entry the port did not write (one it fired,
/// or dropped at the load) is not written back (Pass 467). The other fields of the game state and of the AI master are
/// kept as the save had them.
pub fn with_queue(mut game: Record, entries: &[SavedEvent]) -> Record {
    let mut queue = Record::new();
    for (i, entry) in entries.iter().enumerate() {
        queue.set(i as u32, Value::Struct(entry_record(entry)));
    }
    let mut master = match game.get(AI_MASTER) {
        Some(Value::Struct(m) | Value::Generic(m)) => m.clone(),
        _ => Record::new(),
    };
    master.set(EVENT_QUEUE, Value::Generic(queue));
    game.set(AI_MASTER, Value::Struct(master));
    game
}

fn entry_record(e: &SavedEvent) -> Record {
    let mut data = Record::new();
    data.set(
        DATA_INTS,
        Value::List(
            FieldType::Sint32,
            e.ints.iter().map(|v| Value::Sint32(*v)).collect(),
        ),
    );
    data.set(
        DATA_FLOATS,
        Value::List(
            FieldType::Float32,
            e.floats.iter().map(|v| Value::Float32(*v)).collect(),
        ),
    );
    crate::save_effects::set_other_params(
        &mut data,
        &e.booleans,
        &e.strings,
        &e.vectors,
        &e.orientations,
    );
    data.set(
        DATA_OBJECTS,
        Value::List(
            FieldType::Uint32,
            e.objects.iter().map(|v| Value::Uint32(*v)).collect(),
        ),
    );
    let mut event = Record::new();
    event.set(EVENT_TYPE, Value::Sint32(e.event_type as i32));
    event.set(EVENT_CREATOR, Value::Uint32(e.creator));
    event.set(EVENT_TARGET, Value::Uint32(e.target));
    event.set(EVENT_DATA, Value::Struct(data));
    event.set(EVENT_SCRIPT, Value::String(e.script.clone()));
    event.set(
        EVENT_RESOURCES,
        Value::List(
            FieldType::String,
            e.resources.iter().cloned().map(Value::String).collect(),
        ),
    );
    let mut r = Record::new();
    r.set_tag(SCRIPT_QUEUE_ENTRY);
    r.set(DAY, Value::Uint32(e.day as u32));
    r.set(TIME, Value::Uint32(e.time as u32));
    r.set(CALLER, Value::Uint32(e.caller));
    r.set(RECIPIENT, Value::Uint32(e.recipient));
    r.set(PRIORITY, Value::Uint32(e.priority as u32));
    r.set(EVENT, Value::Struct(event));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two entries of the real Slot_5 (round 55): event type 81 for object 27392 (a float), and type 74
    /// for 41744 (an int, an object). Needs DAO_SAVES pointing at the sample saves.
    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves"]
    fn the_real_slot5_queue_parses() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_5/savegame.das")).unwrap();
        let root = crate::das::parse(&bytes).unwrap();
        let queue = read_queue(&root);
        assert_eq!(queue.len(), 2);
        assert_eq!(
            (queue[0].day, queue[0].time, queue[0].priority),
            (450325, 6486033, 10)
        );
        assert_eq!(
            (queue[0].caller, queue[0].recipient, queue[0].event_type),
            (27392, 27392, 81)
        );
        assert_eq!(queue[0].floats, vec![3.0210009]);
        assert_eq!(queue[0].script, "");
        assert_eq!(
            (queue[1].event_type, queue[1].target, queue[1].creator),
            (74, 41744, 7166)
        );
        assert_eq!(queue[1].ints, vec![10500]);
        assert_eq!(queue[1].objects, vec![41744]);
    }

    #[test]
    fn the_queue_the_writer_makes_reads_back_the_same() {
        let entries = vec![
            SavedEvent {
                day: 1,
                time: 2_000,
                priority: 10,
                caller: 27392,
                recipient: 27392,
                event_type: 81,
                creator: 27392,
                target: 27392,
                ints: vec![-4],
                floats: vec![3.5],
                booleans: vec![0, 1],
                vectors: vec![[3.0, 4.0, 5.0]],
                orientations: vec![[0.0, 0.0, 0.707, 0.707]],
                resources: vec!["spell.ncs".into()],
                strings: vec!["a".into()],
                objects: vec![41744],
                script: "scr".into(),
            },
            SavedEvent {
                day: 0,
                time: 0,
                priority: 10,
                caller: 7,
                recipient: 8,
                event_type: 74,
                creator: 7,
                target: 8,
                ints: Vec::new(),
                floats: Vec::new(),
                booleans: Vec::new(),
                vectors: Vec::new(),
                orientations: Vec::new(),
                resources: Vec::new(),
                strings: Vec::new(),
                objects: Vec::new(),
                script: String::new(),
            },
        ];
        // Field types from the retail schema at 0xa5c6d0, shared with effect parameter blocks.
        let mut native = entry_record(&entries[0]);
        let mut event = record(native.get(EVENT).unwrap()).unwrap().clone();
        let mut data = record(event.get(EVENT_DATA).unwrap()).unwrap().clone();
        assert!(matches!(
            data.get(16643),
            Some(Value::List(FieldType::Uint8, _))
        ));
        assert!(matches!(
            data.get(16645),
            Some(Value::List(FieldType::String, _))
        ));
        // Rust saves written before this fix put strings at 16643.
        data.remove(16645);
        data.set(
            16643,
            Value::List(FieldType::String, vec![Value::String("legacy".into())]),
        );
        event.set(EVENT_DATA, Value::Struct(data));
        native.set(EVENT, Value::Struct(event));
        let legacy = read_entry(&native).unwrap();
        assert_eq!(legacy.strings, ["legacy"]);
        assert!(legacy.booleans.is_empty());
        let mut root = Record::new();
        root.set(
            GAME_STATE,
            Value::Struct(with_queue(Record::new(), &entries)),
        );
        let bytes = crate::das::write(&root).unwrap();
        let disk = crate::das::parse(&bytes).unwrap();
        let game = record(disk.get(GAME_STATE).unwrap()).unwrap();
        let master = record(game.get(AI_MASTER).unwrap()).unwrap();
        let queue = record(master.get(EVENT_QUEUE).unwrap()).unwrap();
        for (_, entry) in queue.fields() {
            let entry = record(entry).unwrap();
            assert_eq!(
                entry.tag(),
                SCRIPT_QUEUE_ENTRY,
                "the original loader dispatches on this template tag"
            );
            assert!(matches!(entry.get(PRIORITY), Some(Value::Uint32(10))));
            let event = record(entry.get(EVENT).unwrap()).unwrap();
            assert_eq!(event.tag(), u32::from_be_bytes(*b"SCE1"));
        }
        assert_eq!(read_queue(&disk), entries);
    }

    #[test]
    fn a_save_without_a_queue_reads_as_empty() {
        assert!(read_queue(&Record::new()).is_empty());
    }
}
