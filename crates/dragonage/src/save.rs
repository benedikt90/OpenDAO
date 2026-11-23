//! Dragon Age: Origins save games: the model, and a provisional container to read and write it.
//!
//! The real `.das` container is GFF4: see `save_das.rs` for the slot paths and the inspector.
//! What `DAOrigins.exe` establishes (Ghidra via REA):
//! - A save slot is `<Documents>\BioWare\Dragon Age\Characters\<name>\Saves\<prefix><n>` and holds
//!   `<slot>.das`, `<slot>.met` and a screenshot `<name>.jpg`. The writer (`FUN_00646280`) writes
//!   two buffers from the serializer `FUN_004dbf40` into `.das`.
//! - `FUN_004dbf40` is the GFF4 serializer also used for `Profile.dap` (which parses as GFF4
//!   `PC  `/`PSAV`/`V1.0`). Its header is `FUN_004da480`'s seven dwords.
//!
//! Not known: the `.das` type ID, how the two buffers are split, the `.met` contents and the
//! meaning of the save's top-level fields. No sample save exists on this machine, so the
//! container below is NOT the game's format. It is an origins_engine-internal layout that holds the
//! same model. It must be replaced once a real save can be decoded.
//!
//! Opaque blobs (`rules`, `effects`, `data`, `inventory`, `journal`) carry rules-layer state
//! until `rules.rs` and the journal are ready. Script suspensions use
//! [`nwscript::ScriptState::to_bytes`].

use std::collections::{BTreeMap, BTreeSet};

use aurora::error::format_err;
use aurora::{Error, Result};
use nwscript::ScriptState;

use crate::plot::PlotFlags;

/// Magic of the provisional container. This is not the game's magic.
const MAGIC: &[u8; 4] = b"XDAS";
/// Version of the provisional container. Bump on any layout change.
const VERSION: u32 = 1;

/// The header shown in the load menu.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SaveHeader {
    /// The save's name, from `<name>.jpg`.
    pub name: String,
    /// Resref of the area the save was made in.
    pub area: String,
    /// Creation time, in seconds since the Unix epoch.
    pub timestamp: u64,
    /// Time played, in seconds.
    pub playtime: u64,
    /// The screenshot, as JPEG bytes.
    pub screenshot: Option<Vec<u8>>,
}

/// A party member or other creature that is saved outside of its area.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CreatureState {
    pub tag: String,
    pub template: String,
    /// Resref of the area the creature was in.
    pub area: String,
    pub position: [f32; 3],
    pub facing: f32,
    /// Opaque rules state: stats, skills, talents and equipment.
    pub rules: Vec<u8>,
    /// Opaque list of active effects.
    pub effects: Vec<u8>,
}

/// A placed object in an area, such as a placeable, door or trigger.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjectState {
    pub tag: String,
    pub template: String,
    pub position: [f32; 3],
    pub facing: f32,
    pub active: bool,
    /// Opaque per-object state, such as health or open/locked.
    pub data: Vec<u8>,
}

/// A script call that is due later (a `DelayCommand` or similar).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PendingEvent {
    /// Due time, in the world clock's milliseconds.
    pub due: u64,
    /// Object IDs of the caller and target. These are the world's raw IDs and are remapped on
    /// restore.
    pub caller: u32,
    pub target: u32,
    /// Name of the script to run when the event is due.
    pub script: String,
    /// The suspended script, as [`ScriptState::to_bytes`] produced it.
    pub state: Vec<u8>,
}

impl PendingEvent {
    /// Store a suspended script in this event.
    pub fn set_script_state(&mut self, state: &ScriptState) -> Result<()> {
        self.state = state.to_bytes().map_err(script_err)?;
        Ok(())
    }

    /// Decode the suspended script of this event.
    pub fn script_state(&self) -> Result<ScriptState> {
        ScriptState::from_bytes(&self.state).map_err(script_err)
    }
}

fn script_err(e: nwscript::Error) -> Error {
    Error::Format(format!("script state: {e}"))
}

/// The objects and pending events of one area.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AreaState {
    pub resref: String,
    pub objects: Vec<ObjectState>,
    pub events: Vec<PendingEvent>,
}

