//! GFF V3.2/V3.3 reader and writer (BioWare's generic file format).
//!
//! Port of `src/aurora/gff3file.cpp` (reader) and `src/aurora/gff3writer.cpp`
//! (writer). Body integers are little-endian; the file type and version
//! prefix is big-endian (FourCC style).
//!
//! Known gaps against the C++ code:
//! - Strings (labels, ExoString, ResRef, LocString) are decoded as UTF-8,
//!   lossy. The C++ code uses ASCII and per-language encodings. Raw bytes of
//!   ExoString, ResRef and Void fields are available via `Struct::get_data`.
//! - LocString language IDs are the raw file values; the language table
//!   mapping is not ported.
//! - The whole file is decoded in `Gff3::parse`, so a corrupt field fails the
//!   parse rather than only failing when that field is read.
//! - No resource-manager constructor and no UTF-16LE header variant.
//! - The writer does not de-duplicate identical field data, so its output is
//!   valid but can be larger than the C++ writer's.

use crate::det::HashMap;
use crate::error::{format_err, Error, Result};

const VERSION_32: u32 = u32::from_be_bytes(*b"V3.2");
const VERSION_33: u32 = u32::from_be_bytes(*b"V3.3");
/// Type ID meaning "accept any file type".
const ANY_TYPE: u32 = 0xFFFF_FFFF;
const STRUCT_LEN: usize = 12;
const FIELD_LEN: usize = 12;
const LABEL_LEN: usize = 16;
/// Byte offset of the first section: 8 bytes of type and version, then a 48-byte header.
const SECTIONS_START: u32 = 56;

/// Type tag of a GFF3 field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum FieldType {
    Byte = 0,
    Char = 1,
    Uint16 = 2,
    Sint16 = 3,
    Uint32 = 4,
    Sint32 = 5,
    Uint64 = 6,
    Sint64 = 7,
    Float = 8,
    Double = 9,
    ExoString = 10,
    ResRef = 11,
    LocString = 12,
    Void = 13,
    Struct = 14,
    List = 15,
    Orientation = 16,
    Vector = 17,
    StrRef = 18,
}

impl FieldType {
    fn from_raw(raw: u32) -> Option<Self> {
        use FieldType::*;
        Some(match raw {
            0 => Byte,
            1 => Char,
            2 => Uint16,
            3 => Sint16,
            4 => Uint32,
            5 => Sint32,
            6 => Uint64,
            7 => Sint64,
            8 => Float,
            9 => Double,
            10 => ExoString,
            11 => ResRef,
            12 => LocString,
            13 => Void,
            14 => Struct,
            15 => List,
            16 => Orientation,
            17 => Vector,
            18 => StrRef,
            _ => return None,
        })
    }
}

/// A localized string. Language IDs are the raw values from the file, in
/// file order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocString {
    pub str_ref: u32,
    pub strings: Vec<(u32, String)>,
}

