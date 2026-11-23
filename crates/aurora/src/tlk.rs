//! BioWare TLK talk tables (versions 3.0 and 4.0).
//!
//! Ports `src/aurora/talktable_tlk.cpp` and the color-code pre-parser from
//! `src/aurora/language.cpp`, and the GFF-based talk table of
//! `src/aurora/talktable_gff.cpp`.

use crate::det::HashMap;
use encoding_rs::{Encoding, UTF_16BE, UTF_16LE, WINDOWS_1252};

use crate::error::{format_err, Error, Result};
use crate::gff4::{Gff4, Struct};

const TLK_ID: &[u8] = b"TLK ";
const TEXT_PRESENT: u32 = 1 << 0;

fn truncated() -> Error {
    Error::Format("truncated TLK data".to_string())
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32> {
    match data.get(offset..).and_then(|rest| rest.get(..4)) {
        Some(b) => Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        None => Err(truncated()),
    }
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16> {
    match data.get(offset..).and_then(|rest| rest.get(..2)) {
        Some(b) => Ok(u16::from_le_bytes([b[0], b[1]])),
        None => Err(truncated()),
    }
}

/// True if `data` starts with a TLK header of a supported version.
fn is_tlk_version(data: &[u8]) -> Option<bool> {
    if data.get(0..4)? != TLK_ID {
        return None;
    }
    match data.get(4..8)? {
        b"V3.0" => Some(false),
        b"V4.0" => Some(true),
        _ => None,
    }
}

/// One string table entry. Text is decoded on access.
#[derive(Debug)]
struct Entry {
    text_present: bool,
    /// Absolute offset of the text in the file.
    offset: u32,
    length: u32,
    /// V3 only. V4 entries have no resref.
    sound_res_ref: String,
    /// V4 only. None if the file marks it invalid (or it is V3).
    sound_id: Option<u32>,
}

/// A BioWare TLK talk table, held in memory.
#[derive(Debug)]
pub struct TalkTable {
    data: Vec<u8>,
    encoding: &'static Encoding,
    language_id: u32,
    entries: Vec<Entry>,
}

impl TalkTable {
    /// Parse a TLK file held in memory. `encoding` decodes the strings.
    pub fn parse(data: Vec<u8>, encoding: &'static Encoding) -> Result<TalkTable> {
        let Some(v4) = is_tlk_version(&data) else {
            return format_err("Not a supported TLK file (V3.0 or V4.0)");
        };

        let language_id = read_u32(&data, 8)?;
        let count = read_u32(&data, 12)? as usize;

        // V4 added the table offset to the header, which pushes the strings offset back by 4.
        let (table_offset, strings_offset) = if v4 {
            (read_u32(&data, 16)? as usize, read_u32(&data, 20)?)
        } else {
            (20, read_u32(&data, 16)?)
        };

        let entry_size = if v4 { 10 } else { 40 };
        let table_len = count.checked_mul(entry_size).ok_or_else(truncated)?;
        let table = data
            .get(table_offset..)
            .and_then(|rest| rest.get(..table_len))
            .ok_or_else(truncated)?;

        let mut entries = Vec::with_capacity(count);
        for chunk in table.chunks_exact(entry_size) {
            entries.push(if v4 {
                parse_entry_v4(chunk)?
            } else {
                parse_entry_v3(chunk, strings_offset)?
            });
        }

        Ok(TalkTable {
            data,
            encoding,
            language_id,
            entries,
        })
    }

    /// The numeric language ID of the table.
    pub fn language_id(&self) -> u32 {
        self.language_id
    }

    /// Read just the language ID from the header of a TLK, without parsing it.
    pub fn read_language_id(data: &[u8]) -> Option<u32> {
        is_tlk_version(data)?;
        read_u32(data, 8).ok()
    }

    pub fn has_entry(&self, str_ref: u32) -> bool {
        (str_ref as usize) < self.entries.len()
    }

    /// The text for a string reference. None if the reference is out of range.
    /// An in-range entry with no text yields an empty string.
    pub fn get(&self, str_ref: u32) -> Option<String> {
        self.entries
            .get(str_ref as usize)
            .map(|entry| self.read_text(entry))
    }

    /// The voice-over resref for a string reference. Always empty for V4 files.
    pub fn sound_res_ref(&self, str_ref: u32) -> Option<&str> {
        self.entries
            .get(str_ref as usize)
            .map(|entry| entry.sound_res_ref.as_str())
    }

    /// The sound ID for a string reference (V4 only).
    pub fn sound_id(&self, str_ref: u32) -> Option<u32> {
        self.entries
            .get(str_ref as usize)
            .and_then(|entry| entry.sound_id)
    }

    fn read_text(&self, entry: &Entry) -> String {
        if entry.length == 0 || !entry.text_present {
            return String::new();
        }

        let Some(rest) = self.data.get(entry.offset as usize..) else {
            return String::new();
        };
        let raw = &rest[..rest.len().min(entry.length as usize)];

        let text = pre_parse_color_codes(raw);
        let text = &text[..nul_end(&text, self.encoding)];
        self.encoding
            .decode_without_bom_handling(text)
            .0
            .into_owned()
    }
}

fn parse_entry_v3(chunk: &[u8], strings_offset: u32) -> Result<Entry> {
    let flags = read_u32(chunk, 0)?;
    Ok(Entry {
        text_present: (flags & TEXT_PRESENT) != 0,
        sound_res_ref: fixed_string(&chunk[4..20]),
        offset: read_u32(chunk, 28)?.wrapping_add(strings_offset),
        length: read_u32(chunk, 32)?,
        sound_id: None,
    })
}

fn parse_entry_v4(chunk: &[u8]) -> Result<Entry> {
    let sound_id = read_u32(chunk, 0)?;
    Ok(Entry {
        text_present: true,
        sound_res_ref: String::new(),
        offset: read_u32(chunk, 4)?,
        length: u32::from(read_u16(chunk, 8)?),
        sound_id: (sound_id != u32::MAX).then_some(sound_id),
    })
}

/// A NUL-padded fixed-width string, read as Windows-1252.
fn fixed_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    WINDOWS_1252
        .decode_without_bom_handling(&bytes[..end])
        .0
        .into_owned()
}

/// Length of the text before its NUL terminator. Wide encodings terminate on a 2-byte zero.
fn nul_end(bytes: &[u8], encoding: &'static Encoding) -> usize {
    let step = if encoding == UTF_16LE || encoding == UTF_16BE {
        2
    } else {
        1
    };
    bytes
        .chunks(step)
        .position(|c| c.iter().all(|&b| b == 0))
        .map_or(bytes.len(), |i| i * step)
}

/// Rewrite `<cRRGGBB>` color tags into `<cRRGGBBFF>`, as the C++
/// `LanguageManager::preParseColorCodes` does.
///
/// Like the original, a tag still open at the end of the text is dropped.
fn pre_parse_color_codes(input: &[u8]) -> Vec<u8> {
    // 0: plain text. 1: after '<'. 2..=4: reading the three color bytes. 5: expecting '>'.
    let mut state = 0u8;
    let mut collect: Vec<u8> = Vec::with_capacity(6);
    let mut color = [0u8; 3];
    let mut out = Vec::with_capacity(input.len());

    for &b in input {
        match state {
            0 => {
                if b == b'<' {
                    collect.push(b);
                    state = 1;
                } else {
                    out.push(b);
                }
            }
            1 => {
                if b == b'c' {
                    collect.push(b);
                    state = 2;
                } else {
                    out.extend_from_slice(&collect);
                    out.push(b);
                    collect.clear();
                    state = 0;
                }
            }
            2..=4 => {
                collect.push(b);
                color[usize::from(state - 2)] = b;
                state += 1;
            }
            _ => {
                if b == b'>' {
                    let tag = format!("<c{:02X}{:02X}{:02X}FF>", color[0], color[1], color[2]);
                    out.extend_from_slice(tag.as_bytes());
                } else {
                    out.extend_from_slice(&collect);
                    out.push(b);
                }
                collect.clear();
                state = 0;
            }
        }
    }

    out
}

/// GFF4 type ID of a GFF talk table ("TLK ").
const GFF_TLK_ID: u32 = u32::from_be_bytes(*b"TLK ");
const GFF_VERSION_02: u32 = u32::from_be_bytes(*b"V0.2");
const GFF_VERSION_04: u32 = u32::from_be_bytes(*b"V0.4");
const GFF_VERSION_05: u32 = u32::from_be_bytes(*b"V0.5");

// Labels of the GFF talk table, from gff4fields.h.
const GFF_STRING_LIST: u32 = 19001;
const GFF_STRING_ID: u32 = 19002;
const GFF_STRING: u32 = 19003;
const GFF_HUFF_ID: u32 = 19004;
const GFF_HUFF_BIT_OFFSET: u32 = 19005;
const GFF_HUFF_LIST: u32 = 19006;
const GFF_HUFF_TREE: u32 = 19007;
const GFF_HUFF_BIT_STREAM: u32 = 19008;

/// String reference of an entry that has none. Such entries are skipped.
const NO_STR_REF: u32 = 0xFFFF_FFFF;

/// A GFF-based talk table (V0.2, V0.4 and V0.5). The text of every entry is
/// decoded when the table is parsed.
///
/// Unlike [`TalkTable`], it has no language ID, sound resrefs or sound IDs.
#[derive(Debug)]
pub struct GffTalkTable {
    entries: HashMap<u32, String>,
}

impl GffTalkTable {
    /// Parse a GFF talk table held in memory.
    pub fn parse(data: Vec<u8>) -> Result<GffTalkTable> {
        let gff = Gff4::parse_with_type(data, GFF_TLK_ID)?;
        let top = gff.top_level();
        let entries = match gff.type_version() {
            GFF_VERSION_02 => load_v02(&top)?,
            GFF_VERSION_04 | GFF_VERSION_05 => load_v05(&top, gff.is_big_endian())?,
            version => {
                return Err(Error::Unsupported(format!(
                    "GFF TLK file version {}",
                    String::from_utf8_lossy(&version.to_be_bytes())
                )))
            }
        };
        Ok(GffTalkTable { entries })
    }

    /// The text for a string reference. None if the table has no entry for it.
    pub fn get(&self, str_ref: u32) -> Option<String> {
        self.get_str(str_ref).map(str::to_owned)
    }

    /// Borrow decoded text for lookups that only inspect it, such as filtering blank dialogue replies.
    pub fn get_str(&self, str_ref: u32) -> Option<&str> {
        self.entries.get(&str_ref).map(String::as_str)
    }

    /// Every entry, as (string reference, text), in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (u32, &str)> {
        self.entries.iter().map(|(id, text)| (*id, text.as_str()))
    }
}

