//! The `.das` save file: a GFF4 tree of type `SAVE`, version `V1.1`, and the `.met` beside it.
//!
//! Verified on the 21 real Dragon Age: Origins saves (`sample_saves/dao`, see gaps/saves.md):
//! `savegame.das` is `GFF V4.0 PC  SAVE V1.1`, and `savegame.das.met` is `GFF V4.0 PC  SVMT V1.1`.
//! The field labels are the numbers the real files use (the root holds labels 16000 to 16500). Each
//! one used here was checked against the saves, and where a third-party reference was wrong, the
//! real files win (gaps/saves.md, "Corrections"). The facts in [`SlotFacts`] are read from them.
//!
//! The reader and writer are `aurora::gff4_write`. A `.das` read and written this way keeps every
//! field (generics come back as records). Nothing here writes a save the game can read yet: the
//! port's own session state is not in the tree (see [`write`]).

use std::path::{Path, PathBuf};

use aurora::gff4::Gff4;
use aurora::gff4_write::{self, Record, Value};
use aurora::{Error, Result};

/// The file type of `savegame.das`, and its version, as big-endian tags.
pub const SAVE_TYPE: [u8; 4] = *b"SAVE";
pub const SAVE_VERSION: [u8; 4] = *b"V1.1";
/// The file type of `savegame.das.met`, and its version.
pub const MET_TYPE: [u8; 4] = *b"SVMT";
pub const MET_VERSION: [u8; 4] = *b"V1.1";