/// Bounds-checked little-endian cursor over the file bytes.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Reader { data, pos }
    }

    fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&end| end <= self.data.len());
        let Some(end) = end else {
            return format_err(format!(
                "GFF3: read of {len} bytes at offset {} is out of bounds",
                self.pos
            ));
        };
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.bytes(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn u32_le(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u32_be(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    fn u64_le(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32_le()?))
    }
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn tag_str(tag: u32) -> String {
    lossy(&tag.to_be_bytes())
}

/// A decoded field value. Struct and list references stay as raw indices
/// and are checked when read, as the C++ loader does.
#[derive(Debug)]
enum FieldValue {
    Byte(u8),
    Char(i8),
    Uint16(u16),
    Sint16(i16),
    Uint32(u32),
    Sint32(i32),
    Uint64(u64),
    Sint64(i64),
    Float(f32),
    Double(f64),
    ExoString(Vec<u8>),
    ResRef(Vec<u8>),
    LocString(LocString),
    StrRef(u32),
    Void(Vec<u8>),
    Struct(u32),
    /// Byte offset into the list-indices section.
    List(u32),
    Orientation([f32; 4]),
    Vector([f32; 3]),
}

impl FieldValue {
    fn field_type(&self) -> FieldType {
        match self {
            FieldValue::Byte(_) => FieldType::Byte,
            FieldValue::Char(_) => FieldType::Char,
            FieldValue::Uint16(_) => FieldType::Uint16,
            FieldValue::Sint16(_) => FieldType::Sint16,
            FieldValue::Uint32(_) => FieldType::Uint32,
            FieldValue::Sint32(_) => FieldType::Sint32,
            FieldValue::Uint64(_) => FieldType::Uint64,
            FieldValue::Sint64(_) => FieldType::Sint64,
            FieldValue::Float(_) => FieldType::Float,
            FieldValue::Double(_) => FieldType::Double,
            FieldValue::ExoString(_) => FieldType::ExoString,
            FieldValue::ResRef(_) => FieldType::ResRef,
            FieldValue::LocString(_) => FieldType::LocString,
            FieldValue::StrRef(_) => FieldType::StrRef,
            FieldValue::Void(_) => FieldType::Void,
            FieldValue::Struct(_) => FieldType::Struct,
            FieldValue::List(_) => FieldType::List,
            FieldValue::Orientation(_) => FieldType::Orientation,
            FieldValue::Vector(_) => FieldType::Vector,
        }
    }

    /// Integer value, zero-extended. Mirrors the C++ getUint().
    fn as_uint(&self) -> Option<u64> {
        Some(match *self {
            FieldValue::Byte(v) => v as u64,
            FieldValue::Char(v) => v as i64 as u64,
            FieldValue::Uint16(v) => v as u64,
            FieldValue::Sint16(v) => v as i64 as u64,
            FieldValue::Uint32(v) | FieldValue::StrRef(v) => v as u64,
            FieldValue::Sint32(v) => v as i64 as u64,
            FieldValue::Uint64(v) => v,
            FieldValue::Sint64(v) => v as u64,
            _ => return None,
        })
    }

    /// Integer value, sign-extended. Mirrors the C++ getSint(), including its
    /// treatment of Byte as signed.
    fn as_sint(&self) -> Option<i64> {
        Some(match *self {
            FieldValue::Byte(v) => v as i8 as i64,
            FieldValue::Char(v) => v as i64,
            FieldValue::Uint16(v) => v as i16 as i64,
            FieldValue::Sint16(v) => v as i64,
            FieldValue::Uint32(v) => v as i32 as i64,
            FieldValue::Sint32(v) => v as i64,
            FieldValue::Uint64(v) => v as i64,
            FieldValue::Sint64(v) => v,
            FieldValue::StrRef(v) => v as i64,
            _ => return None,
        })
    }

    fn as_double(&self) -> Option<f64> {
        match *self {
            FieldValue::Float(v) => Some(v as f64),
            FieldValue::Double(v) => Some(v),
            _ => None,
        }
    }

    /// String form of the value. Mirrors the C++ getString(), including its
    /// conversions of numbers, vectors and orientations. A LocString yields its
    /// first string, as no language table is available here.
    fn as_string(&self) -> Option<String> {
        match self {
            FieldValue::ExoString(b) | FieldValue::ResRef(b) => Some(lossy(b)),
            FieldValue::LocString(ls) => Some(
                ls.strings
                    .first()
                    .map(|(_, s)| s.clone())
                    .unwrap_or_default(),
            ),
            FieldValue::Byte(_)
            | FieldValue::Uint16(_)
            | FieldValue::Uint32(_)
            | FieldValue::Uint64(_)
            | FieldValue::StrRef(_) => self.as_uint().map(|v| v.to_string()),
            FieldValue::Char(_)
            | FieldValue::Sint16(_)
            | FieldValue::Sint32(_)
            | FieldValue::Sint64(_) => self.as_sint().map(|v| v.to_string()),
            FieldValue::Float(v) => Some(v.to_string()),
            FieldValue::Double(v) => Some(v.to_string()),
            FieldValue::Vector(v) => Some(format!("{}/{}/{}", v[0], v[1], v[2])),
            FieldValue::Orientation(v) => Some(format!("{}/{}/{}/{}", v[0], v[1], v[2], v[3])),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct StructData {
    id: u32,
    /// Field names in file order. Duplicates are kept, as in the C++ code.
    names: Vec<String>,
    fields: HashMap<String, FieldValue>,
}

/// A parsed GFF V3.2/V3.3 file.
#[derive(Debug)]
pub struct Gff3 {
    file_type: u32,
    version: u32,
    structs: Vec<StructData>,
    /// Each list is a sequence of indices into `structs`.
    lists: Vec<Vec<usize>>,
    /// Maps the word index of each list (byte offset / 4) to its index in `lists`.
    list_by_word: HashMap<usize, usize>,
}

impl Gff3 {
    /// Parse a GFF3 file of any type.
    pub fn parse(data: &[u8]) -> Result<Gff3> {
        Self::parse_inner(data, ANY_TYPE, false)
    }

    /// Parse a GFF3 file and fail unless its file type is `file_type`
    /// (for example `u32::from_be_bytes(*b"ARE ")`).
    pub fn parse_expecting(data: &[u8], file_type: u32) -> Result<Gff3> {
        Self::parse_inner(data, file_type, false)
    }

    /// Parse a GFF3 from a Neverwinter Nights premium module, repairing the
    /// missing header and shifted offsets.
    pub fn parse_nwn_premium(data: &[u8]) -> Result<Gff3> {
        Self::parse_inner(data, ANY_TYPE, true)
    }

    pub fn file_type(&self) -> u32 {
        self.file_type
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    /// The top-level struct.
    pub fn top(&self) -> Struct<'_> {
        Struct {
            gff: self,
            data: &self.structs[0],
        }
    }

    fn parse_inner(data: &[u8], expected_type: u32, repair_nwn_premium: bool) -> Result<Gff3> {
        let premium = if repair_nwn_premium {
            premium_correction(data)?
        } else {
            None
        };
        let (file_type, version, header_pos, correction) = match premium {
            Some(correction) => (ANY_TYPE, VERSION_32, 0, correction),
            None => {
                let mut r = Reader::new(data, 0);
                (r.u32_be()?, r.u32_be()?, 8, 0)
            }
        };

        if expected_type != ANY_TYPE && file_type != expected_type {
            return format_err(format!(
                "GFF3 has invalid ID (want {}, got {})",
                tag_str(expected_type),
                tag_str(file_type)
            ));
        }
        if version != VERSION_32 && version != VERSION_33 {
            return format_err(format!(
                "Unsupported GFF3 file version {}",
                tag_str(version)
            ));
        }

        let mut header = Header::read(data, header_pos)?;
        for offset in [
            &mut header.struct_offset,
            &mut header.field_offset,
            &mut header.label_offset,
            &mut header.field_data_offset,
            &mut header.field_indices_offset,
            &mut header.list_indices_offset,
        ] {
            *offset = offset.checked_sub(correction).ok_or_else(|| {
                Error::Format(
                    "GFF3 header broken: section offset smaller than offset correction".into(),
                )
            })?;
        }
        let sections = [
            header.struct_offset,
            header.field_offset,
            header.label_offset,
            header.field_data_offset,
            header.field_indices_offset,
            header.list_indices_offset,
        ];
        if sections.iter().any(|&o| o as usize > data.len()) {
            return format_err("GFF3 header broken: section offset points outside stream");
        }

        let structs = load_structs(data, &header)?;
        if structs.is_empty() {
            return format_err("GFF3 has no top-level struct");
        }
        let (lists, list_by_word) = load_lists(data, &header, structs.len())?;

        Ok(Gff3 {
            file_type,
            version,
            structs,
            lists,
            list_by_word,
        })
    }

    fn struct_at(&self, index: usize) -> Option<Struct<'_>> {
        self.structs
            .get(index)
            .map(|data| Struct { gff: self, data })
    }

    fn list_at(&self, byte_offset: u32) -> Result<List<'_>> {
        match self.list_by_word.get(&((byte_offset / 4) as usize)) {
            Some(&index) => Ok(List {
                gff: self,
                indices: self.lists[index].as_slice(),
            }),
            None => format_err(format!("GFF3: no list at offset {byte_offset}")),
        }
    }
}

/// Detects a Neverwinter Nights premium module GFF, which has no type/version
/// prefix and whose section offsets are shifted. Returns the shift if so.
fn premium_correction(data: &[u8]) -> Result<Option<u32>> {
    let mut r = Reader::new(data, 0);
    let first_offset = r.u32_le()?;
    let maybe_version = r.u32_be()?;
    if maybe_version == VERSION_32 || maybe_version == VERSION_33 {
        return Ok(None);
    }
    if (0x30..=0x12F).contains(&first_offset) {
        Ok(Some(first_offset - 0x30))
    } else {
        Ok(None)
    }
}

struct Header {
    struct_offset: u32,
    struct_count: u32,
    field_offset: u32,
    field_count: u32,
    label_offset: u32,
    field_data_offset: u32,
    field_indices_offset: u32,
    field_indices_count: u32,
    list_indices_offset: u32,
    list_indices_count: u32,
}

impl Header {
    fn read(data: &[u8], pos: usize) -> Result<Header> {
        let mut r = Reader::new(data, pos);
        let struct_offset = r.u32_le()?;
        let struct_count = r.u32_le()?;
        let field_offset = r.u32_le()?;
        let field_count = r.u32_le()?;
        let label_offset = r.u32_le()?;
        let _label_count = r.u32_le()?;
        let field_data_offset = r.u32_le()?;
        let _field_data_count = r.u32_le()?;
        let field_indices_offset = r.u32_le()?;
        let field_indices_count = r.u32_le()?;
        let list_indices_offset = r.u32_le()?;
        let list_indices_count = r.u32_le()?;
        Ok(Header {
            struct_offset,
            struct_count,
            field_offset,
            field_count,
            label_offset,
            field_data_offset,
            field_indices_offset,
            field_indices_count,
            list_indices_offset,
            list_indices_count,
        })
    }
}

fn load_structs(data: &[u8], h: &Header) -> Result<Vec<StructData>> {
    (0..h.struct_count as usize)
        .map(|i| load_struct(data, h, h.struct_offset as usize + i * STRUCT_LEN))
        .collect()
}

fn load_struct(data: &[u8], h: &Header, pos: usize) -> Result<StructData> {
    let mut r = Reader::new(data, pos);
    let id = r.u32_le()?;
    let field_index = r.u32_le()?;
    let field_count = r.u32_le()?;

    let mut out = StructData {
        id,
        names: Vec::new(),
        fields: HashMap::default(),
    };
    match field_count {
        0 => {}
        1 => load_field(&mut out, data, h, field_index)?,
        n => {
            // The field indices are a run of 32-bit values; field_index is a byte offset into them.
            if field_index as u64 + n as u64 * 4 > h.field_indices_count as u64 {
                return format_err(format!(
                    "GFF3: field indices out of range ({field_index}/{})",
                    h.field_indices_count
                ));
            }
            let mut indices =
                Reader::new(data, h.field_indices_offset as usize + field_index as usize);
            for _ in 0..n {
                let index = indices.u32_le()?;
                load_field(&mut out, data, h, index)?;
            }
        }
    }
    Ok(out)
}

fn load_field(out: &mut StructData, data: &[u8], h: &Header, index: u32) -> Result<()> {
    if index >= h.field_count {
        return format_err(format!(
            "GFF3: field index out of range ({index}/{})",
            h.field_count
        ));
    }
    let mut r = Reader::new(data, h.field_offset as usize + index as usize * FIELD_LEN);
    let raw_type = r.u32_le()?;
    let label = r.u32_le()?;
    let raw_data = r.u32_le()?;

    let name = read_label(data, h, label)?;
    let value = decode_value(data, h, raw_type, raw_data)?;
    out.names.push(name.clone());
    out.fields.insert(name, value);
    Ok(())
}

fn read_label(data: &[u8], h: &Header, index: u32) -> Result<String> {
    let bytes =
        Reader::new(data, h.label_offset as usize + index as usize * LABEL_LEN).bytes(LABEL_LEN)?;
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Ok(lossy(&bytes[..end]))
}

fn decode_value(data: &[u8], h: &Header, raw_type: u32, raw: u32) -> Result<FieldValue> {
    let Some(field_type) = FieldType::from_raw(raw_type) else {
        return format_err(format!("GFF3: unknown field type {raw_type}"));
    };
    // Simple types live in the 4-byte slot itself. Complex types are at a
    // byte offset into the field-data section.
    let field_data = || Reader::new(data, h.field_data_offset as usize + raw as usize);

    Ok(match field_type {
        FieldType::Byte => FieldValue::Byte(raw as u8),
        FieldType::Char => FieldValue::Char(raw as u8 as i8),
        FieldType::Uint16 => FieldValue::Uint16(raw as u16),
        FieldType::Sint16 => FieldValue::Sint16(raw as u16 as i16),
        FieldType::Uint32 => FieldValue::Uint32(raw),
        FieldType::Sint32 => FieldValue::Sint32(raw as i32),
        FieldType::Float => FieldValue::Float(f32::from_bits(raw)),
        FieldType::Struct => FieldValue::Struct(raw),
        FieldType::List => FieldValue::List(raw),
        FieldType::Uint64 => FieldValue::Uint64(field_data().u64_le()?),
        FieldType::Sint64 => FieldValue::Sint64(field_data().u64_le()? as i64),
        FieldType::Double => FieldValue::Double(f64::from_bits(field_data().u64_le()?)),
        FieldType::StrRef => {
            let mut r = field_data();
            let size = r.u32_le()?;
            if size != 4 {
                return format_err(format!("GFF3: StrRef field with invalid size ({size})"));
            }
            FieldValue::StrRef(r.u32_le()?)
        }
        FieldType::ExoString => {
            let mut r = field_data();
            let len = r.u32_le()? as usize;
            FieldValue::ExoString(r.bytes(len)?.to_vec())
        }
        FieldType::ResRef => {
            let mut r = field_data();
            let len = r.u8()? as usize;
            FieldValue::ResRef(r.bytes(len)?.to_vec())
        }
        FieldType::Void => {
            let mut r = field_data();
            let len = r.u32_le()? as usize;
            FieldValue::Void(r.bytes(len)?.to_vec())
        }
        FieldType::LocString => FieldValue::LocString(read_locstring(&mut field_data())?),
        FieldType::Vector => {
            let mut r = field_data();
            FieldValue::Vector([r.f32()?, r.f32()?, r.f32()?])
        }
        FieldType::Orientation => {
            let mut r = field_data();
            FieldValue::Orientation([r.f32()?, r.f32()?, r.f32()?, r.f32()?])
        }
    })
}

/// Reads a LocString field: a total size, then the StrRef, the string count
/// and (language, length, bytes) per string.
fn read_locstring(r: &mut Reader<'_>) -> Result<LocString> {
    let size = r.u32_le()? as usize;
    let mut body = Reader::new(r.bytes(size)?, 0);
    let str_ref = body.u32_le()?;
    let count = body.u32_le()?;

    let mut strings = Vec::new();
    for _ in 0..count {
        let language = body.u32_le()?;
        let len = body.u32_le()? as usize;
        strings.push((language, lossy(body.bytes(len)?)));
    }
    Ok(LocString { str_ref, strings })
}

/// Lists (each a sequence of struct indices), and a map from the word index of
/// each list's count to its position in the lists.
type ListTable = (Vec<Vec<usize>>, HashMap<usize, usize>);

/// Lists are stored as `[count, index, index, ...]` runs of 32-bit values.
fn load_lists(data: &[u8], h: &Header, struct_count: usize) -> Result<ListTable> {
    let word_count = h.list_indices_count as usize / 4;
    let raw_bytes = Reader::new(data, h.list_indices_offset as usize).bytes(word_count * 4)?;
    let (words, _) = raw_bytes.as_chunks::<4>();
    let raw: Vec<u32> = words.iter().map(|&c| u32::from_le_bytes(c)).collect();

    let mut lists = Vec::new();
    let mut by_word = HashMap::default();
    let mut i = 0;
    while i < raw.len() {
        let count = raw[i] as usize;
        let end = i + 1 + count;
        if end > raw.len() {
            return format_err("GFF3: list indices broken");
        }
        let mut elements = Vec::with_capacity(count);
        for &s in &raw[i + 1..end] {
            if s as usize >= struct_count {
                return format_err(format!(
                    "GFF3: list struct index out of range ({s} >= {struct_count})"
                ));
            }
            elements.push(s as usize);
        }
        by_word.insert(i, lists.len());
        lists.push(elements);
        i = end;
    }
    Ok((lists, by_word))
}

fn mismatch<T>(label: &str, want: &str) -> Result<T> {
    format_err(format!("GFF3: field '{label}' is not {want}"))
}

fn missing(label: &str) -> Error {
    Error::NotFound(format!("GFF3: no field '{label}'"))
}

/// A struct within a GFF3, borrowed from its file.
#[derive(Clone, Copy)]
pub struct Struct<'a> {
    gff: &'a Gff3,
    data: &'a StructData,
}

impl<'a> Struct<'a> {
    pub fn id(&self) -> u32 {
        self.data.id
    }

    pub fn field_count(&self) -> usize {
        self.data.fields.len()
    }

    pub fn has_field(&self, label: &str) -> bool {
        self.data.fields.contains_key(label)
    }

    /// Field names in file order.
    pub fn field_names(&self) -> &'a [String] {
        let data = self.data;
        data.names.as_slice()
    }

    /// The field's type, or `None` if there is no such field.
    pub fn field_type(&self, label: &str) -> Option<FieldType> {
        self.value(label).map(FieldValue::field_type)
    }

    fn value(&self, label: &str) -> Option<&'a FieldValue> {
        let data = self.data;
        data.fields.get(label)
    }

    /// Looks up a field. `Ok(None)` if absent, `Err` if present with another type.
    fn get_with<T>(
        &self,
        label: &str,
        want: &str,
        f: impl FnOnce(&FieldValue) -> Option<T>,
    ) -> Result<Option<T>> {
        match self.value(label) {
            None => Ok(None),
            Some(v) => match f(v) {
                Some(t) => Ok(Some(t)),
                None => mismatch(label, want),
            },
        }
    }

    pub fn get_char(&self, label: &str) -> Result<Option<i8>> {
        self.get_with(label, "a char", |v| match *v {
            FieldValue::Char(c) => Some(c),
            _ => None,
        })
    }

    pub fn get_char_or(&self, label: &str, default: i8) -> Result<i8> {
        Ok(self.get_char(label)?.unwrap_or(default))
    }

    pub fn get_uint(&self, label: &str) -> Result<Option<u64>> {
        self.get_with(label, "an integer", FieldValue::as_uint)
    }

    pub fn get_uint_or(&self, label: &str, default: u64) -> Result<u64> {
        Ok(self.get_uint(label)?.unwrap_or(default))
    }

    pub fn get_sint(&self, label: &str) -> Result<Option<i64>> {
        self.get_with(label, "an integer", FieldValue::as_sint)
    }

    pub fn get_sint_or(&self, label: &str, default: i64) -> Result<i64> {
        Ok(self.get_sint(label)?.unwrap_or(default))
    }

    pub fn get_bool(&self, label: &str) -> Result<Option<bool>> {
        self.get_with(label, "an integer", |v| v.as_uint().map(|u| u != 0))
    }

    pub fn get_bool_or(&self, label: &str, default: bool) -> Result<bool> {
        Ok(self.get_bool(label)?.unwrap_or(default))
    }

    pub fn get_double(&self, label: &str) -> Result<Option<f64>> {
        self.get_with(label, "a float or double", FieldValue::as_double)
    }

    pub fn get_double_or(&self, label: &str, default: f64) -> Result<f64> {
        Ok(self.get_double(label)?.unwrap_or(default))
    }

    pub fn get_string(&self, label: &str) -> Result<Option<String>> {
        self.get_with(label, "string-like", FieldValue::as_string)
    }

    pub fn get_string_or(&self, label: &str, default: &str) -> Result<String> {
        Ok(self
            .get_string(label)?
            .unwrap_or_else(|| default.to_owned()))
    }

    /// `None` if the field is absent or not a LocString.
    pub fn get_locstring(&self, label: &str) -> Option<&'a LocString> {
        match self.value(label)? {
            FieldValue::LocString(ls) => Some(ls),
            _ => None,
        }
    }

    pub fn get_vector(&self, label: &str) -> Result<Option<[f32; 3]>> {
        self.get_with(label, "a vector", |v| match *v {
            FieldValue::Vector(x) => Some(x),
            _ => None,
        })
    }

    pub fn get_orientation(&self, label: &str) -> Result<Option<[f32; 4]>> {
        self.get_with(label, "an orientation", |v| match *v {
            FieldValue::Orientation(x) => Some(x),
            _ => None,
        })
    }

    /// Raw bytes of a Void, ExoString or ResRef field.
    pub fn get_data(&self, label: &str) -> Result<Option<&'a [u8]>> {
        match self.value(label) {
            None => Ok(None),
            Some(FieldValue::Void(b) | FieldValue::ExoString(b) | FieldValue::ResRef(b)) => {
                Ok(Some(b.as_slice()))
            }
            Some(_) => mismatch(label, "a data field"),
        }
    }

    /// A nested struct field.
    pub fn strukt(&self, label: &str) -> Result<Struct<'a>> {
        match self.value(label) {
            None => Err(missing(label)),
            Some(FieldValue::Struct(index)) => {
                let gff = self.gff;
                match gff.struct_at(*index as usize) {
                    Some(s) => Ok(s),
                    None => format_err(format!("GFF3: struct index out of range ({index})")),
                }
            }
            Some(_) => mismatch(label, "a struct"),
        }
    }

    /// A list-of-structs field.
    pub fn list(&self, label: &str) -> Result<List<'a>> {
        match self.value(label) {
            None => Err(missing(label)),
            Some(FieldValue::List(offset)) => {
                let gff = self.gff;
                gff.list_at(*offset)
            }
            Some(_) => mismatch(label, "a list"),
        }
    }
}