/// A global script variable that is saved.
#[derive(Debug, Clone, PartialEq)]
pub enum GlobalValue {
    Int(i32),
    Float(f32),
    String(String),
    Vector([f32; 3]),
}

/// A whole save game.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SaveGame {
    pub header: SaveHeader,
    /// Tag of the selected player character.
    pub hero: String,
    /// The party, including the hero.
    pub party: Vec<CreatureState>,
    /// Set plot flag IDs, per plot GUID.
    pub plots: BTreeMap<String, BTreeSet<i64>>,
    /// Global script variables, by name.
    pub globals: BTreeMap<String, GlobalValue>,
    /// Saved areas, in the order they were visited.
    pub areas: Vec<AreaState>,
    /// Opaque inventory state.
    pub inventory: Vec<u8>,
    /// Opaque journal state.
    pub journal: Vec<u8>,
}

impl SaveGame {
    /// Parse a save from the provisional container.
    pub fn read(data: &[u8]) -> Result<SaveGame> {
        let mut r = Reader { data, pos: 0 };
        if r.take(MAGIC.len())? != MAGIC.as_slice() {
            return format_err("save: not a Dragon Age save container (bad magic)");
        }
        let version = r.u32()?;
        if version != VERSION {
            return format_err(format!("save: unsupported container version {version}"));
        }

        let header = SaveHeader::read_from(&mut r)?;
        let hero = r.string()?;
        let party = (0..r.count()?)
            .map(|_| CreatureState::read_from(&mut r))
            .collect::<Result<Vec<_>>>()?;

        let mut plots = BTreeMap::new();
        for _ in 0..r.count()? {
            let guid = r.string()?;
            let bits = (0..r.count()?)
                .map(|_| r.i64())
                .collect::<Result<BTreeSet<_>>>()?;
            if plots.insert(guid.clone(), bits).is_some() {
                return format_err(format!("save: plot {guid:?} is listed twice"));
            }
        }

        let mut globals = BTreeMap::new();
        for _ in 0..r.count()? {
            let name = r.string()?;
            let value = GlobalValue::read_from(&mut r)?;
            if globals.insert(name.clone(), value).is_some() {
                return format_err(format!("save: global {name:?} is listed twice"));
            }
        }

        let areas = (0..r.count()?)
            .map(|_| AreaState::read_from(&mut r))
            .collect::<Result<Vec<_>>>()?;
        let inventory = r.bytes()?.to_vec();
        let journal = r.bytes()?.to_vec();

        if !r.finished() {
            return format_err("save: trailing bytes after the container");
        }
        Ok(SaveGame {
            header,
            hero,
            party,
            plots,
            globals,
            areas,
            inventory,
            journal,
        })
    }

    /// Encode the save in the provisional container. Fails only if a list or blob is longer
    /// than `u32::MAX` elements or bytes.
    pub fn write(&self) -> Result<Vec<u8>> {
        let mut w = Writer::default();
        w.raw(MAGIC);
        w.u32(VERSION);

        self.header.write_to(&mut w)?;
        w.string(&self.hero)?;
        w.count(self.party.len())?;
        for member in &self.party {
            member.write_to(&mut w)?;
        }
        w.count(self.plots.len())?;
        for (guid, bits) in &self.plots {
            w.string(guid)?;
            w.count(bits.len())?;
            for &bit in bits {
                w.i64(bit);
            }
        }
        w.count(self.globals.len())?;
        for (name, value) in &self.globals {
            w.string(name)?;
            value.write_to(&mut w)?;
        }
        w.count(self.areas.len())?;
        for area in &self.areas {
            area.write_to(&mut w)?;
        }
        w.bytes(&self.inventory)?;
        w.bytes(&self.journal)?;
        Ok(w.out)
    }

    /// Set every saved plot flag on a plot store. Flags are only set, never cleared, so restore
    /// into a fresh [`PlotFlags`].
    pub fn restore_plots(&self, flags: &mut PlotFlags) {
        for (guid, bits) in &self.plots {
            for &bit in bits {
                flags.set(guid, bit, true);
            }
        }
    }
}

/// Something that can produce a save: the world, or a test double. The world implements this
/// later, so `world.rs` does not need to change now.
pub trait SaveSource {
    fn snapshot(&self) -> Result<SaveGame>;
}