/// Field labels of the save, each checked against the real saves (gaps/saves.md).
pub mod label {
    pub const SAVEGAME_CAMPAIGN: u32 = 16000;
    pub const SAVEGAME_AREALIST: u32 = 16001;
    pub const SAVEGAME_PLAYERCHAR: u32 = 16002;
    pub const SAVEGAME_PARTYLIST: u32 = 16003;
    pub const SAVEGAME_VERSION: u32 = 16004;
    /// Inside `SAVEGAME_VERSION`: a flag byte (0), the build number (Sint32) and the save format version (Sint32).
    pub const SAVEGAME_VERSION_FLAGS: u32 = 16007;
    pub const SAVEGAME_VERSION_BUILD: u32 = 16770;
    pub const SAVEGAME_VERSION_FORMAT: u32 = 16771;
    pub const SAVEGAME_GAME_STATE: u32 = 16005;
    /// Inside the game state: the world timer, the clock the queue's due times are on (`SavegameWorldTimerDay` and
    /// `SavegameWorldTimerTime`, in days and in ms of the day).
    pub const SAVEGAME_WORLD_TIMER: u32 = 16700;
    pub const SAVEGAME_WORLD_TIMER_DAY: u32 = 16701;
    pub const SAVEGAME_WORLD_TIMER_TIME: u32 = 16702;
    pub const SAVEGAME_ADDINSLIST: u32 = 16006;
    pub const SAVEGAME_STORYSOFAR: u32 = 16008;
    pub const SAVEGAME_WORLDDATABASE: u32 = 16500;
    /// The campaign's journal (`SAVEGAME_JOURNAL`, under the campaign).
    pub const SAVEGAME_JOURNAL: u32 = 16504;
    pub const SAVEGAME_CAMPAIGN_RESOURCE: u32 = 16014;
    pub const SAVEGAME_PLAYERCHAR_CHAR: u32 = 16208;
    /// Inside a creature record (the hero's, `SAVEGAME_PLAYERCHAR_CHAR`): a list of bytes, the head
    /// morph of the creature as a whole `MORP` file (`GFF V4.0 PC  MORP`). Its name is not in the
    /// reference; the bytes are checked against the real saves (`save_session` tests).
    pub const SAVEGAME_HEAD_MORPH: u32 = 16950;
    /// The creature's appearance block (inside the creature record), with its gender field: 2 = female.
    pub const SAVEGAME_APPEARANCE: u32 = 16320;
    pub const SAVEGAME_APPEARANCE_GENDER: u32 = 16322;
    /// `CREATURE_RACE` of a creature record: a row of `race_base` (1 = Dwarf for the hero).
    pub const CREATURE_RACE: u32 = 16460;
    pub const SAVEGAME_PLAYER_TIME_PLAYED: u32 = 16298;
    pub const SAVEGAME_PARTYPOOLMEMBERS: u32 = 16204;
    /// The party leader's object id (0x3f96), a field of the party record. The engine's save-restore
    /// (FUN_00637d50) reads it back into the leader cell (0x636180).
    pub const SAVEGAME_PARTY_LEADER: u32 = 16278;
    pub const SAVEGAME_BACKPACK: u32 = 16210;
    pub const SAVEGAME_PLOTITEMS: u32 = 16211;
    pub const SAVEGAME_MONEY: u32 = 16212;
    pub const SAVEGAME_PLOT_MANAGER: u32 = 16400;
    pub const SAVEGAME_CREATURE_STATS: u32 = 16209;
    pub const SAVEGAME_STATLIST: u32 = 16350;
    /// The heroic accomplishment lists of the stat sheet: the creature's (kills, damage) and the party's (see `heroic`).
    pub const SAVEGAME_HEROIC_STATS: u32 = 16351;
    pub const SAVEGAME_HEROIC_PARTY_STATS: u32 = 16352;
    pub const SAVEGAME_STATPROPERTY_BASE: u32 = 16300;
    /// The modifier of a stat: the item and effect bonuses the engine holds on it (the stat object's +0x54). The maximum
    /// of a depletable is the base, the attribute bonus and this (0x79c760); a zero is not written.
    pub const SAVEGAME_STATPROPERTY_MODIFIER: u32 = 16301;
    /// The current value of a depletable stat (health 7, mana or stamina 8). The exe's stat object keeps it at +0x5c
    /// (writer 0x79ca80, reader 0x79d230, which loads it unclamped), and clamps it to the maximum (the base, the
    /// item bonus and the modifier 16301) when it is set (0x79c8d0). A zero is a dead creature.
    pub const SAVEGAME_STATPROPERTY_CURRENT: u32 = 16302;
    pub const SAVEGAME_STATPROPERTY_INDEX: u32 = 16353;
    /// The creature's ability ids, a list in its stat sheet (`SAVEGAME_CREATURE_STATS`): the hero of Slot_2 has
    /// 4020, 603, 21 (Combat Movement, a talent that needs 603) and the other learned abilities.
    pub const SAVEGAME_ABILITIES: u32 = 16306;
    /// The caster's spell list, a list of ids in the stat sheet beside the talents (`SAVEGAME_ABILITIES`). A mage keeps
    /// its spells here and has no talent list: Morrigan in Slot_12 holds 24 (HEAL 10104 and the mage core 4023 among
    /// them) in 16305 and nothing in 16306, and Wynne 21. A warrior or rogue has none here.
    pub const SAVEGAME_SPELLS: u32 = 16305;
    /// The creature's skill list (`SavegameSkillList` in the exe's labels): the abilities of AbilityType 3 (HERBALISM
    /// 100061 in Morrigan's Slot_12 record, 18,024 entries over the 21 saves, none in the other two lists).
    pub const SAVEGAME_SKILLS: u32 = 16307;
    /// The quickbar of a creature, a list in its stat sheet (`kGFF4SavegameQuickslots`): one struct per filled slot, with
    /// the ability in it (`SAVEGAME_QUICKSLOT_ABILITY`), an item's tag (`SAVEGAME_QUICKSLOT_ITEM_TAG`, a potion's template,
    /// empty for an ability) and the slot's number, 0-based (`SAVEGAME_QUICKSLOT_NUMBER`). Slot_2's hero has five
    /// abilities in slots 0, 6, 7, 8, 9 and a potion (ability 200010, tag `gen_im_qck_health_101`) in slot 13 (pass 447).
    pub const SAVEGAME_QUICKSLOTS: u32 = 16308;
    pub const SAVEGAME_QUICKSLOT_ABILITY: u32 = 16311;
    pub const SAVEGAME_QUICKSLOT_ITEM_TAG: u32 = 16312;
    pub const SAVEGAME_QUICKSLOT_NUMBER: u32 = 16331;
    /// The world map of the save (a field of the save root): the maps, each with its name, the player's area and its
    /// pins; a pin has its tag and its state (`SAVEGAME_WORLDMAP_*`, labels 16780..16798 in the real saves).
    pub const SAVEGAME_WORLDMAP: u32 = 16780;
    /// The name of the primary map (`denerim_climax` in Slot_14), the secondary one is 16782.
    pub const SAVEGAME_WORLDMAP_PRIMARY: u32 = 16781;
    pub const SAVEGAME_WORLDMAP_SECONDARY: u32 = 16782;
    pub const SAVEGAME_WORLDMAP_MAPS: u32 = 16783;
    pub const SAVEGAME_WORLDMAP_MAP_NAME: u32 = 16784;
    pub const SAVEGAME_WORLDMAP_MAP_AREA: u32 = 16785;
    pub const SAVEGAME_WORLDMAP_PINS: u32 = 16786;
    pub const SAVEGAME_WORLDMAP_PIN_TAG: u32 = 16787;
    pub const SAVEGAME_WORLDMAP_PIN_STATE: u32 = 16788;
    /// The pin's new-pin marker (`RecentlyActivated`), 0 or 1.
    pub const SAVEGAME_WORLDMAP_PIN_RECENT: u32 = 16789;
    pub const SAVEGAME_WORLDMAP_GUI_STATUS: u32 = 16790;
    pub const SAVEGAME_WORLDMAP_LAST_PIN: u32 = 16791;
    /// Set by the first transition to active (native 0x66da00).
    pub const SAVEGAME_WORLDMAP_PIN_SEEN: u32 = 16792;
    /// The previous state at the last status change.
    pub const SAVEGAME_WORLDMAP_PIN_LAST_STATE: u32 = 16793;
    /// Coordinates of an authored travel dot in the map's before/after lists (16796/16797).
    pub const SAVEGAME_WORLDMAP_POINT_X: u32 = 16794;
    pub const SAVEGAME_WORLDMAP_POINT_Y: u32 = 16795;
    pub const SAVEGAME_WORLDMAP_TRAVEL_PATH: u32 = 16796;
    pub const SAVEGAME_WORLDMAP_POINTS: u32 = 16797;
    /// The pin's name, a talk-table string.
    pub const SAVEGAME_WORLDMAP_PIN_NAME: u32 = 16798;
    pub const OBJECT_ID: u32 = 23;
    pub const TAG: u32 = 1;
    pub const SAVEGAME_OBJECT_NAME: u32 = 16255;
    pub const TEMPLATERESREF: u32 = 3;
    pub const POSITION: u32 = 4;
    pub const ORIENTATION: u32 = 5;
}