/// A list of structs, borrowed from its file.
#[derive(Clone, Copy)]
pub struct List<'a> {
    gff: &'a Gff3,
    indices: &'a [usize],
}

impl<'a> List<'a> {
    pub fn len(&self) -> usize {
        self.indices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<Struct<'a>> {
        let gff = self.gff;
        self.indices.get(index).and_then(|&s| gff.struct_at(s))
    }

    pub fn iter(&self) -> impl Iterator<Item = Struct<'a>> + 'a {
        let (gff, indices) = (self.gff, self.indices);
        indices.iter().filter_map(move |&s| gff.struct_at(s))
    }
}

// --- Writer ---

/// Builds a GFF3 file. Add fields through [`Gff3Writer::top`], then call
/// [`Gff3Writer::to_bytes`].
#[derive(Debug)]
pub struct Gff3Writer {
    file_type: u32,
    version: u32,
    top: StructBuilder,
}

impl Gff3Writer {
    pub fn new(file_type: u32, version: u32) -> Self {
        Gff3Writer {
            file_type,
            version,
            top: StructBuilder::new(ANY_TYPE),
        }
    }

    /// The top-level struct.
    pub fn top(&mut self) -> &mut StructBuilder {
        &mut self.top
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut emitter = Emitter::default();
        emitter.emit_struct(&self.top);
        emitter.finish(self.file_type, self.version)
    }
}

/// A struct under construction: an ID and its fields, in insertion order.
#[derive(Debug)]
pub struct StructBuilder {
    id: u32,
    fields: Vec<(String, WriterValue)>,
}

/// A list under construction.
#[derive(Debug, Default)]
pub struct ListBuilder {
    elements: Vec<StructBuilder>,
}

#[derive(Debug)]
enum WriterValue {
    Byte(u8),
    Char(i8),
    Uint16(u16),
    Sint16(i16),
    Uint32(u32),
    Sint32(i32),
    Uint64(u64),
    Sint64(i64),
    Float(f32),
    Double(f64),
    StrRef(u32),
    ExoString(Vec<u8>),
    ResRef(Vec<u8>),
    Void(Vec<u8>),
    Vector([f32; 3]),
    Orientation([f32; 4]),
    LocString(LocString),
    Struct(StructBuilder),
    List(ListBuilder),
}

