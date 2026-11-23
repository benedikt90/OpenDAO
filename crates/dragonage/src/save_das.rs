//! Dragon Age: Origins `.das` saves: slot paths, and inspection of the GFF4 container.
//!
//! What `DAOrigins.exe` establishes (Ghidra via REA, see NOTES.md, Saves):
//! - The slot path is `<Characters>\<character>\Saves\<prefix><slot>.das` (`FUN_00643dd0`).
//! - The writer (`FUN_00646280`) serializes with `FUN_004dbf40`, the same serializer that
//!   writes `Settings\Profile.dap`. That serializer writes a GFF4 header (`FUN_004da480`:
//!   `GFF `, `V4.0`, platform, type, type version, struct count, data offset) followed by
//!   16-byte struct templates and 12-byte field entries.
//! - `Profile.dap` on disk is GFF4 with platform `PC  `, type `PSAV` and type version `V1.0`.
//!
//! Not known: the `.das` type ID and type version (no sample save exists on this machine),
//! how the two serialized buffers that `FUN_00646280` writes are split in the file, and the
//! meaning of most fields. The `.met` file and the screenshot are not decoded.

use std::path::{Path, PathBuf};

use aurora::gff4::{FieldType, Gff4};
use aurora::Result;

/// The three files of a save slot: the game state, its metadata and the screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotPaths {
    /// `<slot>.das`, the game state.
    pub das: PathBuf,
    /// `<slot>.met`, the metadata.
    pub met: PathBuf,
    /// `<character>.jpg`, the screenshot.
    pub jpg: PathBuf,
}

/// The paths of save slot `slot` under `characters` (the `Characters` folder of the
/// Documents tree). The format string is `%ls%ls\Saves\%ls%d` in `FUN_00643dd0`: the
/// character folder, `Saves`, then the slot prefix and the slot number.
pub fn slot_paths(characters: &Path, character: &str, prefix: &str, slot: u32) -> SlotPaths {
    let saves = characters.join(character).join("Saves");
    let stem = format!("{prefix}{slot}");
    SlotPaths {
        das: saves.join(format!("{stem}.das")),
        met: saves.join(format!("{stem}.met")),
        jpg: characters.join(character).join(format!("{character}.jpg")),
    }
}

/// Field names of the top-level struct, from `src/aurora/gff4fields.h`. The `Savegame*`
/// labels are the save's own; the `Saveprofile*` labels are `Profile.dap`'s. The names are
/// known, but which of them a `.das` holds is not confirmed on a real save.
const LABEL_NAMES: &[(u32, &str)] = &[
    (16000, "SavegameCampaign"),
    (16001, "SavegameAreaList"),
    (16002, "SavegamePlayerchar"),
    (16003, "SavegamePartyList"),
    (16004, "SavegameVersion"),
    (16005, "SavegameGameState"),
    (16006, "SavegameAddinsList"),
    (16007, "SavegameCheatUsed"),
    (16008, "SavegameStorySoFar"),
    (26000, "SaveprofileBuildNumber"),
    (26001, "SaveprofileInitialBuildNumber"),
    (26002, "SaveprofileLastUsedProfile"),
    (26003, "SaveprofileProfileList"),
];

/// A top-level field of a save or profile file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopField {
    pub label: u32,
    /// The name from `gff4fields.h`, if the label is in the table.
    pub name: Option<&'static str>,
    pub kind: FieldType,
    pub is_list: bool,
}

/// What a GFF4 save or profile file holds at its header and top level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    /// Platform tag, e.g. `PC  `.
    pub platform: String,
    /// File type tag, e.g. `PSAV`.
    pub type_id: String,
    /// File type version tag, e.g. `V1.0`.
    pub type_version: String,
    pub top: Vec<TopField>,
}

/// Parse a `.das` (or `Profile.dap`) as GFF4 and list its header and top-level fields. Fails if
/// the file is not GFF4. It does not decode the fields.
pub fn inspect(data: &[u8]) -> Result<Inspection> {
    let gff = Gff4::parse(data.to_vec())?;
    let top = gff
        .top_level()
        .fields()?
        .into_iter()
        .map(|f| TopField {
            label: f.label,
            name: LABEL_NAMES
                .iter()
                .find(|(label, _)| *label == f.label)
                .map(|(_, name)| *name),
            kind: f.kind,
            is_list: f.is_list,
        })
        .collect();
    Ok(Inspection {
        platform: tag_text(gff.platform()),
        type_id: tag_text(gff.type_id()),
        type_version: tag_text(gff.type_version()),
        top,
    })
}

/// A four-character tag, from its big-endian value.
fn tag_text(value: u32) -> String {
    String::from_utf8_lossy(&value.to_be_bytes()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_paths_follow_the_engine_format() {
        let p = slot_paths(Path::new("C:/Characters"), "Hero", "Save", 3);
        assert_eq!(p.das, Path::new("C:/Characters/Hero/Saves/Save3.das"));
        assert_eq!(p.met, Path::new("C:/Characters/Hero/Saves/Save3.met"));
        assert_eq!(p.jpg, Path::new("C:/Characters/Hero/Hero.jpg"));
    }

    #[test]
    fn inspect_rejects_non_gff4() {
        assert!(inspect(b"XDAS\x01\x00\x00\x00 and some more bytes").is_err());
        assert!(inspect(&[]).is_err());
    }

    /// The local `Profile.dap`, the same serializer's output as a save. The path can be
    /// overridden with `DAO_PROFILE`.
    #[test]
    #[ignore = "reads the local Dragon Age profile"]
    fn profile_inspects_as_gff4() {
        let path = std::env::var("DAO_PROFILE").expect("set DAO_PROFILE");
        let data = std::fs::read(&path).expect("profile readable");
        let info = inspect(&data).expect("profile is GFF4");
        assert_eq!(info.platform, "PC  ");
        assert_eq!(info.type_id, "PSAV");
        assert_eq!(info.type_version, "V1.0");
        let last = info
            .top
            .iter()
            .find(|f| f.label == 26002)
            .expect("LastUsedProfile");
        assert_eq!(last.name, Some("SaveprofileLastUsedProfile"));
        assert_eq!(last.kind, FieldType::String);
    }

    /// A real save, when one exists. Set `DAO_SAVE` to a `.das` path to run it.
    #[test]
    #[ignore = "needs a real .das save; set DAO_SAVE"]
    fn real_save_inspects_as_gff4() {
        let Ok(path) = std::env::var("DAO_SAVE") else {
            println!("DAO_SAVE not set: no real save to inspect");
            return;
        };
        let data = std::fs::read(&path).expect("save readable");
        let info = inspect(&data).expect("save is GFF4");
        println!("{info:#?}");
        assert!(!info.top.is_empty());
    }
}