/// The string reference of an entry, truncated to 32 bits as in C++.
fn string_ref(entry: &Struct<'_>, label: u32) -> Result<u32> {
    Ok(entry.get_uint(label)?.map_or(NO_STR_REF, |v| v as u32))
}

/// V0.2: each entry holds its text as a plain GFF string.
fn load_v02(top: &Struct<'_>) -> Result<HashMap<u32, String>> {
    let mut entries = HashMap::default();
    let Some(list) = top.get_struct_list(GFF_STRING_LIST)? else {
        return Ok(entries);
    };
    for entry in list.iter().flatten() {
        let str_ref = string_ref(entry, GFF_STRING_ID)?;
        // The first entry for a reference wins.
        if str_ref == NO_STR_REF || entries.contains_key(&str_ref) {
            continue;
        }
        let text = entry.get_string(GFF_STRING)?.unwrap_or_default();
        entries.insert(str_ref, text);
    }
    Ok(entries)
}

/// V0.4 and V0.5: each entry's text is Huffman-coded in a bit stream shared by
/// all entries.
fn load_v05(top: &Struct<'_>, big_endian: bool) -> Result<HashMap<u32, String>> {
    let mut entries = HashMap::default();
    let Some(list) = top.get_struct_list(GFF_HUFF_LIST)? else {
        return Ok(entries);
    };
    let tree = top.get_data(GFF_HUFF_TREE)?.unwrap_or_default();
    let stream = top.get_data(GFF_HUFF_BIT_STREAM)?.unwrap_or_default();
    for entry in list.iter().flatten() {
        let str_ref = string_ref(entry, GFF_HUFF_ID)?;
        if str_ref == NO_STR_REF || entries.contains_key(&str_ref) {
            continue;
        }
        let start = entry.get_uint(GFF_HUFF_BIT_OFFSET)?.unwrap_or(0) as u32;
        let text = decode_huffman(tree, stream, start, big_endian).unwrap_or_default();
        entries.insert(str_ref, text);
    }
    Ok(entries)
}