impl WriterValue {
    fn field_type(&self) -> FieldType {
        match self {
            WriterValue::Byte(_) => FieldType::Byte,
            WriterValue::Char(_) => FieldType::Char,
            WriterValue::Uint16(_) => FieldType::Uint16,
            WriterValue::Sint16(_) => FieldType::Sint16,
            WriterValue::Uint32(_) => FieldType::Uint32,
            WriterValue::Sint32(_) => FieldType::Sint32,
            WriterValue::Uint64(_) => FieldType::Uint64,
            WriterValue::Sint64(_) => FieldType::Sint64,
            WriterValue::Float(_) => FieldType::Float,
            WriterValue::Double(_) => FieldType::Double,
            WriterValue::StrRef(_) => FieldType::StrRef,
            WriterValue::ExoString(_) => FieldType::ExoString,
            WriterValue::ResRef(_) => FieldType::ResRef,
            WriterValue::Void(_) => FieldType::Void,
            WriterValue::Vector(_) => FieldType::Vector,
            WriterValue::Orientation(_) => FieldType::Orientation,
            WriterValue::LocString(_) => FieldType::LocString,
            WriterValue::Struct(_) => FieldType::Struct,
            WriterValue::List(_) => FieldType::List,
        }
    }

    /// How a scalar value is stored. Structs and lists are placed by the emitter.
    fn payload(&self) -> Payload {
        match self {
            WriterValue::Byte(v) => Payload::Inline(u32::from(*v)),
            WriterValue::Char(v) => Payload::Inline(i32::from(*v) as u32),
            WriterValue::Uint16(v) => Payload::Inline(u32::from(*v)),
            WriterValue::Sint16(v) => Payload::Inline(i32::from(*v) as u32),
            WriterValue::Uint32(v) => Payload::Inline(*v),
            WriterValue::Sint32(v) => Payload::Inline(*v as u32),
            WriterValue::Float(v) => Payload::Inline(v.to_bits()),
            WriterValue::Uint64(v) => Payload::Data(v.to_le_bytes().to_vec()),
            WriterValue::Sint64(v) => Payload::Data(v.to_le_bytes().to_vec()),
            WriterValue::Double(v) => Payload::Data(v.to_le_bytes().to_vec()),
            WriterValue::StrRef(v) => {
                let mut out = Vec::new();
                put_u32(&mut out, 4);
                put_u32(&mut out, *v);
                Payload::Data(out)
            }
            WriterValue::ExoString(bytes) | WriterValue::Void(bytes) => {
                Payload::Data(with_len(bytes))
            }
            WriterValue::ResRef(bytes) => {
                // Like the C++ writer, a ResRef is limited to 255 bytes.
                let n = bytes.len().min(255);
                let mut out = vec![n as u8];
                out.extend_from_slice(&bytes[..n]);
                Payload::Data(out)
            }
            WriterValue::Vector(v) => Payload::Data(floats(v)),
            WriterValue::Orientation(v) => Payload::Data(floats(v)),
            WriterValue::LocString(ls) => Payload::Data(encode_locstring(ls)),
            WriterValue::Struct(_) | WriterValue::List(_) => unreachable!("placed by the emitter"),
        }
    }
}

impl StructBuilder {
    fn new(id: u32) -> Self {
        StructBuilder {
            id,
            fields: Vec::new(),
        }
    }

    fn push(&mut self, label: &str, value: WriterValue) {
        self.fields.push((label.to_owned(), value));
    }

    pub fn add_byte(&mut self, label: &str, value: u8) {
        self.push(label, WriterValue::Byte(value));
    }

    pub fn add_char(&mut self, label: &str, value: i8) {
        self.push(label, WriterValue::Char(value));
    }

    pub fn add_uint16(&mut self, label: &str, value: u16) {
        self.push(label, WriterValue::Uint16(value));
    }

    pub fn add_sint16(&mut self, label: &str, value: i16) {
        self.push(label, WriterValue::Sint16(value));
    }

    pub fn add_uint32(&mut self, label: &str, value: u32) {
        self.push(label, WriterValue::Uint32(value));
    }

    pub fn add_sint32(&mut self, label: &str, value: i32) {
        self.push(label, WriterValue::Sint32(value));
    }

    pub fn add_uint64(&mut self, label: &str, value: u64) {
        self.push(label, WriterValue::Uint64(value));
    }

    pub fn add_sint64(&mut self, label: &str, value: i64) {
        self.push(label, WriterValue::Sint64(value));
    }

    pub fn add_float(&mut self, label: &str, value: f32) {
        self.push(label, WriterValue::Float(value));
    }

    pub fn add_double(&mut self, label: &str, value: f64) {
        self.push(label, WriterValue::Double(value));
    }

    pub fn add_strref(&mut self, label: &str, value: u32) {
        self.push(label, WriterValue::StrRef(value));
    }

    pub fn add_exostring(&mut self, label: &str, value: &str) {
        self.push(label, WriterValue::ExoString(value.as_bytes().to_vec()));
    }

    /// Stored truncated to 255 bytes.
    pub fn add_resref(&mut self, label: &str, value: &str) {
        self.push(label, WriterValue::ResRef(value.as_bytes().to_vec()));
    }

    pub fn add_void(&mut self, label: &str, value: &[u8]) {
        self.push(label, WriterValue::Void(value.to_vec()));
    }

    pub fn add_vector(&mut self, label: &str, value: [f32; 3]) {
        self.push(label, WriterValue::Vector(value));
    }

    pub fn add_orientation(&mut self, label: &str, value: [f32; 4]) {
        self.push(label, WriterValue::Orientation(value));
    }

    pub fn add_locstring(&mut self, label: &str, value: &LocString) {
        self.push(label, WriterValue::LocString(value.clone()));
    }

    /// Adds a nested struct and returns it for filling.
    pub fn add_struct(&mut self, label: &str, id: u32) -> &mut StructBuilder {
        self.push(label, WriterValue::Struct(StructBuilder::new(id)));
        match self.fields.last_mut() {
            Some((_, WriterValue::Struct(child))) => child,
            _ => unreachable!("struct was just pushed"),
        }
    }

    /// Adds a list and returns it for filling.
    pub fn add_list(&mut self, label: &str) -> &mut ListBuilder {
        self.push(label, WriterValue::List(ListBuilder::default()));
        match self.fields.last_mut() {
            Some((_, WriterValue::List(list))) => list,
            _ => unreachable!("list was just pushed"),
        }
    }
}

impl ListBuilder {
    /// Appends a struct with the given ID and returns it for filling.
    pub fn add_struct(&mut self, id: u32) -> &mut StructBuilder {
        self.elements.push(StructBuilder::new(id));
        self.elements.last_mut().expect("struct was just pushed")
    }
}

/// How a field's value is stored in the file.
enum Payload {
    /// Stored in the field's 4-byte slot.
    Inline(u32),
    /// Index into the emitter's lists; resolved to a byte offset on output.
    List(usize),
    /// Appended to the field-data section.
    Data(Vec<u8>),
}

struct EmitStruct {
    id: u32,
    first_field: usize,
    field_count: usize,
}

struct EmitField {
    field_type: FieldType,
    label: u32,
    payload: Payload,
}

/// Flattens the builder tree into the GFF3 sections. Structs are numbered in
/// pre-order, so the top-level struct is 0, and each struct's fields are
/// contiguous in the field table.
#[derive(Default)]
struct Emitter {
    structs: Vec<EmitStruct>,
    fields: Vec<EmitField>,
    labels: Vec<String>,
    label_ids: HashMap<String, u32>,
    lists: Vec<Vec<usize>>,
}

impl Emitter {
    fn emit_struct(&mut self, s: &StructBuilder) -> usize {
        let index = self.structs.len();
        let first = self.fields.len();
        self.structs.push(EmitStruct {
            id: s.id,
            first_field: first,
            field_count: s.fields.len(),
        });

        for (label, value) in &s.fields {
            let label = self.label_id(label);
            self.fields.push(EmitField {
                field_type: value.field_type(),
                label,
                payload: Payload::Inline(0),
            });
        }
        for (offset, (_, value)) in s.fields.iter().enumerate() {
            let payload = match value {
                WriterValue::Struct(child) => Payload::Inline(self.emit_struct(child) as u32),
                WriterValue::List(list) => Payload::List(self.emit_list(list)),
                other => other.payload(),
            };
            self.fields[first + offset].payload = payload;
        }
        index
    }

    fn emit_list(&mut self, list: &ListBuilder) -> usize {
        let index = self.lists.len();
        self.lists.push(Vec::new());
        let elements: Vec<usize> = list.elements.iter().map(|s| self.emit_struct(s)).collect();
        self.lists[index] = elements;
        index
    }

    fn label_id(&mut self, label: &str) -> u32 {
        if let Some(&id) = self.label_ids.get(label) {
            return id;
        }
        let id = self.labels.len() as u32;
        self.labels.push(label.to_owned());
        self.label_ids.insert(label.to_owned(), id);
        id
    }