/// Parse a `.das`, checking its type and version. Fails on any other GFF4.
pub fn parse(bytes: &[u8]) -> Result<Record> {
    parse_as(bytes, SAVE_TYPE, SAVE_VERSION)
}

/// Parse a `.das.met`, checking its type and version.
pub fn parse_met(bytes: &[u8]) -> Result<Record> {
    parse_as(bytes, MET_TYPE, MET_VERSION)
}

fn parse_as(bytes: &[u8], type_id: [u8; 4], version: [u8; 4]) -> Result<Record> {
    let gff = Gff4::parse_with_type(bytes.to_vec(), u32::from_be_bytes(type_id))?;
    if gff.type_version() != u32::from_be_bytes(version) {
        return Err(Error::Unsupported(format!(
            "save: version {:?} is not {:?}",
            gff.type_version().to_be_bytes(),
            version
        )));
    }
    gff4_write::read(&gff)
}

/// What a save holds, once read into the session: the area, the hero, the party, money, items, plots
/// and the campaign's script variables (see `save_session`). The World is not touched here.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub restore: crate::save_session::Restore,
}

/// The counts and the area of a [`Session`], for checks against a save's own totals.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSummary {
    pub current_area: String,
    pub hero_level: u32,
    pub money: u32,
    /// Plot records in the store, and how many have a flag set.
    pub plot_count: usize,
    pub plots_with_bits: usize,
    /// Companions in the active party (statuses 1 and 7; the rule of `save_session`, gaps/saves.md section 21).
    pub companions: usize,
    pub script_variables: usize,
}

impl Session {
    /// The summary of the session's counts.
    pub fn summary(&self) -> SessionSummary {
        let r = &self.restore;
        SessionSummary {
            current_area: r.area.clone(),
            hero_level: r
                .hero
                .stats
                .iter()
                .find(|(stat, _)| *stat == 15)
                .map_or(0, |(_, base)| *base as u32),
            money: r.money.max(0) as u32,
            plot_count: r.plot_entries,
            plots_with_bits: r.plots.len(),
            companions: r.companions.len(),
            script_variables: r.variables.len(),
        }
    }
}

