//! The save and load screen's data (`saveload.gfx`), from the saves folder.
//!
//! The movie reads its list as flat values: `SaveLoad.SaveFileList.<i>` exists for each save, and
//! `<name>.<i>.Name`, `.Slot`, `.Area`, `.TimePlayed`, `.LastPlayed`, `.Story`, `.ClassID` and
//! `.Screenshot` hold its fields (the `SaveFile` element, read from the movie's bytecode). The mode
//! is `SaveLoad.Mode`: 1 saves, 2 loads (the movie's `SAVE_MODE` and `LOAD_MODE` constants).
//!
//! The area is the `.met`'s display name (16800), the time is its played seconds (16801) and the
//! level is 16802. The class icon is the `.met`'s 16803 (`ClassID`; 1 when the save has none): *guessed* to be the
//! hero's class, as `save_snapshot::met_record` writes it. The screenshot is the slot's `screen.dds`, as a bare path (the movie adds `FILE:`).

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use aurora::gff4_write::Value;
use flash::avm::HostValue;

use crate::das;

/// `SaveLoad.Mode` for saving, and for loading (the movie's constants).
pub const SAVE_MODE: f64 = 1.0;
pub const LOAD_MODE: f64 = 2.0;

/// The list name of the saves.
pub const LIST: &str = "SaveLoad.SaveFileList";

/// The talk table string of the save list's New Save row ("New Save", the install's entry 336242).
pub const NEW_SAVE_TALK: u32 = 336242;

/// The heroes list (see [`hero_values`]).
pub const HERO_LIST: &str = "SaveLoad.HeroList";

/// One save as the screen shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotView {
    /// The slot number (`Slot_<n>`).
    pub number: u32,
    /// The save's kind (see [`das::SAVE_KINDS`]): what the movie passes back as the save type.
    pub kind: u32,
    /// The name the list shows: the hero's name, else the slot.
    pub name: String,
    /// The area's display name, from the `.met`.
    pub area: String,
    /// Time played, as `H:MM:SS`.
    pub time_played: String,
    /// When the slot was written, as `YYYY-MM-DD HH:MM` (UTC).
    pub last_played: String,
    /// The slot's `screen.dds`, when it exists.
    pub screenshot: Option<PathBuf>,
    pub level: u32,
    /// The hero's class as the `.met` holds it (16803, the list's `.ClassID`: the class icon); 1 when it has none.
    pub class: u32,
    /// The story line of the `.met` (16511): the followed quest's step; empty when the save has none.
    pub story: String,
}

/// The port's own data root, laid out like the original's documents folder (`Dragon Age/Characters/<hero>/Saves/`):
/// macOS `~/Library/Application Support/origins_engine/Dragon Age`, Windows `%APPDATA%\origins_engine\Dragon Age`, elsewhere
/// `$XDG_DATA_HOME` (else `~/.local/share`) `/origins_engine/Dragon Age`. The sample saves in the cache are never under it.
pub fn data_root() -> PathBuf {
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let base = if cfg!(target_os = "macos") {
        home().join("Library/Application Support")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map_or_else(home, PathBuf::from)
    } else {
        std::env::var_os("XDG_DATA_HOME").map_or_else(|| home().join(".local/share"), PathBuf::from)
    };
    base.join("origins_engine").join("Dragon Age")
}

/// The hero whose `Saves` folder the game uses: set when a game starts or loads (see [`set_current_hero`]).
static CURRENT_HERO: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// A hero's name as a folder name: path separators and the characters a file name cannot hold become `_`.
pub fn hero_folder_name(name: &str) -> String {
    let clean: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if clean.is_empty() || clean.starts_with('.') {
        "Hero".to_string()
    } else {
        clean
    }
}

/// Make `name` the hero the saves folder follows (a new game's hero, or the hero of a loaded save).
pub fn set_current_hero(name: &str) {
    *CURRENT_HERO.lock().unwrap() = hero_folder_name(name);
}