    fn finish(self, file_type: u32, version: u32) -> Vec<u8> {
        let struct_offset = SECTIONS_START;
        let struct_count = self.structs.len() as u32;
        let field_offset = struct_offset + struct_count * STRUCT_LEN as u32;
        let field_count = self.fields.len() as u32;
        let label_offset = field_offset + field_count * FIELD_LEN as u32;
        let label_count = self.labels.len() as u32;
        let field_data_offset = label_offset + label_count * LABEL_LEN as u32;

        // List section: each list is a count followed by its struct indices.
        let mut list_offsets = Vec::with_capacity(self.lists.len());
        let mut list_words = 0u32;
        for list in &self.lists {
            list_offsets.push(list_words * 4);
            list_words += 1 + list.len() as u32;
        }
        let list_indices_count = list_words * 4;

        // Field values: scalars are inline, complex values go to the field data.
        let mut field_data = Vec::new();
        let mut values = Vec::with_capacity(self.fields.len());
        for field in &self.fields {
            values.push(match &field.payload {
                Payload::Inline(v) => *v,
                Payload::List(index) => list_offsets[*index],
                Payload::Data(bytes) => {
                    let offset = field_data.len() as u32;
                    field_data.extend_from_slice(bytes);
                    offset
                }
            });
        }
        let field_data_count = field_data.len() as u32;

        // Field indices: a struct with several fields points at a run of field indices.
        let field_indices_offset = field_data_offset + field_data_count;
        let mut field_indices: Vec<u32> = Vec::new();
        let mut struct_field_refs = Vec::with_capacity(self.structs.len());
        for s in &self.structs {
            struct_field_refs.push(match s.field_count {
                0 => 0,
                1 => s.first_field as u32,
                n => {
                    let offset = field_indices.len() as u32 * 4;
                    field_indices.extend((s.first_field..s.first_field + n).map(|i| i as u32));
                    offset
                }
            });
        }
        let field_indices_count = field_indices.len() as u32 * 4;
        let list_indices_offset = field_indices_offset + field_indices_count;

        let mut out = Vec::new();
        out.extend_from_slice(&file_type.to_be_bytes());
        out.extend_from_slice(&version.to_be_bytes());
        let header = [
            struct_offset,
            struct_count,
            field_offset,
            field_count,
            label_offset,
            label_count,
            field_data_offset,
            field_data_count,
            field_indices_offset,
            field_indices_count,
            list_indices_offset,
            list_indices_count,
        ];
        for word in header {
            put_u32(&mut out, word);
        }
        for (s, field_ref) in self.structs.iter().zip(struct_field_refs) {
            put_u32(&mut out, s.id);
            put_u32(&mut out, field_ref);
            put_u32(&mut out, s.field_count as u32);
        }
        for (field, value) in self.fields.iter().zip(values) {
            put_u32(&mut out, field.field_type as u32);
            put_u32(&mut out, field.label);
            put_u32(&mut out, value);
        }
        for label in &self.labels {
            let bytes = label.as_bytes();
            let n = bytes.len().min(LABEL_LEN);
            out.extend_from_slice(&bytes[..n]);
            out.resize(out.len() + LABEL_LEN - n, 0);
        }
        out.extend_from_slice(&field_data);
        for index in field_indices {
            put_u32(&mut out, index);
        }
        for list in &self.lists {
            put_u32(&mut out, list.len() as u32);
            for &s in list {
                put_u32(&mut out, s as u32);
            }
        }
        out
    }
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// A u32 length followed by the bytes.
fn with_len(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + bytes.len());
    put_u32(&mut out, bytes.len() as u32);
    out.extend_from_slice(bytes);
    out
}