/// Parse a `.das` and read what it holds into a [`Session`].
pub fn load_into_session(bytes: &[u8]) -> Result<Session> {
    let root = parse(bytes)?;
    Ok(Session {
        restore: crate::save_session::restore_from_tree(&root)?,
    })
}

/// The struct templates of `savegame.das`: the 78 templates the game's own files declare (the header and
/// the template tables of a real save; all 21 sample saves have the same bytes there). A tree is written
/// in them, so the game finds its fields by label in the layout it wrote (a field table sorted by
/// label, which it searches by bisection; structs inline or by reference as it declares them).
fn save_schema() -> &'static gff4_write::Schema {
    static SCHEMA: std::sync::OnceLock<gff4_write::Schema> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| {
        gff4_write::Schema::parse(include_bytes!("das_schema.bin")).expect("das_schema.bin parses")
    })
}

/// The struct template of `savegame.das.met` (all 21 sample saves share it).
fn met_schema() -> &'static gff4_write::Schema {
    static SCHEMA: std::sync::OnceLock<gff4_write::Schema> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| {
        gff4_write::Schema::parse(include_bytes!("met_schema.bin")).expect("met_schema.bin parses")
    })
}

/// The build number the game writes in `SAVEGAME_VERSION` (16770): 9353 in every sample save. The game refuses
/// a save whose number is under 8183 (`FUN_00645510` in DAOrigins.exe, with the global `DAT_00c347a8` unset).
pub const SAVE_BUILD: i32 = 9353;
/// The save format version the game writes in `SAVEGAME_VERSION` (16771): 1 in every sample save. The game
/// refuses a save that has none or a negative one.
pub const SAVE_FORMAT: i32 = 1;

/// The root's `SAVEGAME_VERSION` (16004) record as the game writes it: `{16007: 0, 16770: 9353, 16771: 1}`.
pub fn savegame_version() -> Record {
    let mut version = Record::new();
    version.set(label::SAVEGAME_VERSION_FLAGS, Value::Uint8(0));
    version.set(label::SAVEGAME_VERSION_BUILD, Value::Sint32(SAVE_BUILD));
    version.set(label::SAVEGAME_VERSION_FORMAT, Value::Sint32(SAVE_FORMAT));
    version
}

/// The root with its `SAVEGAME_VERSION` (16004) set, as the game's loader requires one (`FUN_00645510`): the
/// root's own when it has one, else the game's.
fn with_version(root: &Record) -> std::borrow::Cow<'_, Record> {
    if matches!(root.get(label::SAVEGAME_VERSION), Some(Value::Struct(_))) {
        return std::borrow::Cow::Borrowed(root);
    }
    let mut root = root.clone();
    root.set(label::SAVEGAME_VERSION, Value::Struct(savegame_version()));
    std::borrow::Cow::Owned(root)
}

/// Write a `SAVE` tree as a `.das` (type `SAVE`, version `V1.1`), in the game's templates, with the
/// `SAVEGAME_VERSION` record the game's loader requires.
pub fn write(root: &Record) -> Result<Vec<u8>> {
    gff4_write::write_with_schema(&with_version(root), save_schema(), SAVE_TYPE, SAVE_VERSION)
}

/// [`write`], and the positions in the file of the bytes it leaves as padding. The game's files hold stale
/// memory there (the 4 bytes after a 3-vector), so a byte comparison with a real file skips them.
pub fn write_padded(root: &Record) -> Result<(Vec<u8>, Vec<usize>)> {
    gff4_write::write_with_schema_padding(
        &with_version(root),
        save_schema(),
        SAVE_TYPE,
        SAVE_VERSION,
    )
}

/// Write a `.das.met` tree (type `SVMT`, version `V1.1`), in the game's template.
pub fn write_met(root: &Record) -> Result<Vec<u8>> {
    gff4_write::write_with_schema(root, met_schema(), MET_TYPE, MET_VERSION)
}

/// The files of one save slot, as the game names them: `Saves/Slot_<n>/savegame.das` with its
/// `savegame.das.met` and `screen.dds`. The `Slot_<n>` folder is the one the real saves use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotFiles {
    /// The folder name, for example `Slot_7`.
    pub name: String,
    /// The slot's number, from its name.
    pub number: u32,
    /// The save's kind, the exe's folder-name switch (0x642c70): 0 `Slot_`, 1 `AutoSave_`, 2 `QuickSave_`.
    pub kind: u32,
    pub das: PathBuf,
    pub met: PathBuf,
    pub dds: PathBuf,
}