/// The `Saves` folder of the hero `name` under `root`: `Characters/<hero>/Saves`, the original's layout.
pub fn hero_saves(root: &Path, name: &str) -> PathBuf {
    root.join("Characters")
        .join(hero_folder_name(name))
        .join("Saves")
}

/// The hero folder under `root` whose `Saves` was written last (the hero a start menu offers), if any.
fn latest_hero(root: &Path) -> Option<String> {
    std::fs::read_dir(root.join("Characters"))
        .ok()?
        .flatten()
        .filter_map(|e| {
            let saves = e.path().join("Saves");
            let time = std::fs::metadata(&saves).and_then(|m| m.modified()).ok()?;
            Some((time, e.file_name().to_string_lossy().into_owned()))
        })
        .max()
        .map(|(_, name)| name)
}

/// The saves folder under `root` for `hero` (the current hero; else the hero saved last; else `Hero`).
fn default_saves(root: &Path, hero: &str) -> PathBuf {
    let name = if hero.is_empty() {
        latest_hero(root).unwrap_or_else(|| "Hero".to_string())
    } else {
        hero.to_string()
    };
    hero_saves(root, &name)
}

/// The saves folder the game writes and the screens list: `DAO_SAVES` when set, else the current hero's
/// `Characters/<hero>/Saves` under [`data_root`] (never the sample saves in the cache, which are read only).
pub fn saves_folder() -> PathBuf {
    std::env::var_os("DAO_SAVES").map_or_else(
        || default_saves(&data_root(), &CURRENT_HERO.lock().unwrap()),
        PathBuf::from,
    )
}

/// Write the created character as a hero file (the creation's review page, Save: `GUICharGen.CharGenSaveInfo`): into
/// `Heroes/<name>.hero` beside the saves folder (the original keeps heroes under `Characters`; its file format and place are
/// unread: GUESSED). The path written. A name with a path separator is refused.
pub fn save_hero_file(saves: &Path, choices: &crate::chargen::Choices) -> std::io::Result<PathBuf> {
    let name = choices.name.trim();
    if name.is_empty() || name.contains(['/', '\\', '.']) {
        return Err(std::io::Error::other("the hero has no usable name"));
    }
    let folder = saves.parent().unwrap_or(saves).join("Heroes");
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(format!("{name}.hero"));
    std::fs::write(&path, choices.to_hero_file())?;
    Ok(path)
}

/// The heroes saved by [`save_hero_file`], by name, with their choices.
pub fn read_hero_files(saves: &Path) -> Vec<crate::chargen::Choices> {
    let folder = saves.parent().unwrap_or(saves).join("Heroes");
    let mut heroes: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "hero"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|text| crate::chargen::Choices::from_hero_file(&text))
        .collect();
    heroes.sort_by(|a, b| a.name.cmp(&b.name));
    heroes
}

/// The saves the Awakening import scene lists: the slots of the saves folder, and (when `DAO_SAVES` does not name one) of
/// every hero's `Saves` folder under the data root, each with its `savegame.das` (GUESSED: the original lists the Origins
/// saves of its documents folder; which of them count as a finished game is not read, so any slot is offered and a
/// non-Origins one is refused when it is picked).
pub fn import_saves() -> Vec<(PathBuf, SlotView)> {
    let mut folders = vec![saves_folder()];
    if std::env::var_os("DAO_SAVES").is_none() {
        let heroes = std::fs::read_dir(data_root().join("Characters"));
        let mut more: Vec<PathBuf> = heroes
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().join("Saves"))
            .filter(|p| p.is_dir() && !folders.contains(p))
            .collect();
        more.sort();
        folders.extend(more);
    }
    let mut out = Vec::new();
    for folder in folders {
        let files = das::list_slots(&folder).unwrap_or_default();
        for view in slot_views(&folder) {
            if let Some(f) = files
                .iter()
                .find(|f| f.number == view.number && f.kind == view.kind)
            {
                out.push((f.das.clone(), view));
            }
        }
    }
    out
}