/// Decode one Huffman-coded UTF-16 string that starts at bit `start` of `stream`.
///
/// The tree is a list of pairs of signed 32-bit children. A child `>= 0` is the
/// index of another pair. A negative child `c` is a leaf holding the character
/// `!c`. Bits are read from the stream least significant first, in 32-bit words.
/// Returns None if the tree or the bit stream is too short.
fn decode_huffman(tree: &[u8], stream: &[u8], start: u32, big_endian: bool) -> Option<String> {
    let mut index = (start >> 5) as usize;
    let mut shift = start & 0x1F;
    let mut units: Vec<u16> = Vec::new();

    loop {
        // Walk from the last pair of the tree down to a leaf.
        let mut node = (tree.len() / 8) as i64 - 1;
        while node >= 0 {
            let word = read_word(stream, index.checked_mul(4)?, big_endian)?;
            let bit = ((word >> shift) & 1) as usize;
            let child = read_word(
                tree,
                ((node as usize) * 2 + bit).checked_mul(4)?,
                big_endian,
            )?;
            node = i64::from(child as i32);

            shift += 1;
            index += (shift >> 5) as usize;
            shift %= 32;
        }

        let unit = (!node) as u16;
        if unit == 0 {
            return Some(String::from_utf16_lossy(&units));
        }
        units.push(unit);
    }
}