/// Something that can take a save back: the world, or a test double.
pub trait SaveTarget {
    fn restore(&mut self, save: &SaveGame) -> Result<()>;
}

/// Encode whatever a [`SaveSource`] holds.
pub fn save_bytes(source: &impl SaveSource) -> Result<Vec<u8>> {
    source.snapshot()?.write()
}

/// Parse `data` and restore it into a [`SaveTarget`].
pub fn load_into(target: &mut impl SaveTarget, data: &[u8]) -> Result<()> {
    target.restore(&SaveGame::read(data)?)
}

impl SaveHeader {
    fn write_to(&self, w: &mut Writer) -> Result<()> {
        w.string(&self.name)?;
        w.string(&self.area)?;
        w.u64(self.timestamp);
        w.u64(self.playtime);
        match &self.screenshot {
            Some(jpg) => {
                w.u8(1);
                w.bytes(jpg)?;
            }
            None => w.u8(0),
        }
        Ok(())
    }

    fn read_from(r: &mut Reader) -> Result<SaveHeader> {
        let name = r.string()?;
        let area = r.string()?;
        let timestamp = r.u64()?;
        let playtime = r.u64()?;
        let screenshot = match r.u8()? {
            0 => None,
            1 => Some(r.bytes()?.to_vec()),
            other => return format_err(format!("save: bad screenshot flag {other}")),
        };
        Ok(SaveHeader {
            name,
            area,
            timestamp,
            playtime,
            screenshot,
        })
    }
}

impl CreatureState {
    fn write_to(&self, w: &mut Writer) -> Result<()> {
        w.string(&self.tag)?;
        w.string(&self.template)?;
        w.string(&self.area)?;
        w.vec3(self.position);
        w.f32(self.facing);
        w.bytes(&self.rules)?;
        w.bytes(&self.effects)
    }

    fn read_from(r: &mut Reader) -> Result<CreatureState> {
        Ok(CreatureState {
            tag: r.string()?,
            template: r.string()?,
            area: r.string()?,
            position: r.vec3()?,
            facing: r.f32()?,
            rules: r.bytes()?.to_vec(),
            effects: r.bytes()?.to_vec(),
        })
    }
}

impl ObjectState {
    fn write_to(&self, w: &mut Writer) -> Result<()> {
        w.string(&self.tag)?;
        w.string(&self.template)?;
        w.vec3(self.position);
        w.f32(self.facing);
        w.u8(u8::from(self.active));
        w.bytes(&self.data)
    }

    fn read_from(r: &mut Reader) -> Result<ObjectState> {
        Ok(ObjectState {
            tag: r.string()?,
            template: r.string()?,
            position: r.vec3()?,
            facing: r.f32()?,
            active: r.flag()?,
            data: r.bytes()?.to_vec(),
        })
    }
}

impl PendingEvent {
    fn write_to(&self, w: &mut Writer) -> Result<()> {
        w.u64(self.due);
        w.u32(self.caller);
        w.u32(self.target);
        w.string(&self.script)?;
        w.bytes(&self.state)
    }

    fn read_from(r: &mut Reader) -> Result<PendingEvent> {
        Ok(PendingEvent {
            due: r.u64()?,
            caller: r.u32()?,
            target: r.u32()?,
            script: r.string()?,
            state: r.bytes()?.to_vec(),
        })
    }
}

impl AreaState {
    fn write_to(&self, w: &mut Writer) -> Result<()> {
        w.string(&self.resref)?;
        w.count(self.objects.len())?;
        for object in &self.objects {
            object.write_to(w)?;
        }
        w.count(self.events.len())?;
        for event in &self.events {
            event.write_to(w)?;
        }
        Ok(())
    }

    fn read_from(r: &mut Reader) -> Result<AreaState> {
        let resref = r.string()?;
        let objects = (0..r.count()?)
            .map(|_| ObjectState::read_from(r))
            .collect::<Result<Vec<_>>>()?;
        let events = (0..r.count()?)
            .map(|_| PendingEvent::read_from(r))
            .collect::<Result<Vec<_>>>()?;
        Ok(AreaState {
            resref,
            objects,
            events,
        })
    }
}

