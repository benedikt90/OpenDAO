//! Dragon Age visual-effect resources.
//!
//! The install has no particle definitions (`.pfx` count: 0). The `.fxe` and `.fxa` files are
//! not particle effects either. They are FaceFX facial-animation archives, with a "BIOE" or "FACE"
//! magic and a "Bioware Edmonton" product string: `.fxe` holds one head's expression curves,
//! `.fxa` a race/gender animation set. The C++ engine ignores both. This module parses the wrapper and the class table; the
//! object graph after the table is not decoded.
//!
//! [`parse_visual_effects`] reads `vfx_base.gda`, the table that maps visual-effect ids to model
//! and sound resrefs.

use aurora::gda::Table;
use aurora::{Error, Result};

/// Magics at the start of a FaceFX file. Both share the layout below; only the magic differs.
pub const FACEFX_MAGICS: [&[u8; 4]; 2] = [b"BIOE", b"FACE"];

/// Upper bound on the class table, to reject garbage counts early.
const MAX_CLASSES: u32 = 256;

/// One entry of the class table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceFxClass {
    pub id: u32,
    pub name: String,
    /// The size field stored with the class definition.
    pub size: u32,
}

/// The header and class table of a FaceFX `.fxe` or `.fxa` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceFxFile {
    /// The unexplained size field at offset 4.
    pub header_size: u32,
    /// Product name, "Bioware Edmonton" in every file of the install.
    pub product: String,
    /// Project name, "Bioware Edmonton Project" in every file of the install.
    pub project: String,
    /// Format version, 1000 in every file of the install.
    pub version: u32,
    pub classes: Vec<FaceFxClass>,
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| Error::Format("FaceFX: unexpected end of data".into()))?;
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// A u32 length followed by printable ASCII.
    fn string(&mut self) -> Result<String> {
        let len = self.u32()?;
        if len > 256 {
            return Err(Error::Format(format!(
                "FaceFX: string length {len} too large"
            )));
        }
        let bytes = self.take(len as usize)?;
        if !bytes.iter().all(|&b| (0x20..0x7f).contains(&b)) {
            return Err(Error::Format("FaceFX: non-ASCII string".into()));
        }
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

impl FaceFxFile {
    /// Parse the header and class table. The data after the class table is not decoded.
    pub fn parse(data: &[u8]) -> Result<FaceFxFile> {
        Self::parse_with_len(data).map(|(file, _)| file)
    }

    /// Like [`FaceFxFile::parse`], also returning the offset where the class table ends (the
    /// name table of [`crate::facefx`] starts there).
    pub fn parse_with_len(data: &[u8]) -> Result<(FaceFxFile, usize)> {
        let mut c = Cursor { data, pos: 0 };
        let magic = c.take(4)?;
        if !FACEFX_MAGICS.iter().any(|m| m[..] == *magic) {
            return Err(Error::Format("FaceFX: bad magic".into()));
        }
        let header_size = c.u32()?;
        let product = c.string()?;
        let project = c.string()?;
        let version = c.u32()?;
        let _reserved = c.u16()?;
        let count = c.u32()?;
        if count > MAX_CLASSES {
            return Err(Error::Format(format!(
                "FaceFX: class count {count} too large"
            )));
        }

        let mut classes = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let size = c.u32()?;
            let id = c.u32()?;
            let name = c.string()?;
            let _pad = c.u16()?;
            classes.push(FaceFxClass { id, name, size });
        }

        let end = c.pos;
        Ok((
            FaceFxFile {
                header_size,
                product,
                project,
                version,
                classes,
            },
            end,
        ))
    }
}

/// One row of `vfx_base.gda`.
#[derive(Debug, Clone, PartialEq)]
pub struct VisualEffect {
    pub id: i32,
    pub label: String,
    /// The `Type` letter: `F` for a one-shot, `D` for an effect with impact, duration and
    /// cessation phases, `T` for a test (see `presentation-vfx-audio.md` 1.1).
    pub kind: String,
    /// The non-empty `ModelName`, `ModelName1`, `ModelName2` and `ModelName3` cells.
    pub model_names: Vec<String>,
    pub blend_tree: String,
    /// The FEV event played when the impact phase starts (`SoundImpact`), empty for none.
    pub sound_impact: String,
    /// The event played when the duration phase starts (`SoundDuration`).
    pub sound_duration: String,
    /// The event played when the cessation phase starts (`SoundCessation`).
    pub sound_cessation: String,
    pub priority: i32,
    /// The `Tint` column as the colour the engine gives the effect (red, green, blue, alpha in 0 to 1), or `None` for
    /// a row with no tint (0). See [`tint_color`].
    pub tint: Option<[f32; 4]>,
}