/// A 32-bit word at byte `pos`, in the file's byte order. None past the end of `data`.
fn read_word(data: &[u8], pos: usize, big_endian: bool) -> Option<u32> {
    let bytes: [u8; 4] = data.get(pos..pos.checked_add(4)?)?.try_into().ok()?;
    Some(if big_endian {
        u32::from_be_bytes(bytes)
    } else {
        u32::from_le_bytes(bytes)
    })
}

#[cfg(test)]
mod tests {
    use encoding_rs::UTF_8;

    use super::*;

    /// Measure the install's GFF talk tables: entries, empty entries, and entries whose text failed to decode.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_gff_tables_decode() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        for file in [
            "modules/single player/data/talktables/singleplayer_en-us.tlk",
            "packages/core/data/talktables/core_en-us.tlk",
        ] {
            let data = std::fs::read(dir.join(file)).expect("table");
            let gff = Gff4::parse_with_type(data.clone(), GFF_TLK_ID).expect("gff");
            let table = GffTalkTable::parse(data).unwrap();
            let empty = table.iter().filter(|(_, t)| t.is_empty()).count();
            println!(
                "{file}: version {:?}, {} entries, {empty} empty",
                gff.type_version().to_be_bytes(),
                table.iter().count()
            );
            let top = gff.top_level();
            let mut first: std::collections::HashMap<u32, String> = Default::default();
            let (mut dups, mut dups_with_text) = (0, 0);
            for entry in top
                .get_struct_list(GFF_STRING_LIST)
                .unwrap()
                .expect("list")
                .iter()
                .flatten()
            {
                let id = string_ref(entry, GFF_STRING_ID).unwrap();
                let text = entry.get_string(GFF_STRING).unwrap().unwrap_or_default();
                match first.get(&id) {
                    Some(prev) => {
                        dups += 1;
                        if prev.is_empty() && !text.is_empty() {
                            dups_with_text += 1;
                        }
                    }
                    None => {
                        first.insert(id, text);
                    }
                }
            }
            println!("  duplicates {dups}, of which a text after an empty first {dups_with_text}");
            // So "the first entry for a reference wins" loses no text: the empty rows are empty in the install
            assert_eq!(dups_with_text, 0);
            for id in [28297u32, 62644, 62649, 62652] {
                println!("  {id}: {:?}", table.get(id));
            }
        }
    }

    const TLK_V30: &[u8] = &[
        0x54, 0x4C, 0x4B, 0x20, 0x56, 0x33, 0x2E, 0x30, 0x17, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x00, 0x8C, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x06, 0x00, 0x00, 0x00, 0x71, 0x75, 0x75, 0x78, 0x5F, 0x73, 0x6E, 0x64, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xCD, 0xCC, 0x8C, 0x3F, 0x07, 0x00, 0x00, 0x00, 0x62,
        0x61, 0x72, 0x66, 0x6F, 0x6F, 0x5F, 0x73, 0x6E, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00,
        0x00, 0x9A, 0x99, 0x99, 0x3F, 0x46, 0x6F, 0x6F, 0x62, 0x61, 0x72, 0x42, 0x61, 0x72, 0x66,
        0x6F, 0x6F,
    ];
    const TLK_V40: &[u8] = &[
        0x54, 0x4C, 0x4B, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x17, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x00, 0x18, 0x00, 0x00, 0x00, 0x36, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x36, 0x00,
        0x00, 0x00, 0x06, 0x00, 0x05, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x07,
        0x00, 0x00, 0x00, 0x3C, 0x00, 0x00, 0x00, 0x06, 0x00, 0x46, 0x6F, 0x6F, 0x62, 0x61, 0x72,
        0x42, 0x61, 0x72, 0x66, 0x6F, 0x6F,
    ];

    fn load(data: &'static [u8]) -> TalkTable {
        TalkTable::parse(data.to_vec(), UTF_8).unwrap()
    }

    #[test]
    fn v30_language_id() {
        assert_eq!(load(TLK_V30).language_id(), 23);
        assert_eq!(TalkTable::read_language_id(TLK_V30), Some(23));
    }

    #[test]
    fn v30_has_entry() {
        let t = load(TLK_V30);
        assert!(t.has_entry(0));
        assert!(t.has_entry(1));
        assert!(t.has_entry(2));
        assert!(!t.has_entry(3));
    }

    #[test]
    fn v30_get() {
        let t = load(TLK_V30);
        assert_eq!(t.get(0).as_deref(), Some("Foobar"));
        assert_eq!(t.get(1).as_deref(), Some(""));
        assert_eq!(t.get(2).as_deref(), Some("Barfoo"));
        assert_eq!(t.get(3), None);
        assert_eq!(t.get(5000), None);
    }

    #[test]
    fn v30_sound_res_ref() {
        let t = load(TLK_V30);
        assert_eq!(t.sound_res_ref(0), Some(""));
        assert_eq!(t.sound_res_ref(1), Some("quux_snd"));
        assert_eq!(t.sound_res_ref(2), Some("barfoo_snd"));
        assert_eq!(t.sound_res_ref(3), None);
        assert_eq!(t.sound_res_ref(5000), None);
    }

    #[test]
    fn v30_sound_id_is_absent() {
        let t = load(TLK_V30);
        assert_eq!(t.sound_id(0), None);
        assert_eq!(t.sound_id(1), None);
        assert_eq!(t.sound_id(2), None);
        assert_eq!(t.sound_id(3), None);
        assert_eq!(t.sound_id(5000), None);
    }

    #[test]
    fn v40_language_id() {
        assert_eq!(load(TLK_V40).language_id(), 23);
        assert_eq!(TalkTable::read_language_id(TLK_V40), Some(23));
    }

    #[test]
    fn v40_has_entry() {
        let t = load(TLK_V40);
        assert!(t.has_entry(0));
        assert!(t.has_entry(1));
        assert!(t.has_entry(2));
        assert!(!t.has_entry(3));
    }

    #[test]
    fn v40_get() {
        let t = load(TLK_V40);
        assert_eq!(t.get(0).as_deref(), Some("Foobar"));
        assert_eq!(t.get(1).as_deref(), Some(""));
        assert_eq!(t.get(2).as_deref(), Some("Barfoo"));
        assert_eq!(t.get(3), None);
        assert_eq!(t.get(5000), None);
    }

    #[test]
    fn v40_sound_res_ref() {
        let t = load(TLK_V40);
        assert_eq!(t.sound_res_ref(0), Some(""));
        assert_eq!(t.sound_res_ref(1), Some(""));
        assert_eq!(t.sound_res_ref(2), Some(""));
        assert_eq!(t.sound_res_ref(3), None);
        assert_eq!(t.sound_res_ref(5000), None);
    }

    #[test]
    fn v40_sound_id() {
        let t = load(TLK_V40);
        assert_eq!(t.sound_id(0), None);
        assert_eq!(t.sound_id(1), Some(5));
        assert_eq!(t.sound_id(2), Some(7));
        assert_eq!(t.sound_id(3), None);
        assert_eq!(t.sound_id(5000), None);
    }

    #[test]
    fn rejects_non_tlk() {
        assert!(TalkTable::parse(b"GFF V3.2 and then some".to_vec(), UTF_8).is_err());
        assert_eq!(TalkTable::read_language_id(b"GFF V3.2 and then some"), None);
    }

    #[test]
    fn color_codes_are_expanded() {
        assert_eq!(
            pre_parse_color_codes(b"x<c\x01\x02\x03>y"),
            b"x<c010203FF>y"
        );
    }

    #[test]
    fn malformed_color_codes_are_kept() {
        assert_eq!(pre_parse_color_codes(b"<cab>y"), b"<cab>y");
    }

    // --- GFF talk tables ---

    // Fixtures ported from tests/aurora/talktable_gff.cpp.
    const GFF_TLK_V02: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x50, 0x43, 0x20, 0x20, 0x54, 0x4C, 0x4B,
        0x20, 0x56, 0x30, 0x2E, 0x32, 0x02, 0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x00, 0x54, 0x4C,
        0x4B, 0x20, 0x01, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x53,
        0x54, 0x52, 0x4E, 0x02, 0x00, 0x00, 0x00, 0x48, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
        0x39, 0x4A, 0x00, 0x00, 0x01, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x3A, 0x4A, 0x00,
        0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3B, 0x4A, 0x00, 0x00, 0x0E, 0x00,
        0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x01,
        0x00, 0x00, 0x00, 0x50, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0x00, 0x00, 0x00, 0x00, 0x30, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x46, 0x00,
        0x6F, 0x00, 0x6F, 0x00, 0x62, 0x00, 0x61, 0x00, 0x72, 0x00, 0x06, 0x00, 0x00, 0x00, 0x42,
        0x00, 0x61, 0x00, 0x72, 0x00, 0x66, 0x00, 0x6F, 0x00, 0x6F, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    const GFF_TLK_V05: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x50, 0x43, 0x20, 0x20, 0x54, 0x4C, 0x4B,
        0x20, 0x56, 0x30, 0x2E, 0x35, 0x02, 0x00, 0x00, 0x00, 0x78, 0x00, 0x00, 0x00, 0x54, 0x4C,
        0x4B, 0x20, 0x03, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x00, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x53,
        0x54, 0x52, 0x4E, 0x02, 0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
        0x3E, 0x4A, 0x00, 0x00, 0x01, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x3F, 0x4A, 0x00,
        0x00, 0x05, 0x00, 0x00, 0x80, 0x04, 0x00, 0x00, 0x00, 0x40, 0x4A, 0x00, 0x00, 0x04, 0x00,
        0x00, 0x80, 0x08, 0x00, 0x00, 0x00, 0x3C, 0x4A, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x3D, 0x4A, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
        0x0C, 0x00, 0x00, 0x00, 0x38, 0x00, 0x00, 0x00, 0x74, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x28, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x14, 0x00,
        0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x28, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x00,
        0xB9, 0xFF, 0xFF, 0xFF, 0x9D, 0xFF, 0xFF, 0xFF, 0xBD, 0xFF, 0xFF, 0xFF, 0x99, 0xFF, 0xFF,
        0xFF, 0x9E, 0xFF, 0xFF, 0xFF, 0x8D, 0xFF, 0xFF, 0xFF, 0x90, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x04,
        0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
        0x03, 0x9B, 0x7A, 0xE9, 0x83, 0x02, 0x00, 0x00,
    ];

    #[test]
    fn mounted_talk_tables_share_decoding_and_follow_changed_mounts() {
        use crate::{filetype, hash::HashAlgo, resman::ResMan};
        use std::{fs, sync::Arc};

        let dir = std::env::temp_dir().join(format!("origins_engine-tlk-cache-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("core_en-us.tlk"), GFF_TLK_V02).unwrap();
        let mut rm = ResMan::new(HashAlgo::Fnv64);
        let mount = rm.add_dir(&dir, 0, 10).unwrap();
        let table = rm.gff_talk_table("core_en-us").unwrap();
        check_gff_strings(&table);
        assert!(Arc::ptr_eq(
            &table,
            &rm.gff_talk_table("CORE_EN-US").unwrap()
        ));
        let hidden = rm.blacklist("core_en-us", filetype::from_extension("tlk").unwrap(), 20);
        assert!(rm.gff_talk_table("core_en-us").is_err());
        rm.unload(hidden);
        check_gff_strings(&rm.gff_talk_table("core_en-us").unwrap());
        rm.unload(mount);
        assert!(rm.gff_talk_table("core_en-us").is_err());
        check_gff_strings(&table);
        fs::remove_dir_all(dir).unwrap();
    }

    fn check_gff_strings(t: &GffTalkTable) {
        assert_eq!(t.get(0).as_deref(), Some("Foobar"));
        assert_eq!(t.get(1).as_deref(), Some(""));
        assert_eq!(t.get(2).as_deref(), Some(""));
        assert_eq!(t.get(3), None);
        assert_eq!(t.get(4).as_deref(), Some("Barfoo"));
        assert_eq!(t.get(5), None);
    }

    #[test]
    fn gff_v02_strings() {
        check_gff_strings(&GffTalkTable::parse(GFF_TLK_V02.to_vec()).unwrap());
    }

    #[test]
    fn gff_v05_strings() {
        check_gff_strings(&GffTalkTable::parse(GFF_TLK_V05.to_vec()).unwrap());
    }

    #[test]
    fn gff_v04_uses_v05_layout() {
        // Type version "V0.5" at offset 16 changed to "V0.4".
        let mut data = GFF_TLK_V05.to_vec();
        data[19] = b'4';
        check_gff_strings(&GffTalkTable::parse(data).unwrap());
    }

    #[test]
    fn gff_rejects_bad_version_and_type() {
        let mut data = GFF_TLK_V02.to_vec();
        data[19] = b'3';
        assert!(GffTalkTable::parse(data).is_err());

        // Type ID "TLK " at offset 12 changed to "XLK ".
        let mut data = GFF_TLK_V02.to_vec();
        data[12] = b'X';
        assert!(GffTalkTable::parse(data).is_err());
    }
}