impl GlobalValue {
    fn write_to(&self, w: &mut Writer) -> Result<()> {
        match self {
            GlobalValue::Int(v) => {
                w.u8(0);
                w.i32(*v);
            }
            GlobalValue::Float(v) => {
                w.u8(1);
                w.f32(*v);
            }
            GlobalValue::String(v) => {
                w.u8(2);
                w.string(v)?;
            }
            GlobalValue::Vector(v) => {
                w.u8(3);
                w.vec3(*v);
            }
        }
        Ok(())
    }

    fn read_from(r: &mut Reader) -> Result<GlobalValue> {
        Ok(match r.u8()? {
            0 => GlobalValue::Int(r.i32()?),
            1 => GlobalValue::Float(r.f32()?),
            2 => GlobalValue::String(r.string()?),
            3 => GlobalValue::Vector(r.vec3()?),
            other => return format_err(format!("save: bad global tag {other}")),
        })
    }
}

/// Little-endian output buffer with length-prefixed byte strings.
#[derive(Default)]
struct Writer {
    out: Vec<u8>,
}

impl Writer {
    fn raw(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    fn u8(&mut self, v: u8) {
        self.out.push(v);
    }

    fn u32(&mut self, v: u32) {
        self.raw(&v.to_le_bytes());
    }

    fn i32(&mut self, v: i32) {
        self.raw(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.raw(&v.to_le_bytes());
    }

    fn i64(&mut self, v: i64) {
        self.raw(&v.to_le_bytes());
    }

    fn f32(&mut self, v: f32) {
        self.raw(&v.to_le_bytes());
    }

    fn vec3(&mut self, v: [f32; 3]) {
        for c in v {
            self.f32(c);
        }
    }

    /// A count of elements, written as a `u32`.
    fn count(&mut self, n: usize) -> Result<()> {
        let n = u32::try_from(n).map_err(|_| Error::Unsupported("save: list too long".into()))?;
        self.u32(n);
        Ok(())
    }

    fn bytes(&mut self, b: &[u8]) -> Result<()> {
        self.count(b.len())?;
        self.raw(b);
        Ok(())
    }

    fn string(&mut self, s: &str) -> Result<()> {
        self.bytes(s.as_bytes())
    }
}

/// Bounds-checked reader over a save's bytes.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&end| end <= self.data.len());
        let Some(end) = end else {
            return format_err("save: unexpected end of file");
        };
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let bytes = self.take(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(bytes);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn flag(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => format_err(format!("save: bad flag {other}")),
        }
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.array()?))
    }

    fn vec3(&mut self) -> Result<[f32; 3]> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }

    fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }

    fn string(&mut self) -> Result<String> {
        let bytes = self.bytes()?;
        String::from_utf8(bytes.to_vec()).or_else(|_| format_err("save: string is not valid UTF-8"))
    }

    /// A count of elements. Each element takes at least one byte, so a count larger than the
    /// rest of the file is rejected before anything is allocated.
    fn count(&mut self) -> Result<usize> {
        let n = self.u32()? as usize;
        if n > self.data.len() - self.pos {
            return format_err("save: element count exceeds the file");
        }
        Ok(n)
    }

    fn finished(&self) -> bool {
        self.pos == self.data.len()
    }
}

#[cfg(test)]
mod tests {
    use nwscript::Variable;

    use super::*;