/// The colour of a `vfx_base` `Tint` cell. The cell is an ARGB value (`0xFFCC4C19`, written in decimal or in hex),
/// and 0 means no tint. The engine reads the cell when it starts the effect (`FUN_007ea550`): the bytes are divided by
/// 255 into (red, green, blue, alpha), and that colour is handed to the effect's object (`FUN_007e9c70`, the object's
/// user colour), which every particle and mesh material of the vfx shaders multiplies into its output
/// (`mml_vUserColorMultiplier`, `vfx0_addv.psh`: texture times vertex colour times the multiplier; `FUN_00546700`).
/// A request that carries its own colour (`param_1[3]` of `FUN_007ea550`) replaces the row's.
pub fn tint_color(cell: &str) -> Option<[f32; 4]> {
    let text = cell.trim();
    let argb = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => text
            .parse::<u32>()
            .or_else(|_| text.parse::<i32>().map(|v| v as u32))
            .ok()?,
    };
    if argb == 0 {
        return None;
    }
    let channel = |shift: u32| ((argb >> shift) & 0xff) as f32 / 255.0;
    Some([channel(16), channel(8), channel(0), channel(24)])
}

/// A sound column of a `vfx_base` row: its FEV event path, or empty for `****` and blank cells.
fn sound_cell(row: &aurora::gda::Row<'_>, column: &str) -> String {
    if row.is_empty(column) {
        String::new()
    } else {
        row.string(column).to_string()
    }
}

/// The row of `effects` whose `ID` is `id`, if there is one.
pub fn find_effect(effects: &[VisualEffect], id: i32) -> Option<&VisualEffect> {
    effects.iter().find(|e| e.id == id)
}