fn floats(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// Inverse of `read_locstring`, including its leading total size.
fn encode_locstring(ls: &LocString) -> Vec<u8> {
    let mut body = Vec::new();
    put_u32(&mut body, ls.str_ref);
    put_u32(&mut body, ls.strings.len() as u32);
    for (language, s) in &ls.strings {
        put_u32(&mut body, *language);
        put_u32(&mut body, s.len() as u32);
        body.extend_from_slice(s.as_bytes());
    }
    with_len(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GFF: u32 = u32::from_be_bytes(*b"GFF ");
    const NOPE: u32 = u32::from_be_bytes(*b"NOPE");
    const LANG_ENGLISH: u32 = 0;
    const LANG_GERMAN: u32 = 2;

    // Fixtures, generated from the byte arrays in tests/aurora/gff3file.cpp.
    const SINGLE_STRUCT: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x33, 0x2E, 0x32, 0x38, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x44, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00, 0x10, 0x01, 0x00, 0x00, 0x11, 0x00,
        0x00, 0x00, 0x20, 0x02, 0x00, 0x00, 0x71, 0x00, 0x00, 0x00, 0x91, 0x02, 0x00, 0x00, 0x44,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x17, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x17, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x78, 0x00,
        0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0xE8, 0xFF, 0xFF, 0xFF, 0x04, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x19, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00,
        0x00, 0xE7, 0xFF, 0xFF, 0xFF, 0x06, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x08,
        0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0xBC, 0x41, 0x09, 0x00, 0x00, 0x00,
        0x09, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00,
        0x00, 0x18, 0x00, 0x00, 0x00, 0x0B, 0x00, 0x00, 0x00, 0x0B, 0x00, 0x00, 0x00, 0x22, 0x00,
        0x00, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x29, 0x00, 0x00, 0x00, 0x0D,
        0x00, 0x00, 0x00, 0x0D, 0x00, 0x00, 0x00, 0x43, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00,
        0x0E, 0x00, 0x00, 0x00, 0x4D, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00,
        0x00, 0x5D, 0x00, 0x00, 0x00, 0x12, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x69, 0x00,
        0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x42, 0x79, 0x74, 0x65, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x43, 0x68, 0x61, 0x72, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x55, 0x69, 0x6E, 0x74, 0x31, 0x36,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x53, 0x69, 0x6E, 0x74, 0x31,
        0x36, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x55, 0x69, 0x6E, 0x74,
        0x33, 0x32, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x53, 0x69, 0x6E,
        0x74, 0x33, 0x32, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x55, 0x69,
        0x6E, 0x74, 0x36, 0x34, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x53,
        0x69, 0x6E, 0x74, 0x36, 0x34, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64,
        0x46, 0x6C, 0x6F, 0x61, 0x74, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C,
        0x64, 0x44, 0x6F, 0x75, 0x62, 0x6C, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65,
        0x6C, 0x64, 0x45, 0x78, 0x6F, 0x53, 0x74, 0x72, 0x69, 0x6E, 0x67, 0x00, 0x00, 0x46, 0x69,
        0x65, 0x6C, 0x64, 0x52, 0x65, 0x73, 0x52, 0x65, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
        0x69, 0x65, 0x6C, 0x64, 0x4C, 0x6F, 0x63, 0x53, 0x74, 0x72, 0x69, 0x6E, 0x67, 0x00, 0x00,
        0x46, 0x69, 0x65, 0x6C, 0x64, 0x56, 0x6F, 0x69, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x4F, 0x72, 0x69, 0x65, 0x6E, 0x74, 0x61, 0x74, 0x69,
        0x6F, 0x6E, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x56, 0x65, 0x63, 0x74, 0x6F, 0x72, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x53, 0x74, 0x72, 0x52, 0x65, 0x66, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x2A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xD6, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x9A, 0x99, 0x99, 0x99, 0x99, 0x99, 0x39, 0x40, 0x06, 0x00,
        0x00, 0x00, 0x46, 0x6F, 0x6F, 0x62, 0x61, 0x72, 0x06, 0x42, 0x61, 0x72, 0x66, 0x6F, 0x6F,
        0x16, 0x00, 0x00, 0x00, 0x33, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x06, 0x00, 0x00, 0x00, 0x51, 0x75, 0x75, 0x75, 0x75, 0x78, 0x06, 0x00, 0x00, 0x00,
        0x21, 0x44, 0x41, 0x54, 0x41, 0x21, 0x66, 0x66, 0x28, 0x42, 0xCD, 0xCC, 0x28, 0x42, 0x33,
        0x33, 0x29, 0x42, 0x9A, 0x99, 0x29, 0x42, 0x66, 0x66, 0x2C, 0x42, 0xCD, 0xCC, 0x2C, 0x42,
        0x33, 0x33, 0x2D, 0x42, 0x04, 0x00, 0x00, 0x00, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x04, 0x00,
        0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x08,
        0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x0B, 0x00, 0x00, 0x00,
        0x0C, 0x00, 0x00, 0x00, 0x0D, 0x00, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00,
        0x00, 0x10, 0x00, 0x00, 0x00,
    ];

    const PREMIUM: &[u8] = &[
        0x48, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x54, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00,
        0x00, 0x20, 0x01, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00, 0x30, 0x02, 0x00, 0x00, 0x71, 0x00,
        0x00, 0x00, 0xA1, 0x02, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x17, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x17, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x78, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x00,
        0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0xE8,
        0xFF, 0xFF, 0xFF, 0x04, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x19, 0x00, 0x00, 0x00,
        0x05, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0xE7, 0xFF, 0xFF, 0xFF, 0x06, 0x00, 0x00,
        0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x07, 0x00,
        0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00,
        0x00, 0xBC, 0x41, 0x09, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00,
        0x0A, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x0B, 0x00, 0x00,
        0x00, 0x0B, 0x00, 0x00, 0x00, 0x22, 0x00, 0x00, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x0C, 0x00,
        0x00, 0x00, 0x29, 0x00, 0x00, 0x00, 0x0D, 0x00, 0x00, 0x00, 0x0D, 0x00, 0x00, 0x00, 0x43,
        0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x00, 0x4D, 0x00, 0x00, 0x00,
        0x11, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x5D, 0x00, 0x00, 0x00, 0x12, 0x00, 0x00,
        0x00, 0x10, 0x00, 0x00, 0x00, 0x69, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x42,
        0x79, 0x74, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64,
        0x43, 0x68, 0x61, 0x72, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C,
        0x64, 0x55, 0x69, 0x6E, 0x74, 0x31, 0x36, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65,
        0x6C, 0x64, 0x53, 0x69, 0x6E, 0x74, 0x31, 0x36, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69,
        0x65, 0x6C, 0x64, 0x55, 0x69, 0x6E, 0x74, 0x33, 0x32, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
        0x69, 0x65, 0x6C, 0x64, 0x53, 0x69, 0x6E, 0x74, 0x33, 0x32, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x46, 0x69, 0x65, 0x6C, 0x64, 0x55, 0x69, 0x6E, 0x74, 0x36, 0x34, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x53, 0x69, 0x6E, 0x74, 0x36, 0x34, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x46, 0x6C, 0x6F, 0x61, 0x74, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x44, 0x6F, 0x75, 0x62, 0x6C, 0x65, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x45, 0x78, 0x6F, 0x53, 0x74, 0x72,
        0x69, 0x6E, 0x67, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x52, 0x65, 0x73, 0x52, 0x65,
        0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x4C, 0x6F, 0x63, 0x53,
        0x74, 0x72, 0x69, 0x6E, 0x67, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x56, 0x6F, 0x69,
        0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x4F, 0x72,
        0x69, 0x65, 0x6E, 0x74, 0x61, 0x74, 0x69, 0x6F, 0x6E, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x56,
        0x65, 0x63, 0x74, 0x6F, 0x72, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64,
        0x53, 0x74, 0x72, 0x52, 0x65, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2A, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0xD6, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x9A, 0x99, 0x99,
        0x99, 0x99, 0x99, 0x39, 0x40, 0x06, 0x00, 0x00, 0x00, 0x46, 0x6F, 0x6F, 0x62, 0x61, 0x72,
        0x06, 0x42, 0x61, 0x72, 0x66, 0x6F, 0x6F, 0x16, 0x00, 0x00, 0x00, 0x33, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x51, 0x75, 0x75,
        0x75, 0x75, 0x78, 0x06, 0x00, 0x00, 0x00, 0x21, 0x44, 0x41, 0x54, 0x41, 0x21, 0x66, 0x66,
        0x28, 0x42, 0xCD, 0xCC, 0x28, 0x42, 0x33, 0x33, 0x29, 0x42, 0x9A, 0x99, 0x29, 0x42, 0x66,
        0x66, 0x2C, 0x42, 0xCD, 0xCC, 0x2C, 0x42, 0x33, 0x33, 0x2D, 0x42, 0x04, 0x00, 0x00, 0x00,
        0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00,
        0x00, 0x03, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x06, 0x00,
        0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x0A,
        0x00, 0x00, 0x00, 0x0B, 0x00, 0x00, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x0D, 0x00, 0x00, 0x00,
        0x0E, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00,
    ];

    const STRUCTS: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x33, 0x2E, 0x32, 0x38, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x00, 0x5C, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x98, 0x00, 0x00, 0x00, 0x02, 0x00,
        0x00, 0x00, 0xB8, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xB8, 0x00, 0x00, 0x00, 0x10,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x17, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00,
        0x00, 0x02, 0x00, 0x00, 0x00, 0x19, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x0E,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x02, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x22, 0x00,
        0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x55, 0x69, 0x6E, 0x74, 0x33, 0x32, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x53, 0x74, 0x72, 0x75, 0x63, 0x74, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00,
        0x00, 0x03, 0x00, 0x00, 0x00,
    ];

    const LISTS: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x33, 0x2E, 0x32, 0x38, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00,
        0x00, 0xB0, 0x00, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x00, 0x58, 0x01, 0x00, 0x00, 0x02, 0x00,
        0x00, 0x00, 0x78, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x78, 0x01, 0x00, 0x00, 0x20,
        0x00, 0x00, 0x00, 0x98, 0x01, 0x00, 0x00, 0x34, 0x00, 0x00, 0x00, 0x17, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00,
        0x00, 0x02, 0x00, 0x00, 0x00, 0x19, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x02, 0x00,
        0x00, 0x00, 0x1A, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x1B,
        0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x1C, 0x00, 0x00, 0x00,
        0x09, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x1D, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x1E, 0x00, 0x00, 0x00, 0x0B, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x1F, 0x00, 0x00, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x20,
        0x00, 0x00, 0x00, 0x0D, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00,
        0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x04,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x22, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x1C, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x23, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x28, 0x00,
        0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x24, 0x00, 0x00, 0x00, 0x04,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x25, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x26, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x27, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x28, 0x00,
        0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x29, 0x00, 0x00, 0x00, 0x46,
        0x69, 0x65, 0x6C, 0x64, 0x55, 0x69, 0x6E, 0x74, 0x33, 0x32, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x46, 0x69, 0x65, 0x6C, 0x64, 0x4C, 0x69, 0x73, 0x74, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x03, 0x00,
        0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x07,
        0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
        0x03, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00,
        0x00, 0x02, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x02, 0x00,
        0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00,
    ];

    const V33: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x33, 0x2E, 0x33, 0x38, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x44, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x50, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x60, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x17, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x20, 0x00, 0x00, 0x00, 0x46, 0x69, 0x65, 0x6C, 0x64, 0x55, 0x69, 0x6E, 0x74, 0x33,
        0x32, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    const FIELD_NAMES_SINGLE: [&str; 17] = [
        "FieldByte",
        "FieldChar",
        "FieldUint16",
        "FieldSint16",
        "FieldUint32",
        "FieldSint32",
        "FieldUint64",
        "FieldSint64",
        "FieldFloat",
        "FieldDouble",
        "FieldExoString",
        "FieldResRef",
        "FieldLocString",
        "FieldVoid",
        "FieldOrientation",
        "FieldVector",
        "FieldStrRef",
    ];

    const FIELD_TYPES_SINGLE: [FieldType; 17] = [
        FieldType::Byte,
        FieldType::Char,
        FieldType::Uint16,
        FieldType::Sint16,
        FieldType::Uint32,
        FieldType::Sint32,
        FieldType::Uint64,
        FieldType::Sint64,
        FieldType::Float,
        FieldType::Double,
        FieldType::ExoString,
        FieldType::ResRef,
        FieldType::LocString,
        FieldType::Void,
        FieldType::Orientation,
        FieldType::Vector,
        FieldType::StrRef,
    ];

    fn single() -> Gff3 {
        Gff3::parse(SINGLE_STRUCT).unwrap()
    }

    // --- Reader: single struct ---

    #[test]
    fn file_type() {
        let gff = single();
        assert_eq!(gff.file_type(), GFF);
        assert_eq!(gff.version(), VERSION_32);
    }

    #[test]
    fn enforce_type() {
        assert!(Gff3::parse_expecting(SINGLE_STRUCT, GFF).is_ok());
        assert!(Gff3::parse_expecting(SINGLE_STRUCT, NOPE).is_err());
    }

    #[test]
    fn struct_id() {
        assert_eq!(single().top().id(), 23);
    }

    #[test]
    fn field_count() {
        assert_eq!(single().top().field_count(), FIELD_NAMES_SINGLE.len());
    }

    #[test]
    fn has_field() {
        let gff = single();
        let top = gff.top();
        for name in FIELD_NAMES_SINGLE {
            assert!(top.has_field(name), "{name}");
        }
        assert!(!top.has_field("Nope"));
    }

    #[test]
    fn field_names() {
        let gff = single();
        let names: Vec<&str> = gff.top().field_names().iter().map(String::as_str).collect();
        assert_eq!(names, FIELD_NAMES_SINGLE);
    }

    #[test]
    fn field_type() {
        let gff = single();
        let top = gff.top();
        for (name, ty) in FIELD_NAMES_SINGLE.iter().zip(FIELD_TYPES_SINGLE) {
            assert_eq!(top.field_type(name), Some(ty), "{name}");
        }
    }

    #[test]
    fn get_char() {
        let gff = single();
        let top = gff.top();
        assert_eq!(top.get_char("FieldChar").unwrap(), Some(b'x' as i8));
        assert_eq!(top.get_char_or("Nope", 99).unwrap(), 99);
        assert!(top.get_char("FieldLocString").is_err());
    }

    #[test]
    fn get_uint() {
        let gff = single();
        let top = gff.top();
        assert_eq!(top.get_uint("FieldByte").unwrap(), Some(23));
        assert_eq!(top.get_uint("FieldUint16").unwrap(), Some(24));
        assert_eq!(top.get_uint("FieldUint32").unwrap(), Some(25));
        assert_eq!(top.get_uint("FieldUint64").unwrap(), Some(42));
        assert_eq!(top.get_uint("FieldStrRef").unwrap(), Some(101));
        assert_eq!(top.get_uint("FieldChar").unwrap(), Some(120));
        assert_eq!(top.get_uint("FieldSint16").unwrap(), Some((-24i64) as u64));
        assert_eq!(top.get_uint("FieldSint32").unwrap(), Some((-25i64) as u64));
        assert_eq!(top.get_uint("FieldSint64").unwrap(), Some((-42i64) as u64));
        assert_eq!(top.get_uint_or("Nope", 99).unwrap(), 99);
        assert!(top.get_uint("FieldLocString").is_err());
    }

    #[test]
    fn get_sint() {
        let gff = single();
        let top = gff.top();
        assert_eq!(top.get_sint("FieldByte").unwrap(), Some(23));
        assert_eq!(top.get_sint("FieldUint16").unwrap(), Some(24));
        assert_eq!(top.get_sint("FieldUint32").unwrap(), Some(25));
        assert_eq!(top.get_sint("FieldUint64").unwrap(), Some(42));
        assert_eq!(top.get_sint("FieldStrRef").unwrap(), Some(101));
        assert_eq!(top.get_sint("FieldChar").unwrap(), Some(120));
        assert_eq!(top.get_sint("FieldSint16").unwrap(), Some(-24));
        assert_eq!(top.get_sint("FieldSint32").unwrap(), Some(-25));
        assert_eq!(top.get_sint("FieldSint64").unwrap(), Some(-42));
        assert_eq!(top.get_sint_or("Nope", 99).unwrap(), 99);
        assert!(top.get_sint("FieldLocString").is_err());
    }

    #[test]
    fn get_bool() {
        let gff = single();
        let top = gff.top();
        for name in [
            "FieldByte",
            "FieldUint16",
            "FieldUint32",
            "FieldUint64",
            "FieldStrRef",
            "FieldChar",
            "FieldSint16",
            "FieldSint32",
            "FieldSint64",
        ] {
            assert_eq!(top.get_bool(name).unwrap(), Some(true), "{name}");
        }
        assert!(top.get_bool_or("Nope", true).unwrap());
        assert!(!top.get_bool_or("Nope", false).unwrap());
        assert!(top.get_bool("FieldLocString").is_err());
    }

    #[test]
    fn get_double() {
        let gff = single();
        let top = gff.top();
        assert_eq!(top.get_double("FieldFloat").unwrap(), Some(23.5));
        assert_eq!(top.get_double("FieldDouble").unwrap(), Some(25.6));
        assert_eq!(top.get_double_or("Nope", 99.9).unwrap(), 99.9);
        assert!(top.get_double("FieldLocString").is_err());
    }

    #[test]
    fn get_string() {
        let gff = single();
        let top = gff.top();
        assert_eq!(
            top.get_string("FieldExoString").unwrap(),
            Some("Foobar".to_owned())
        );
        assert_eq!(
            top.get_string("FieldResRef").unwrap(),
            Some("Barfoo".to_owned())
        );
        assert_eq!(
            top.get_string("FieldLocString").unwrap(),
            Some("Quuuux".to_owned())
        );
        assert_eq!(
            top.get_string("FieldUint16").unwrap(),
            Some("24".to_owned())
        );
        assert_eq!(
            top.get_string("FieldSint16").unwrap(),
            Some("-24".to_owned())
        );
        assert_eq!(top.get_string_or("Nope", "NOOOPE").unwrap(), "NOOOPE");
        assert!(top.get_string("FieldVoid").is_err());
        assert!(top.get_double("FieldVoid").is_err());
    }

    #[test]
    fn get_locstring() {
        let gff = single();
        let top = gff.top();
        let ls = top.get_locstring("FieldLocString").unwrap();
        assert_eq!(ls.str_ref, 51);
        assert_eq!(ls.strings, vec![(LANG_ENGLISH, "Quuuux".to_owned())]);
        assert!(top.get_locstring("Nope").is_none());
        assert!(top.get_locstring("FieldUint16").is_none());
    }

    #[test]
    fn get_vector() {
        let gff = single();
        let top = gff.top();
        assert_eq!(
            top.get_vector("FieldVector").unwrap(),
            Some([43.1, 43.2, 43.3])
        );
        assert_eq!(top.get_vector("Nope").unwrap(), None);
        assert!(top.get_vector("FieldLocString").is_err());
    }

    #[test]
    fn get_orientation() {
        let gff = single();
        let top = gff.top();
        assert_eq!(
            top.get_orientation("FieldOrientation").unwrap(),
            Some([42.1, 42.2, 42.3, 42.4])
        );
        assert_eq!(top.get_orientation("Nope").unwrap(), None);
        assert!(top.get_orientation("FieldLocString").is_err());
    }

    #[test]
    fn get_data() {
        let gff = single();
        let top = gff.top();
        assert_eq!(top.get_data("FieldVoid").unwrap(), Some(&b"!DATA!"[..]));
        assert_eq!(
            top.get_data("FieldExoString").unwrap(),
            Some(&b"Foobar"[..])
        );
        assert_eq!(top.get_data("FieldResRef").unwrap(), Some(&b"Barfoo"[..]));
        assert_eq!(top.get_data("Nope").unwrap(), None);
        assert!(top.get_data("FieldUint16").is_err());
    }

    // --- Reader: NWN premium ---

    #[test]
    fn premium_nwn() {
        let gff = Gff3::parse_nwn_premium(PREMIUM).unwrap();
        let top = gff.top();
        assert_eq!(top.get_uint("FieldUint32").unwrap(), Some(25));
        assert_eq!(top.get_uint("FieldUint64").unwrap(), Some(42));
        assert_eq!(
            top.get_string("FieldExoString").unwrap(),
            Some("Foobar".to_owned())
        );
    }

    // --- Reader: structs, lists, V3.3 ---

    #[test]
    fn get_struct() {
        let gff = Gff3::parse(STRUCTS).unwrap();
        let s0 = gff.top();
        let s1 = s0.strukt("FieldStruct").unwrap();
        let s2 = s1.strukt("FieldStruct").unwrap();

        assert!(s2.strukt("FieldStruct").is_err());
        assert!(s2.strukt("FieldUint32").is_err());
        assert!(s0.strukt("Nope").is_err());

        assert_eq!(s0.field_count(), 2);
        assert_eq!(s1.field_count(), 2);
        assert_eq!(s2.field_count(), 1);

        assert_eq!(s0.id(), 23);
        assert_eq!(s1.id(), 24);
        assert_eq!(s2.id(), 25);

        assert_eq!(s0.get_uint("FieldUint32").unwrap(), Some(32));
        assert_eq!(s1.get_uint("FieldUint32").unwrap(), Some(33));
        assert_eq!(s2.get_uint("FieldUint32").unwrap(), Some(34));
    }

    fn check_list_struct(s: Struct<'_>, field_count: usize, id: u32, value: u64) {
        assert_eq!(s.field_count(), field_count);
        assert_eq!(s.id(), id);
        assert_eq!(s.get_uint("FieldUint32").unwrap(), Some(value));
    }

    #[test]
    fn get_list() {
        let gff = Gff3::parse(LISTS).unwrap();
        let s0 = gff.top();

        assert_eq!(s0.field_count(), 2);
        assert_eq!(s0.id(), 23);
        assert_eq!(s0.get_uint("FieldUint32").unwrap(), Some(32));

        let list0 = s0.list("FieldList").unwrap();
        assert!(s0.strukt("FieldUint32").is_err());
        assert!(s0.strukt("Nope").is_err());

        assert_eq!(list0.len(), 3);
        let s1 = list0.get(0).unwrap();
        let s2 = list0.get(1).unwrap();
        let s3 = list0.get(2).unwrap();
        check_list_struct(s1, 2, 24, 33);
        check_list_struct(s2, 2, 25, 34);
        check_list_struct(s3, 2, 26, 35);

        let list1 = s1.list("FieldList").unwrap();
        let list2 = s2.list("FieldList").unwrap();
        let list3 = s3.list("FieldList").unwrap();
        assert_eq!(list1.len(), 2);
        assert_eq!(list2.len(), 2);
        assert_eq!(list3.len(), 2);

        check_list_struct(list1.get(0).unwrap(), 1, 27, 36);
        check_list_struct(list1.get(1).unwrap(), 1, 28, 37);
        check_list_struct(list2.get(0).unwrap(), 1, 29, 38);
        check_list_struct(list2.get(1).unwrap(), 1, 30, 39);
        check_list_struct(list3.get(0).unwrap(), 1, 31, 40);
        check_list_struct(list3.get(1).unwrap(), 1, 32, 41);
    }

    #[test]
    fn v33() {
        let gff = Gff3::parse(V33).unwrap();
        let top = gff.top();
        assert_eq!(gff.version(), VERSION_33);
        assert_eq!(top.id(), 23);
        assert_eq!(top.get_uint("FieldUint32").unwrap(), Some(32));
    }

    // --- Writer ---

    #[test]
    fn write_empty_struct() {
        let mut writer = Gff3Writer::new(GFF, VERSION_32);
        writer.top().add_struct("EmptyStruct", 0);

        let gff = Gff3::parse(&writer.to_bytes()).unwrap();
        assert!(gff.top().has_field("EmptyStruct"));
        assert_eq!(gff.file_type(), GFF);
    }

    #[test]
    fn write_multiple_empty_structs() {
        let mut writer = Gff3Writer::new(GFF, VERSION_32);
        let top = writer.top();
        top.add_struct("EmptyStruct1", 0);
        top.add_struct("EmptyStruct2", 0);
        top.add_struct("EmptyStruct3", 0)
            .add_struct("EmptyStruct3_1", 0);

        let gff = Gff3::parse(&writer.to_bytes()).unwrap();
        assert_eq!(gff.file_type(), GFF);

        let top = gff.top();
        assert!(top.has_field("EmptyStruct1"));
        assert!(top.has_field("EmptyStruct2"));
        assert!(top.has_field("EmptyStruct3"));
        assert!(top
            .strukt("EmptyStruct3")
            .unwrap()
            .has_field("EmptyStruct3_1"));
    }

    #[test]
    fn write_single_struct() {
        let mut writer = Gff3Writer::new(GFF, VERSION_32);
        let loc = LocString {
            strings: vec![
                (LANG_ENGLISH, "Localized Test String".to_owned()),
                (LANG_GERMAN, "Lokalisierter Test String".to_owned()),
            ],
            ..Default::default()
        };
        {
            let top = writer.top();
            top.add_byte("FieldByte", 8);
            top.add_char("FieldChar", b'C' as i8);
            top.add_uint16("FieldUint16", 16);
            top.add_uint32("FieldUint32", 33);
            top.add_uint64("FieldUint64", 5_000_000_000);
            top.add_sint16("FieldSint16", -16);
            top.add_sint32("FieldSint32", 34);
            top.add_sint64("FieldSint64", -5_000_000_000);
            top.add_float("FieldFloat", 34.5);
            top.add_double("FieldDouble", 34.55);
            top.add_exostring("FieldExoString", "NiceString");
            top.add_strref("FieldStrRef", 20);
            top.add_resref("FieldResRef", "file.txt");
            top.add_void("FieldVoid", b"![DATA]!");
            top.add_vector("FieldVector", [1.0, 2.0, 2.5]);
            top.add_orientation("FieldOrientation", [1.0, 4.0, 2.5, 1.5]);
            top.add_locstring("FieldLocString", &loc);
        }

        let gff = Gff3::parse(&writer.to_bytes()).unwrap();
        assert_eq!(gff.file_type(), GFF);
        assert_eq!(gff.version(), VERSION_32);

        let top = gff.top();
        for name in FIELD_NAMES_SINGLE {
            assert!(top.has_field(name), "{name}");
        }
        assert_eq!(top.get_uint("FieldByte").unwrap(), Some(8));
        assert_eq!(top.get_char("FieldChar").unwrap(), Some(b'C' as i8));
        assert_eq!(top.get_uint("FieldUint16").unwrap(), Some(16));
        assert_eq!(top.get_uint("FieldUint32").unwrap(), Some(33));
        assert_eq!(top.get_uint("FieldUint64").unwrap(), Some(5_000_000_000));
        assert_eq!(top.get_sint("FieldSint16").unwrap(), Some(-16));
        assert_eq!(top.get_sint("FieldSint32").unwrap(), Some(34));
        assert_eq!(top.get_sint("FieldSint64").unwrap(), Some(-5_000_000_000));
        assert_eq!(top.get_double("FieldFloat").unwrap(), Some(34.5));
        assert_eq!(top.get_double("FieldDouble").unwrap(), Some(34.55));
        assert_eq!(top.get_uint("FieldStrRef").unwrap(), Some(20));
        assert_eq!(
            top.get_string("FieldResRef").unwrap(),
            Some("file.txt".to_owned())
        );
        assert_eq!(
            top.get_string("FieldExoString").unwrap(),
            Some("NiceString".to_owned())
        );
        assert_eq!(top.get_data("FieldVoid").unwrap(), Some(&b"![DATA]!"[..]));
        assert_eq!(
            top.get_vector("FieldVector").unwrap(),
            Some([1.0, 2.0, 2.5])
        );
        assert_eq!(
            top.get_orientation("FieldOrientation").unwrap(),
            Some([1.0, 4.0, 2.5, 1.5])
        );
        assert_eq!(top.get_locstring("FieldLocString"), Some(&loc));
    }

    #[test]
    fn write_list() {
        let mut writer = Gff3Writer::new(GFF, VERSION_32);
        let list1 = writer.top().add_list("FieldList1");
        list1.add_struct(0);
        list1.add_struct(0);
        let empty3 = list1.add_struct(0);
        let list2 = empty3.add_list("FieldList2");
        list2.add_struct(0);

        let gff = Gff3::parse(&writer.to_bytes()).unwrap();
        assert_eq!(gff.file_type(), GFF);
        assert_eq!(gff.version(), VERSION_32);

        let top = gff.top();
        assert!(top.has_field("FieldList1"));
        let list = top.list("FieldList1").unwrap();
        assert_eq!(list.len(), 3);
        let third = list.get(2).unwrap();
        assert!(third.has_field("FieldList2"));
        assert_eq!(third.list("FieldList2").unwrap().len(), 1);
    }

    #[test]
    fn write_nested_structs() {
        let mut writer = Gff3Writer::new(GFF, VERSION_32);
        {
            let struct1 = writer.top().add_struct("Struct1", 0);
            struct1.add_sint16("FieldSint16", 1);
            struct1.add_sint32("FieldSint32", 32);
        }
        {
            let struct2 = writer.top().add_struct("Struct2", 0);
            let struct3 = struct2.add_struct("Struct3", 0);
            struct3.add_uint64("FieldUint64_1", 214_453_251);
            struct3.add_uint64("FieldUint64_2", 343_251);
            struct2.add_sint16("FieldSint16_1", 3);
            struct2.add_sint16("FieldSint16_2", -3);
        }

        let gff = Gff3::parse(&writer.to_bytes()).unwrap();
        assert_eq!(gff.file_type(), GFF);
        assert_eq!(gff.version(), VERSION_32);

        let top = gff.top();
        let s1 = top.strukt("Struct1").unwrap();
        assert!(s1.has_field("FieldSint16"));
        assert!(s1.has_field("FieldSint32"));
        let s2 = top.strukt("Struct2").unwrap();
        assert!(s2.has_field("FieldSint16_1"));
        assert!(s2.has_field("FieldSint16_2"));
        assert!(s2.has_field("Struct3"));
        let s3 = s2.strukt("Struct3").unwrap();
        assert!(s3.has_field("FieldUint64_1"));
        assert!(s3.has_field("FieldUint64_2"));

        assert_eq!(s1.get_sint("FieldSint16").unwrap(), Some(1));
        assert_eq!(s1.get_sint("FieldSint32").unwrap(), Some(32));
        assert_eq!(s2.get_sint("FieldSint16_1").unwrap(), Some(3));
        assert_eq!(s2.get_sint("FieldSint16_2").unwrap(), Some(-3));
        assert_eq!(s3.get_uint("FieldUint64_1").unwrap(), Some(214_453_251));
        assert_eq!(s3.get_uint("FieldUint64_2").unwrap(), Some(343_251));
    }

    #[test]
    fn write_equivalent_values() {
        let mut writer = Gff3Writer::new(GFF, VERSION_32);
        let loc = LocString {
            strings: vec![
                (LANG_ENGLISH, "Localized Test String".to_owned()),
                (LANG_GERMAN, "Lokalisierter Test String".to_owned()),
            ],
            ..Default::default()
        };
        {
            let top = writer.top();
            top.add_uint64("FieldUint64_1", 230_194_124);
            top.add_uint64("FieldUint64_2", 230_194_124);
            top.add_sint64("FieldSint64_1", -32);
            top.add_sint64("FieldSint64_2", -32);
            top.add_double("FieldDouble_1", 0.75);
            top.add_double("FieldDouble_2", 0.75);
            top.add_double("FieldDouble_3", 0.75);
            top.add_exostring("FieldExoString_1", "Hello World :)");
            top.add_exostring("FieldExoString_2", "Hello World :)");
            top.add_exostring("FieldExoString_3", "Hello World :)");
            top.add_locstring("FieldLocString_1", &loc);
            top.add_locstring("FieldLocString_2", &loc);
            top.add_void("FieldVoid_1", b"![DATA]!");
            top.add_void("FieldVoid_2", b"![DATA]!");
            top.add_vector("FieldVector_1", [0.0, -13.5, 42.75]);
            top.add_vector("FieldVector_2", [0.0, -13.5, 42.75]);
            top.add_orientation("FieldOrient_1", [0.0, -13.5, 42.75, 51.875]);
            top.add_orientation("FieldOrient_2", [0.0, -13.5, 42.75, 51.875]);
        }

        let gff = Gff3::parse(&writer.to_bytes()).unwrap();
        assert_eq!(gff.file_type(), GFF);
        assert_eq!(gff.version(), VERSION_32);

        let top = gff.top();
        assert_eq!(top.get_uint("FieldUint64_1").unwrap(), Some(230_194_124));
        assert_eq!(top.get_uint("FieldUint64_2").unwrap(), Some(230_194_124));
        assert_eq!(top.get_sint("FieldSint64_1").unwrap(), Some(-32));
        assert_eq!(top.get_sint("FieldSint64_2").unwrap(), Some(-32));
        for name in ["FieldDouble_1", "FieldDouble_2", "FieldDouble_3"] {
            assert_eq!(top.get_double(name).unwrap(), Some(0.75), "{name}");
        }
        for name in ["FieldExoString_1", "FieldExoString_2", "FieldExoString_3"] {
            assert_eq!(
                top.get_string(name).unwrap(),
                Some("Hello World :)".to_owned()),
                "{name}"
            );
        }
        assert_eq!(top.get_locstring("FieldLocString_1"), Some(&loc));
        assert_eq!(top.get_locstring("FieldLocString_2"), Some(&loc));
        assert_eq!(top.get_data("FieldVoid_1").unwrap(), Some(&b"![DATA]!"[..]));
        assert_eq!(top.get_data("FieldVoid_2").unwrap(), Some(&b"![DATA]!"[..]));
        assert_eq!(
            top.get_vector("FieldVector_1").unwrap(),
            Some([0.0, -13.5, 42.75])
        );
        assert_eq!(
            top.get_vector("FieldVector_2").unwrap(),
            Some([0.0, -13.5, 42.75])
        );
        assert_eq!(
            top.get_orientation("FieldOrient_1").unwrap(),
            Some([0.0, -13.5, 42.75, 51.875])
        );
        assert_eq!(
            top.get_orientation("FieldOrient_2").unwrap(),
            Some([0.0, -13.5, 42.75, 51.875])
        );
    }
}