/// The slots of `saves`, read from their `.met` files. A slot whose `.met` does not parse is listed
/// with the slot's number and no details.
pub fn slot_views(saves: &Path) -> Vec<SlotView> {
    let Ok(_guard) = crate::save_files::read_guard(saves) else {
        return Vec::new();
    };
    let Ok(slots) = das::list_saves_unlocked(saves) else {
        return Vec::new();
    };
    slots
        .into_iter()
        .map(|slot| {
            let met = std::fs::read(&slot.met)
                .ok()
                .and_then(|b| das::parse_met(&b).ok());
            let text = |label: u32| match met.as_ref().and_then(|m| m.get(label)) {
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            let int = |label: u32| match met.as_ref().and_then(|m| m.get(label)) {
                Some(Value::Sint32(v)) => i64::from(*v),
                Some(Value::Uint32(v)) => i64::from(*v),
                _ => 0,
            };
            let seconds = int(16801);
            let modified = std::fs::metadata(&slot.das)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            let hero = text(16807);
            SlotView {
                number: slot.number,
                kind: slot.kind,
                name: if hero.is_empty() {
                    slot.name.replace('_', " ")
                } else {
                    hero
                },
                area: text(16800),
                time_played: format_duration(seconds),
                last_played: format_utc(modified),
                screenshot: slot.dds.is_file().then_some(slot.dds),
                level: int(16802).max(0) as u32,
                story: text(16511),
                class: u32::try_from(int(16803))
                    .ok()
                    .filter(|&c| c > 0)
                    .unwrap_or(1),
            }
        })
        .collect()
}

/// Whether the save list is for saving (`SAVE_MODE`), which lists a "New Save" row first.
fn is_saving(mode: f64) -> bool {
    mode == SAVE_MODE
}

/// The number of list members `values` sets for `mode` and `slots`: the saves, and in save mode the New Save row.
pub fn member_count(mode: f64, slots: &[SlotView]) -> usize {
    slots.len() + usize::from(is_saving(mode))
}

/// The list values for `mode` and `slots`, in the order to set them. In save mode the list starts with the New
/// Save row (`new_save` is its text, the talk table's "New Save"): a member with `Slot` -1, which the movie shows
/// as its own row and whose press asks for a name and saves into the first free slot (`SaveLoadGameId` with a
/// slot below 0). The movie enables that row while `SaveLoad.OpenSlot` names a free slot.
pub fn values(
    mode: f64,
    slots: &[SlotView],
    new_save: &str,
    area: &str,
) -> Vec<(String, HostValue)> {
    let saving = is_saving(mode);
    let mut values = vec![
        ("SaveLoad.Mode".to_string(), HostValue::Number(mode)),
        // 0x6d1180 resets the tokens, then publishes the active hero's next manual slot
        // before checking save/load mode. The movie adds its New Save row only in save mode.
        (
            "SaveLoad.OpenSlot".to_string(),
            HostValue::Number(if saving || !slots.is_empty() || !area.is_empty() {
                let manual = slots
                    .iter()
                    .filter(|slot| slot.kind == 0)
                    .map(|slot| slot.number);
                f64::from(das::next_manual_slot(manual).unwrap_or(0))
            } else {
                -1.0
            }),
        ),
        // The list's own token is what the movie observes (`AddTokenObserverWithID(id, "SaveLoad.SaveFileList")`
        // in the root movie and in the list's SetListAttribute). An observer is told only of a value that is
        // set and has changed, so the token carries the members and changes with them, as the inventory's does.
        (
            LIST.to_string(),
            HostValue::String(members_token(mode, slots).into()),
        ),
    ];
    // The hero the "Switch Character" button names: the first save's hero (a guess; the port has no current hero
    // outside a game, and the movie reads it while it starts).
    let current = slots.first().map_or("", |slot| slot.name.as_str());
    values.push(("Area.Name".to_string(), HostValue::String(area.into())));
    values.push((
        "SaveLoad.CurrentHero".to_string(),
        HostValue::String(current.into()),
    ));
    let text = |s: &str| HostValue::String(s.into());
    let mut index = 0;
    if saving {
        let member = format!("{LIST}.{index}");
        values.push((member.clone(), HostValue::Number(index as f64)));
        values.push((format!("{member}.Name"), text(new_save)));
        values.push((format!("{member}.Slot"), HostValue::Number(-1.0)));
        values.push((format!("{member}.Area"), text("")));
        values.push((format!("{member}.TimePlayed"), text("")));
        values.push((format!("{member}.LastPlayed"), text("")));
        values.push((format!("{member}.Story"), text("")));
        values.push((format!("{member}.ClassID"), HostValue::Number(1.0)));
        values.push((format!("{member}.Screenshot"), text("")));
        values.push((format!("{member}.SaveType"), HostValue::Number(0.0)));
        index += 1;
    }
    for slot in slots {
        let member = format!("{LIST}.{index}");
        values.push((member.clone(), HostValue::Number(index as f64)));
        values.push((format!("{member}.Name"), text(&slot.name)));
        values.push((
            format!("{member}.Slot"),
            HostValue::Number(f64::from(slot.number)),
        ));
        values.push((format!("{member}.Area"), text(&slot.area)));
        values.push((format!("{member}.TimePlayed"), text(&slot.time_played)));
        values.push((format!("{member}.LastPlayed"), text(&slot.last_played)));
        values.push((format!("{member}.Story"), text(&slot.story)));
        values.push((
            format!("{member}.ClassID"),
            HostValue::Number(f64::from(slot.class)),
        ));
        // The movie adds the `FILE:` prefix itself (`LoadImageFixedSize("FILE:" + sScreenshot)`)
        let shot = slot
            .screenshot
            .as_ref()
            .map_or(String::new(), |p| p.display().to_string());
        values.push((format!("{member}.Screenshot"), text(&shot)));
        // The save type the movie passes to LoadGame and SaveGame (`SaveLoadGameId(slot, type)`): the save's kind,
        // the exe's folder-name number (0x642c70: 0 slot, 1 auto, 2 quick).
        values.push((
            format!("{member}.SaveType"),
            HostValue::Number(f64::from(slot.kind)),
        ));
        index += 1;
    }
    values.extend(hero_values(slots));
    values
}

/// The heroes the save screen's hero list holds (`SaveLoad.HeroList`, the "Switch Character" choice). A hero is a
/// character folder with saves, so the port has one hero (the sample's `Hero` folder) when there are saves and none
/// when there are not. The start menu's Load Game button is enabled while this list has a member (its
/// `UpdateLoadButtons` disables the button for zero), which is what makes the button follow the saves.
pub fn hero_values(slots: &[SlotView]) -> Vec<(String, HostValue)> {
    let token = HostValue::String(
        if slots.is_empty() {
            String::new()
        } else {
            members_token(LOAD_MODE, slots)
        }
        .into(),
    );
    let mut values = vec![(HERO_LIST.to_string(), token)];
    if let Some(first) = slots.first() {
        let member = format!("{HERO_LIST}.0");
        let text = |s: &str| HostValue::String(s.into());
        values.push((member.clone(), HostValue::Number(0.0)));
        values.push((format!("{member}.Name"), text(&first.name)));
        values.push((
            format!("{member}.Level"),
            HostValue::Number(f64::from(first.level)),
        ));
        values.push((
            format!("{member}.ClassID"),
            HostValue::Number(f64::from(first.class)),
        ));
        values.push((format!("{member}.LastLocation"), text(&first.area)));
        values.push((format!("{member}.TimePlayed"), text(&first.time_played)));
        values.push((format!("{member}.LastPlayed"), text(&first.last_played)));
    }
    values
}

/// The value of the list's token: each slot's number and write time, so it changes with the members. In save
/// mode the New Save row is a member too, so the mode is part of the token.
fn members_token(mode: f64, slots: &[SlotView]) -> String {
    let members = slots
        .iter()
        .map(|slot| format!("{}:{}@{}", slot.kind, slot.number, slot.last_played))
        .collect::<Vec<_>>()
        .join(",");
    if is_saving(mode) {
        format!("new,{members}")
    } else {
        members
    }
}

/// Delete the save in slot `number` of `saves`: the whole `Slot_<number>` folder. Only a folder that holds a
/// `savegame.das` is removed, so a folder that is not a save (or a missing slot) is an error and nothing is deleted.
pub fn delete_slot(saves: &Path, number: u32) -> std::io::Result<PathBuf> {
    let _guard = crate::save_files::read_guard(saves)?;
    let folder = saves.join(format!("Slot_{number}"));
    if !folder.join("savegame.das").is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} holds no save", folder.display()),
        ));
    }
    std::fs::remove_dir_all(&folder)?;
    Ok(folder)
}