/// The save slots in `saves` (the `Saves` folder), in slot-number order. A folder counts when
/// it is named `Slot_<n>` and holds a `savegame.das`.
pub fn list_slots(saves: &Path) -> Result<Vec<SlotFiles>> {
    let mut slots = list_saves(saves)?;
    slots.retain(|s| s.kind == 0);
    Ok(slots)
}

/// The folder-name prefixes of the save kinds, by kind number (see [`SlotFiles::kind`]).
pub const SAVE_KINDS: [&str; 3] = ["Slot_", "AutoSave_", "QuickSave_"];

/// Every save in `saves`: the slots, then the auto saves and the quick saves, each in number order.
pub fn list_saves(saves: &Path) -> Result<Vec<SlotFiles>> {
    let _guard = crate::save_files::read_guard(saves)?;
    list_saves_unlocked(saves)
}

pub(crate) fn list_saves_unlocked(saves: &Path) -> Result<Vec<SlotFiles>> {
    let mut slots = Vec::new();
    for entry in std::fs::read_dir(saves)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((kind, number)) = SAVE_KINDS.iter().enumerate().find_map(|(kind, prefix)| {
            let n = name.strip_prefix(prefix)?.parse::<u32>().ok()?;
            Some((kind as u32, n))
        }) else {
            continue;
        };
        let folder = entry.path();
        let das = folder.join("savegame.das");
        if !das.is_file() {
            continue;
        }
        slots.push(SlotFiles {
            name,
            number,
            kind,
            met: folder.join("savegame.das.met"),
            dds: folder.join("screen.dds"),
            das,
        });
    }
    slots.sort_by_key(|s| (s.kind, s.number));
    Ok(slots)
}

/// The folder of the save of `kind` and `number` (see [`SAVE_KINDS`]); a kind past the table is a slot.
pub fn save_folder_name(kind: u32, number: u32) -> String {
    let prefix = SAVE_KINDS.get(kind as usize).unwrap_or(&SAVE_KINDS[0]);
    format!("{prefix}{number}")
}

/// The original scans manual slot numbers 1 through 500 (0x6d0ab3, 0x6d0f9c).
pub const MAX_MANUAL_SLOT: u32 = 500;

pub fn next_manual_slot(taken: impl Iterator<Item = u32>) -> Option<u32> {
    let mut occupied = [false; MAX_MANUAL_SLOT as usize];
    for number in taken.filter(|n| (1..=MAX_MANUAL_SLOT).contains(n)) {
        occupied[(number - 1) as usize] = true;
    }
    occupied
        .iter()
        .position(|&used| !used)
        .map(|i| i as u32 + 1)
}

/// The folder of the next autosave in `saves`: the first of `AutoSave_1` to `AutoSave_4` with no folder. The exe's
/// limit for the autosave kind is 5 (0x6d0a50, the number scan runs below 5). With all four taken the port takes the
/// oldest (by its `savegame.das`'s time), the exe's choice: its save list is sorted newest-first (the insert `0x6cf550`
/// puts a save before the first older one) and the number scan `0x6d1003` of `0x6d0a50` walks it from the end for the
/// last entry of the kind with a number of 1 or more.
pub fn auto_save_name(saves: &Path) -> String {
    let autosaves: Vec<SlotFiles> = list_saves(saves)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.kind == 1)
        .collect();
    let number = (1..5)
        .find(|n| !autosaves.iter().any(|s| s.number == *n))
        .unwrap_or_else(|| {
            autosaves
                .iter()
                .min_by_key(|s| std::fs::metadata(&s.das).and_then(|m| m.modified()).ok())
                .map_or(1, |s| s.number)
        });
    save_folder_name(1, number)
}