    fn sample() -> SaveGame {
        let mut event = PendingEvent {
            due: 4_500,
            caller: 2,
            target: 9,
            script: "k_delay".into(),
            state: Vec::new(),
        };
        event
            .set_script_state(&ScriptState {
                offset: 12,
                globals: vec![Variable::Int(7)],
                locals: vec![Variable::String("a".into())],
            })
            .unwrap();

        let mut plots = BTreeMap::new();
        plots.insert("{0A1B}".to_owned(), BTreeSet::from([0, 3, -1]));
        plots.insert("{FFEE}".to_owned(), BTreeSet::new());

        let mut globals = BTreeMap::new();
        globals.insert("gl_count".to_owned(), GlobalValue::Int(-5));
        globals.insert("gl_speed".to_owned(), GlobalValue::Float(1.5));
        globals.insert("gl_name".to_owned(), GlobalValue::String("Alistair".into()));
        globals.insert("gl_spot".to_owned(), GlobalValue::Vector([1.0, 2.0, 3.0]));

        SaveGame {
            header: SaveHeader {
                name: "Ostagar".into(),
                area: "tomb".into(),
                timestamp: 1_700_000_000,
                playtime: 3_600,
                screenshot: Some(vec![0xFF, 0xD8, 0xFF, 0xD9]),
            },
            hero: "PLAYER".into(),
            party: vec![CreatureState {
                tag: "PLAYER".into(),
                template: "PLAYER_TMPL".into(),
                area: "tomb".into(),
                position: [10.0, 0.5, -3.25],
                facing: 1.57,
                rules: vec![1, 2, 3],
                effects: Vec::new(),
            }],
            plots,
            globals,
            areas: vec![AreaState {
                resref: "tomb".into(),
                objects: vec![ObjectState {
                    tag: "door_1".into(),
                    template: "door_tmpl".into(),
                    position: [0.0, 0.0, 0.0],
                    facing: 0.0,
                    active: true,
                    data: vec![9],
                }],
                events: vec![event],
            }],
            inventory: vec![0xAA, 0xBB],
            journal: b"quest log".to_vec(),
        }
    }

    #[test]
    fn roundtrip_full_save() {
        let save = sample();
        let bytes = save.write().unwrap();
        assert_eq!(SaveGame::read(&bytes).unwrap(), save);
        // Writing again must give the same bytes.
        assert_eq!(SaveGame::read(&bytes).unwrap().write().unwrap(), bytes);
    }

    #[test]
    fn roundtrip_empty_save() {
        let save = SaveGame::default();
        let bytes = save.write().unwrap();
        assert_eq!(SaveGame::read(&bytes).unwrap(), save);
    }

    #[test]
    fn script_state_survives_the_save() {
        let bytes = sample().write().unwrap();
        let save = SaveGame::read(&bytes).unwrap();
        let state = save.areas[0].events[0].script_state().unwrap();
        assert_eq!(state.offset, 12);
        assert!(matches!(state.globals.as_slice(), [Variable::Int(7)]));
        assert!(matches!(state.locals.as_slice(), [Variable::String(s)] if s == "a"));
    }

    #[test]
    fn rejects_bad_magic_and_version() {
        let mut bytes = sample().write().unwrap();
        bytes[0] = b'Z';
        assert!(SaveGame::read(&bytes).is_err());

        let mut bytes = sample().write().unwrap();
        bytes[4..8].copy_from_slice(&99u32.to_le_bytes());
        assert!(SaveGame::read(&bytes).is_err());
    }

    #[test]
    fn rejects_every_truncation() {
        let bytes = sample().write().unwrap();
        for len in 0..bytes.len() {
            assert!(
                SaveGame::read(&bytes[..len]).is_err(),
                "prefix of {len} bytes read"
            );
        }
    }

    #[test]
    fn rejects_trailing_bytes() {
        let mut bytes = sample().write().unwrap();
        bytes.push(0);
        assert!(SaveGame::read(&bytes).is_err());
    }

    #[test]
    fn rejects_huge_count_without_allocating() {
        let mut w = Writer::default();
        w.raw(MAGIC);
        w.u32(VERSION);
        SaveHeader::default().write_to(&mut w).unwrap();
        w.string("").unwrap();
        w.u32(u32::MAX); // party count far larger than the file
        assert!(SaveGame::read(&w.out).is_err());
    }

    #[test]
    fn restore_sets_plot_flags() {
        let mut flags = PlotFlags::default();
        sample().restore_plots(&mut flags);
        assert!(flags.get("{0A1B}", 3));
        assert!(flags.get("{0A1B}", -1));
        assert!(!flags.get("{0A1B}", 4));
    }

    struct Fake(SaveGame);

    impl SaveSource for Fake {
        fn snapshot(&self) -> Result<SaveGame> {
            Ok(self.0.clone())
        }
    }

    impl SaveTarget for Fake {
        fn restore(&mut self, save: &SaveGame) -> Result<()> {
            self.0 = save.clone();
            Ok(())
        }
    }

    #[test]
    fn source_and_target_glue_roundtrip() {
        let bytes = save_bytes(&Fake(sample())).unwrap();
        let mut target = Fake(SaveGame::default());
        load_into(&mut target, &bytes).unwrap();
        assert_eq!(target.0, sample());
    }
}