/// Parse the visual-effect table `vfx_base.gda` into one entry per row.
pub fn parse_visual_effects(gda: &[u8]) -> Result<Vec<VisualEffect>> {
    const MODEL_COLUMNS: [&str; 4] = ["ModelName", "ModelName1", "ModelName2", "ModelName3"];

    let table = Table::from_gda(gda)?;
    let mut effects = Vec::with_capacity(table.row_count());
    for index in 0..table.row_count() {
        let Some(row) = table.row(index) else {
            continue;
        };
        let model_names = MODEL_COLUMNS
            .iter()
            .filter(|&&col| !row.is_empty(col))
            .map(|&col| row.string(col).to_string())
            .collect();
        effects.push(VisualEffect {
            id: row.int("ID"),
            label: row.string("Label").to_string(),
            kind: row.string("Type").to_string(),
            model_names,
            blend_tree: row.string("BlendTreeName").to_string(),
            sound_impact: sound_cell(&row, "SoundImpact"),
            sound_duration: sound_cell(&row, "SoundDuration"),
            sound_cessation: sound_cell(&row, "SoundCessation"),
            priority: row.int("Priority"),
            tint: tint_color(row.string("Tint")),
        });
    }
    Ok(effects)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }

    /// A minimal header with two classes, laid out as in the real files.
    fn sample() -> Vec<u8> {
        let mut out = b"BIOE".to_vec();
        out.extend_from_slice(&1710u32.to_le_bytes());
        string(&mut out, "Bioware Edmonton");
        string(&mut out, "Bioware Edmonton Project");
        out.extend_from_slice(&1000u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        for (id, name) in [(1u32, "FxObject"), (2, "FxAnim")] {
            out.extend_from_slice(&26u32.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
            string(&mut out, name);
            out.extend_from_slice(&[0, 0]);
        }
        out.extend_from_slice(&[0xAA; 8]);
        out
    }

    #[test]
    fn parses_header_and_classes() {
        let file = FaceFxFile::parse(&sample()).unwrap();
        assert_eq!(file.header_size, 1710);
        assert_eq!(file.product, "Bioware Edmonton");
        assert_eq!(file.project, "Bioware Edmonton Project");
        assert_eq!(file.version, 1000);
        let names: Vec<&str> = file.classes.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["FxObject", "FxAnim"]);
        assert_eq!(file.classes[1].id, 2);
    }

    /// Pass 262: a row's `Tint` is an ARGB value; the flaming weapon's 0xFFCC4C19 is the orange (0.8, 0.3, 0.1) the
    /// original draws on the wearer, and a row with no tint has none.
    #[test]
    fn a_tint_cell_is_an_argb_colour_and_zero_is_no_tint() {
        let orange = tint_color("0xFFCC4C19").expect("hex");
        assert_eq!(orange, tint_color("4291578905").expect("decimal"));
        assert!((orange[0] - 0.8).abs() < 1e-6);
        assert!((orange[1] - 0.298_039_2).abs() < 1e-6);
        assert!((orange[2] - 0.098_039_2).abs() < 1e-6);
        assert_eq!(orange[3], 1.0);
        // A blue one: ARGB 0xFF4C7FFF is (0.298, 0.498, 1.0)
        let blue = tint_color("4283203583").expect("decimal");
        assert!(blue[0] < blue[1] && blue[1] < blue[2]);
        // Black with full alpha is a tint (it blacks the effect out); 0 and empty cells are none
        assert_eq!(tint_color("0xFF000000"), Some([0.0, 0.0, 0.0, 1.0]));
        assert_eq!(tint_color("0"), None);
        assert_eq!(tint_color(""), None);
        assert_eq!(tint_color("****"), None);
    }

    #[test]
    fn rejects_bad_magic_and_truncation() {
        let mut bad = sample();
        bad[0] = b'X';
        assert!(FaceFxFile::parse(&bad).is_err());
        let short = &sample()[..30];
        assert!(FaceFxFile::parse(short).is_err());
        assert!(FaceFxFile::parse(&[]).is_err());
    }

    #[test]
    fn rejects_absurd_class_count() {
        let mut data = sample();
        // The class count sits after magic, header size, two strings, version and reserved u16.
        let offset = 4 + 4 + (4 + 16) + (4 + 24) + 4 + 2;
        data[offset..offset + 4].copy_from_slice(&100_000u32.to_le_bytes());
        assert!(FaceFxFile::parse(&data).is_err());
    }

    /// Every `.fxe` and `.fxa` in the install. Needs `DAO_PATH`.
    #[test]
    #[ignore]
    fn all_facefx_files_parse() {
        use std::collections::BTreeMap;

        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut signatures: BTreeMap<String, usize> = BTreeMap::new();
        let mut class_hist: BTreeMap<String, usize> = BTreeMap::new();
        let (mut total, mut ok, mut failed) = (0usize, 0usize, Vec::new());
        for (name, ty) in &names {
            let ext = aurora::filetype::extension(*ty);
            if ext != ".fxe" && ext != ".fxa" {
                continue;
            }
            total += 1;
            let data = rm.get(name, *ty).unwrap();
            match FaceFxFile::parse(&data) {
                Ok(file) => {
                    ok += 1;
                    let sig: Vec<&str> = file.classes.iter().map(|c| c.name.as_str()).collect();
                    *signatures
                        .entry(format!("{ext} {}", sig.join(",")))
                        .or_default() += 1;
                    for c in &file.classes {
                        *class_hist.entry(c.name.clone()).or_default() += 1;
                    }
                }
                Err(e) => failed.push(format!(
                    "{name}{ext} ({} bytes, head {:02x?}): {e}",
                    data.len(),
                    &data[..data.len().min(8)]
                )),
            }
        }
        println!(
            "facefx: {total} files, {ok} parsed, {} failed",
            failed.len()
        );
        for f in failed.iter().take(20) {
            println!("  FAIL {f}");
        }
        println!("class histogram (files containing each class):");
        for (name, n) in &class_hist {
            println!("  {name:<20} {n}");
        }
        println!("distinct class tables: {}", signatures.len());
        for (sig, n) in &signatures {
            println!("  {n:>6}  {sig}");
        }
        assert!(failed.is_empty(), "{} files failed to parse", failed.len());
    }

    /// `vfx_base.gda` in the install. Needs `DAO_PATH`.
    #[test]
    #[ignore]
    fn visual_effect_table_parses() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let gda = aurora::filetype::from_extension("gda").unwrap();
        let data = rm.get("vfx_base", gda).unwrap();
        let effects = parse_visual_effects(&data).unwrap();
        let with_models = effects.iter().filter(|e| !e.model_names.is_empty()).count();
        let with_sound = effects
            .iter()
            .filter(|e| !e.sound_impact.is_empty())
            .count();
        println!(
            "vfx_base: {} effects, {with_models} with models, {with_sound} with impact sounds",
            effects.len()
        );
        for e in effects.iter().take(5) {
            println!("  {} {} {:?}", e.id, e.label, e.model_names);
        }
        assert!(!effects.is_empty());
        // The flaming weapon's crust is the orange row (pass 262), the heal impact a blue, a plain hit none
        let tint = |id| find_effect(&effects, id).and_then(|e| e.tint);
        let flaming = tint(1067).expect("row 1067 has a tint");
        assert!((flaming[0] - 0.8).abs() < 1e-3 && (flaming[1] - 0.3).abs() < 2e-3);
        assert!((flaming[2] - 0.1).abs() < 2e-3 && flaming[3] == 1.0);
        assert_eq!(tint(1067), tint(1110));
        assert!(tint(91000).is_some_and(|t| t[2] > t[0]));
        assert_eq!(tint(10), None);
        let tinted = effects.iter().filter(|e| e.tint.is_some()).count();
        println!("vfx_base: {tinted} rows carry a tint");
    }
}