/// What a save holds, read from its tree. Filled by [`facts`].
#[derive(Debug, Clone, PartialEq)]
pub struct SlotFacts {
    /// `SAVEGAME_CAMPAIGN_RESOURCE`, for example `single player`.
    pub campaign: String,
    /// The hero's template (`TEMPLATERESREF` of `SAVEGAME_PLAYERCHAR_CHAR`), for example `default_player`.
    pub hero_template: String,
    /// The hero's `POSITION`, and `ORIENTATION` as a quaternion `x, y, z, w`.
    pub hero_position: [f32; 3],
    pub hero_orientation: [f32; 4],
    /// The hero's level (stat 15) and experience (stat 19), from the stat list.
    pub hero_level: u32,
    pub hero_experience: u32,
    /// `SAVEGAME_PLAYER_TIME_PLAYED`, in seconds.
    pub time_played: i64,
    /// `SAVEGAME_MONEY` of the party.
    pub money: i64,
    /// The party pool (`SAVEGAME_PARTYPOOLMEMBERS`) and the backpack (`SAVEGAME_BACKPACK`), by count.
    pub pool_members: usize,
    pub backpack_items: usize,
    /// The areas with a tag in `SAVEGAME_AREALIST` (the entries that hold a saved area).
    pub areas: usize,
}

/// Read the facts of a save tree. Fails with the path of the first missing or mistyped field.
pub fn facts(root: &Record) -> Result<SlotFacts> {
    let campaign = record(root, label::SAVEGAME_CAMPAIGN, "SAVEGAME_CAMPAIGN")?;
    let player = record(root, label::SAVEGAME_PLAYERCHAR, "SAVEGAME_PLAYERCHAR")?;
    let hero = record(player, label::SAVEGAME_PLAYERCHAR_CHAR, "PLAYERCHAR_CHAR")?;
    let party = record(root, label::SAVEGAME_PARTYLIST, "SAVEGAME_PARTYLIST")?;
    let stats = record(hero, label::SAVEGAME_CREATURE_STATS, "CREATURE_STATS")?;
    let areas = record(root, label::SAVEGAME_AREALIST, "SAVEGAME_AREALIST")?;

    let mut level = 0;
    let mut experience = 0;
    if let Some(Value::Struct(list) | Value::Generic(list)) = stats.get(label::SAVEGAME_STATLIST) {
        for (_, entry) in list.fields() {
            let Value::Struct(entry) = entry else {
                continue;
            };
            let Some(index) = int_value(entry.get(label::SAVEGAME_STATPROPERTY_INDEX)) else {
                continue;
            };
            let base = match entry.get(label::SAVEGAME_STATPROPERTY_BASE) {
                Some(Value::Float32(v)) => *v as u32,
                _ => 0,
            };
            match index {
                15 => level = base,
                19 => experience = base,
                _ => {}
            }
        }
    }

    let named_areas = areas
        .fields()
        .iter()
        .filter(|(_, v)| match v {
            Value::Struct(a) => {
                matches!(a.get(label::TAG), Some(Value::String(t)) if !t.is_empty())
            }
            _ => false,
        })
        .count();

    Ok(SlotFacts {
        campaign: text(
            campaign,
            label::SAVEGAME_CAMPAIGN_RESOURCE,
            "CAMPAIGN_RESOURCE",
        )?,
        hero_template: text(hero, label::TEMPLATERESREF, "TEMPLATERESREF")?,
        hero_position: vector3(hero, label::POSITION, "POSITION")?,
        hero_orientation: vector4(hero, label::ORIENTATION, "ORIENTATION")?,
        hero_level: level,
        hero_experience: experience,
        time_played: int(player, label::SAVEGAME_PLAYER_TIME_PLAYED, "TIME_PLAYED")?,
        money: int(party, label::SAVEGAME_MONEY, "MONEY")?,
        pool_members: list_len(party, label::SAVEGAME_PARTYPOOLMEMBERS),
        backpack_items: list_len(party, label::SAVEGAME_BACKPACK),
        areas: named_areas,
    })
}

/// A field that must be a record.
fn record<'a>(r: &'a Record, label: u32, path: &str) -> Result<&'a Record> {
    match r.get(label) {
        Some(Value::Struct(s) | Value::Generic(s)) => Ok(s),
        Some(other) => Err(Error::Format(format!(
            "save: {path} is {other:?}, not a record"
        ))),
        None => Err(Error::NotFound(format!(
            "save: {path} ({label}) is missing"
        ))),
    }
}

fn text(r: &Record, label: u32, path: &str) -> Result<String> {
    match r.get(label) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(other) => Err(Error::Format(format!(
            "save: {path} is {other:?}, not a string"
        ))),
        None => Err(Error::NotFound(format!(
            "save: {path} ({label}) is missing"
        ))),
    }
}