/// The most list members a save list is given (the members past the saves' count are removed).
pub const MAX_MEMBERS: usize = 256;

/// The attributes of list member `index`, as [`values`] sets them: the member itself and its fields.
pub fn member_attributes(index: usize) -> Vec<String> {
    let member = format!("{LIST}.{index}");
    [
        "",
        ".Name",
        ".Slot",
        ".Area",
        ".TimePlayed",
        ".LastPlayed",
        ".Story",
        ".ClassID",
        ".Screenshot",
        ".SaveType",
    ]
    .iter()
    .map(|field| format!("{member}{field}"))
    .collect()
}

/// Seconds as `H:MM:SS`.
pub fn format_duration(seconds: i64) -> String {
    let s = seconds.max(0);
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Unix seconds as `YYYY-MM-DD HH:MM` (UTC), by the civil-calendar algorithm.
pub fn format_utc(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        secs / 3600,
        secs / 60 % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A saved hero is found again by its name.
    #[test]
    fn a_saved_hero_is_read_back() {
        let dir = std::env::temp_dir().join(format!("p194_hero_{}", std::process::id()));
        let saves = dir.join("Saves");
        std::fs::create_dir_all(&saves).unwrap();
        let mut choices = crate::chargen::Choices {
            class: 2,
            name: "Aveline".into(),
            ..Default::default()
        };
        let path = save_hero_file(&saves, &choices).unwrap();
        assert!(path.ends_with("Aveline.hero"));
        assert_eq!(read_hero_files(&saves), vec![choices.clone()]);
        choices.name = "../x".into();
        assert!(save_hero_file(&saves, &choices).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_default_saves_follow_the_originals_layout() {
        let root = std::env::temp_dir().join(format!("origins_engine_saves_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // no hero yet: the folder of `Hero`, which need not exist (the listing is empty)
        assert_eq!(default_saves(&root, ""), root.join("Characters/Hero/Saves"));
        assert!(slot_views(&default_saves(&root, "")).is_empty());
        // the hero saved last is the start menu's hero
        std::fs::create_dir_all(root.join("Characters/Alistair/Saves")).unwrap();
        assert_eq!(
            default_saves(&root, ""),
            root.join("Characters/Alistair/Saves")
        );
        // a named hero keeps its own folder; a name is made safe as a folder name
        assert_eq!(
            default_saves(&root, "Mira"),
            root.join("Characters/Mira/Saves")
        );
        assert_eq!(hero_folder_name("a/b:c"), "a_b_c");
        assert_eq!(hero_folder_name(" .. "), "Hero");
        assert!(data_root().ends_with("origins_engine/Dragon Age"));
        assert!(!data_root().to_string_lossy().contains("origins_engine-helpers"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn durations_read_as_hours_minutes_seconds() {
        assert_eq!(format_duration(116_851), "32:27:31");
        assert_eq!(format_duration(0), "0:00:00");
    }

    #[test]
    fn unix_time_reads_as_a_civil_date() {
        assert_eq!(format_utc(0), "1970-01-01 00:00");
        assert_eq!(format_utc(951_782_400), "2000-02-29 00:00");
        assert_eq!(format_utc(1_700_000_000), "2023-11-14 22:13");
    }

    #[test]
    fn the_list_has_the_members_the_movie_reads() {
        let slot = SlotView {
            number: 2,
            kind: 0,
            name: "Alexandra".into(),
            area: "Ostagar".into(),
            time_played: "0:03:06".into(),
            last_played: "2026-10-11 09:00".into(),
            screenshot: None,
            level: 5,
            class: 3,
            story: "The siege.".into(),
        };
        let v = values(LOAD_MODE, &[slot], "New Save", "Ostagar");
        let get = |name: &str| v.iter().find(|(n, _)| n == name).map(|(_, x)| x.clone());
        assert_eq!(get("SaveLoad.Mode"), Some(HostValue::Number(2.0)));
        assert_eq!(
            get("SaveLoad.SaveFileList.0.Story"),
            Some(HostValue::String("The siege.".into()))
        );
        assert_eq!(get("SaveLoad.SaveFileList.0"), Some(HostValue::Number(0.0)));
        assert_eq!(
            get("SaveLoad.SaveFileList.0.Area"),
            Some(HostValue::String("Ostagar".into()))
        );
        assert_eq!(
            get("SaveLoad.SaveFileList.0.Slot"),
            Some(HostValue::Number(2.0))
        );
        assert_eq!(get("SaveLoad.SaveFileList.1"), None);
        // The class icon is the save's own
        assert_eq!(
            get("SaveLoad.SaveFileList.0.ClassID"),
            Some(HostValue::Number(3.0))
        );
    }

    fn slot(number: u32, last_played: &str) -> SlotView {
        SlotView {
            number,
            kind: 0,
            name: "Hero".into(),
            area: "Camp".into(),
            time_played: "0:00:01".into(),
            last_played: last_played.into(),
            screenshot: None,
            level: 1,
            class: 1,
            story: String::new(),
        }
    }

    fn value_of(values: &[(String, HostValue)], name: &str) -> Option<HostValue> {
        values
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    }

    #[test]
    fn saving_lists_a_new_save_row_first_and_opens_a_slot() {
        // The movie's New Save row is the member with Slot -1 (`mcNewSave` in its SaveFile init), shown first in
        // save mode. Its press asks for a name and saves into the first free slot. OpenSlot enables that row.
        let v = values(SAVE_MODE, &[slot(2, "a")], "New Save", "Ostagar");
        assert_eq!(
            value_of(&v, "SaveLoad.OpenSlot"),
            Some(HostValue::Number(1.0))
        );
        assert_eq!(
            value_of(&v, "SaveLoad.SaveFileList.0.Slot"),
            Some(HostValue::Number(-1.0))
        );
        assert_eq!(
            value_of(&v, "SaveLoad.SaveFileList.0.Name"),
            Some(HostValue::String("New Save".into()))
        );
        assert_eq!(
            value_of(&v, "SaveLoad.SaveFileList.1.Slot"),
            Some(HostValue::Number(2.0))
        );
        assert_eq!(value_of(&v, "SaveLoad.SaveFileList.2"), None);
        assert_eq!(member_count(SAVE_MODE, &[slot(2, "a")]), 2);
    }

    #[test]
    fn new_save_uses_the_first_manual_gap_and_disables_at_500() {
        let mut slots: Vec<_> = (1..=das::MAX_MANUAL_SLOT)
            .rev()
            .map(|n| slot(n, "hero"))
            .collect();
        let open = |slots: &[SlotView]| {
            value_of(
                &values(SAVE_MODE, slots, "New Save", ""),
                "SaveLoad.OpenSlot",
            )
        };
        assert_eq!(open(&slots), Some(HostValue::Number(0.0)));
        slots[1].kind = 2;
        assert_eq!(open(&slots), Some(HostValue::Number(499.0)));
        slots.push(slot(501, "outside the list"));
        assert_eq!(open(&slots), Some(HostValue::Number(499.0)));
    }

    #[test]
    fn the_name_prompt_starts_with_the_area_name() {
        // The movie passes Area.Name to the name prompt (SaveGameWithText), so the screen must publish it.
        let v = values(SAVE_MODE, &[slot(2, "a")], "New Save", "Ostagar");
        assert_eq!(
            value_of(&v, "Area.Name"),
            Some(HostValue::String("Ostagar".into()))
        );
    }

    #[test]
    fn loading_lists_no_new_save_row() {
        let v = values(LOAD_MODE, &[slot(1, "a")], "New Save", "Ostagar");
        assert_eq!(
            value_of(&v, "SaveLoad.OpenSlot"),
            Some(HostValue::Number(2.0))
        );
        assert_eq!(
            value_of(&v, "SaveLoad.SaveFileList.0.Slot"),
            Some(HostValue::Number(1.0))
        );
        assert_eq!(member_count(LOAD_MODE, &[slot(2, "a")]), 1);
    }

    #[test]
    fn the_list_token_changes_with_its_members() {
        // The observers of the list fire on a change of its token, so the token must follow the members
        let none = value_of(&values(LOAD_MODE, &[], "New Save", "Ostagar"), LIST);
        let one = value_of(
            &values(LOAD_MODE, &[slot(1, "a")], "New Save", "Ostagar"),
            LIST,
        );
        let two = value_of(
            &values(
                LOAD_MODE,
                &[slot(1, "a"), slot(2, "b")],
                "New Save",
                "Ostagar",
            ),
            LIST,
        );
        let retimed = value_of(
            &values(LOAD_MODE, &[slot(1, "c")], "New Save", "Ostagar"),
            LIST,
        );
        assert_eq!(none, Some(HostValue::String("".into())));
        assert_ne!(one, none);
        assert_ne!(two, one);
        assert_ne!(retimed, one);
    }

    #[test]
    fn the_screenshot_is_a_bare_path_and_each_save_has_a_type() {
        let mut with_shot = slot(3, "a");
        with_shot.screenshot = Some(PathBuf::from("/saves/Slot_3/screen.dds"));
        let v = values(LOAD_MODE, &[with_shot], "New Save", "Ostagar");
        assert_eq!(
            value_of(&v, "SaveLoad.SaveFileList.0.Screenshot"),
            Some(HostValue::String("/saves/Slot_3/screen.dds".into()))
        );
        assert_eq!(
            value_of(&v, "SaveLoad.SaveFileList.0.SaveType"),
            Some(HostValue::Number(0.0))
        );
        // The current hero is the first save's hero (the movie reads it while it starts)
        assert_eq!(
            value_of(&v, "SaveLoad.CurrentHero"),
            Some(HostValue::String("Hero".into()))
        );
    }

    #[test]
    fn the_hero_list_has_a_member_only_when_there_are_saves() {
        // The start menu's Load Game is enabled while this list has a member (UpdateLoadButtons)
        let none = hero_values(&[]);
        assert_eq!(
            value_of(&none, HERO_LIST),
            Some(HostValue::String("".into()))
        );
        assert_eq!(value_of(&none, "SaveLoad.HeroList.0"), None);
        let some = hero_values(&[slot(1, "a")]);
        assert_eq!(
            value_of(&some, "SaveLoad.HeroList.0"),
            Some(HostValue::Number(0.0))
        );
        assert_eq!(
            value_of(&some, "SaveLoad.HeroList.0.Name"),
            Some(HostValue::String("Hero".into()))
        );
        assert_eq!(value_of(&some, "SaveLoad.HeroList.1"), None);
    }

    #[test]
    fn deleting_a_slot_removes_only_that_save() {
        let saves = std::env::temp_dir().join(format!("origins_engine-delete-test-{}", std::process::id()));
        for n in [1, 2] {
            let folder = saves.join(format!("Slot_{n}"));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("savegame.das"), b"x").unwrap();
        }
        std::fs::create_dir_all(saves.join("Slot_3")).unwrap(); // not a save: kept
        assert!(delete_slot(&saves, 1).is_ok());
        assert!(!saves.join("Slot_1").exists());
        assert!(saves.join("Slot_2").join("savegame.das").is_file());
        assert!(
            delete_slot(&saves, 1).is_err(),
            "a missing slot is an error"
        );
        assert!(
            delete_slot(&saves, 3).is_err(),
            "a folder with no save is kept"
        );
        assert!(saves.join("Slot_3").exists());
        std::fs::remove_dir_all(&saves).unwrap();
    }
}