/// An integer field of any width, widened.
fn int_value(value: Option<&Value>) -> Option<i64> {
    Some(match value? {
        Value::Uint8(v) => i64::from(*v),
        Value::Sint8(v) => i64::from(*v),
        Value::Uint16(v) => i64::from(*v),
        Value::Sint16(v) => i64::from(*v),
        Value::Uint32(v) => i64::from(*v),
        Value::Sint32(v) => i64::from(*v),
        Value::Uint64(v) => i64::try_from(*v).ok()?,
        Value::Sint64(v) => *v,
        _ => return None,
    })
}

fn int(r: &Record, label: u32, path: &str) -> Result<i64> {
    int_value(r.get(label))
        .ok_or_else(|| Error::Format(format!("save: {path} ({label}) is not an integer")))
}

fn vector3(r: &Record, label: u32, path: &str) -> Result<[f32; 3]> {
    match r.get(label) {
        Some(Value::Vector3f(v)) => Ok(*v),
        _ => Err(Error::Format(format!(
            "save: {path} ({label}) is not a vector3"
        ))),
    }
}

/// A four-component field: a vector or a quaternion.
fn vector4(r: &Record, label: u32, path: &str) -> Result<[f32; 4]> {
    match r.get(label) {
        Some(Value::Vector4f(v) | Value::Quaternionf(v)) => Ok(*v),
        _ => Err(Error::Format(format!(
            "save: {path} ({label}) is not a quaternion"
        ))),
    }
}

fn list_len(r: &Record, label: u32) -> usize {
    match r.get(label) {
        Some(Value::List(_, items)) => items.len(),
        _ => 0,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use aurora::gff4_write::Value;

    use super::*;

    /// The quick and auto saves are listed with their kind after the slots; `list_slots` keeps the slots only, so a
    /// quick save's number 1 is not taken for slot 1.
    #[test]
    fn saves_are_listed_by_kind_and_the_slots_alone_by_list_slots() {
        let dir = std::env::temp_dir().join(format!("das_kinds_{}", std::process::id()));
        for name in ["Slot_3", "QuickSave_1", "AutoSave_2", "Other_1"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("savegame.das"), b"").unwrap();
        }
        let all: Vec<(u32, u32)> = list_saves(&dir)
            .unwrap()
            .iter()
            .map(|s| (s.kind, s.number))
            .collect();
        assert_eq!(all, vec![(0, 3), (1, 2), (2, 1)]);
        assert_eq!(list_slots(&dir).unwrap().len(), 1);
        assert_eq!(save_folder_name(2, 1), "QuickSave_1");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The autosave takes the first free number of 1 to 4, and an existing one once all four are taken.
    #[test]
    fn auto_save_takes_the_first_free_number() {
        let dir = std::env::temp_dir().join(format!("das_autosave_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(auto_save_name(&dir), "AutoSave_1");
        for name in ["AutoSave_1", "AutoSave_2"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("savegame.das"), b"").unwrap();
        }
        assert_eq!(auto_save_name(&dir), "AutoSave_3");
        for n in 3..=4 {
            let name = format!("AutoSave_{n}");
            std::fs::create_dir_all(dir.join(&name)).unwrap();
            std::fs::write(dir.join(&name).join("savegame.das"), b"").unwrap();
        }
        assert!(auto_save_name(&dir).starts_with("AutoSave_"));
        assert_ne!(auto_save_name(&dir), "AutoSave_5");
        // With all four taken the exe's save list is newest-first (0x6cf550 inserts before the first older entry) and
        // 0x6d1003 scans it from the end: the oldest autosave is the one overwritten. AutoSave_3 is made the oldest.
        let now = std::time::SystemTime::now();
        for (n, age) in [(1, 30), (2, 20), (3, 90), (4, 10)] {
            let das = std::fs::File::options()
                .write(true)
                .open(dir.join(format!("AutoSave_{n}")).join("savegame.das"))
                .unwrap();
            das.set_modified(now - std::time::Duration::from_secs(age))
                .unwrap();
        }
        assert_eq!(auto_save_name(&dir), "AutoSave_3");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_written_save_parses_back_with_its_type() {
        let mut root = Record::new();
        root.set(label::SAVEGAME_MONEY, Value::Sint32(12));
        let bytes = write(&root).unwrap();
        assert_eq!(&bytes[..4], b"GFF ");
        assert_eq!(&bytes[8..12], b"PC  ");
        assert_eq!(&bytes[12..16], b"SAVE");
        assert_eq!(&bytes[16..20], b"V1.1");
        // The tree comes back with what it had, in the game's templates (the fields it lacked are defaults)
        let again = parse(&bytes).unwrap();
        assert_eq!(
            again.get(label::SAVEGAME_MONEY),
            root.get(label::SAVEGAME_MONEY)
        );
    }

    /// What the game's loader checks of a save before it reads any of it, mirrored from DAOrigins.exe:
    /// `FUN_006454d0` (a header of "GFF ", "V4.0" and "PC  " in a file longer than 0x1c bytes) and
    /// `FUN_00645510` (the root's 16004 `SAVEGAME_VERSION` is a struct whose 16770 build is at least
    /// 0x1ff7 and whose 16771 save version is present and not negative). A save failing either shows
    /// "Unable to open file. Your file may have been corrupted." (TLK 374423).
    pub(crate) fn passes_the_games_loader_checks(bytes: &[u8]) -> std::result::Result<(), String> {
        if bytes.len() <= 0x1c
            || &bytes[..4] != b"GFF "
            || &bytes[4..8] != b"V4.0"
            || &bytes[8..12] != b"PC  "
        {
            return Err("header".into());
        }
        let root = parse(bytes).map_err(|e| e.to_string())?;
        let Some(Value::Struct(version)) = root.get(label::SAVEGAME_VERSION) else {
            return Err("no SAVEGAME_VERSION struct (16004)".into());
        };
        let build = int_value(version.get(label::SAVEGAME_VERSION_BUILD))
            .ok_or("no build number (16770)")?;
        if build < 0x1ff7 {
            return Err(format!("build {build} is under 8183"));
        }
        match int_value(version.get(label::SAVEGAME_VERSION_FORMAT)) {
            Some(v) if v >= 0 => Ok(()),
            other => Err(format!("save format version {other:?}")),
        }
    }

    #[test]
    fn a_written_save_passes_the_games_loader_checks() {
        let mut root = Record::new();
        root.set(label::SAVEGAME_MONEY, Value::Sint32(12));
        // Without a 16004 of its own the writer gives the game's
        let bytes = write(&root).unwrap();
        assert_eq!(passes_the_games_loader_checks(&bytes), Ok(()));
        // The record is what the real saves hold: {16007: 0, 16770: 9353, 16771: 1}
        let again = parse(&bytes).unwrap();
        let Some(Value::Struct(version)) = again.get(label::SAVEGAME_VERSION) else {
            panic!("no 16004");
        };
        assert_eq!(version.get(16007), Some(&Value::Uint8(0)));
        assert_eq!(version.get(16770), Some(&Value::Sint32(9353)));
        assert_eq!(version.get(16771), Some(&Value::Sint32(1)));
        // A tree with no 16004 and a file without one fail the check
        let mut bare = Record::new();
        bare.set(label::SAVEGAME_MONEY, Value::Sint32(12));
        let bare_bytes = gff4_write::write(&bare, SAVE_TYPE, SAVE_VERSION).unwrap();
        assert!(passes_the_games_loader_checks(&bare_bytes).is_err());
        // An old build is refused
        let mut old = Record::new();
        let mut version = savegame_version();
        version.set(label::SAVEGAME_VERSION_BUILD, Value::Sint32(8000));
        old.set(label::SAVEGAME_VERSION, Value::Struct(version));
        assert!(passes_the_games_loader_checks(&write(&old).unwrap()).is_err());
    }

    #[test]
    fn a_met_is_not_a_save() {
        let mut root = Record::new();
        root.set(1, Value::Uint8(1));
        let bytes = gff4_write::write(&root, MET_TYPE, MET_VERSION).unwrap();
        assert!(parse(&bytes).is_err());
        assert_eq!(parse_met(&bytes).unwrap(), root);
    }

    #[test]
    fn list_slots_finds_numbered_folders_with_a_save() {
        let dir = std::env::temp_dir().join(format!("das-slots-{}", std::process::id()));
        for name in ["Slot_10", "Slot_2", "Slot_3", "Other"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
        }
        std::fs::write(dir.join("Slot_10").join("savegame.das"), b"x").unwrap();
        std::fs::write(dir.join("Slot_2").join("savegame.das"), b"x").unwrap();
        std::fs::write(dir.join("Other").join("savegame.das"), b"x").unwrap();
        let names: Vec<String> = list_slots(&dir)
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["Slot_2", "Slot_10"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
