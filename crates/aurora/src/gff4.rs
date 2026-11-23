//! GFF V4.0/V4.1 reader: BioWare's generic file format as used by Dragon Age:
//! Origins, Dragon Age 2 and Sonic Chronicles.
//!
//! Port of `src/aurora/gff4file.{h,cpp}`. The file is kept in memory and
//! values are decoded on demand. A [`Struct`] is only a handle into that
//! data, so nothing is registered or reference counted, and the reference
//! cycles a GFF4 may contain are never followed at load time.
//!
//! File offsets are absolute. The raw value `0xFFFF_FFFF` means "no data"
//! and is represented as `None` internally.

use std::io::Read;

use encoding_rs::{Encoding, UTF_16BE, UTF_16LE};

use crate::error::{format_err, Error, Result};

/// Raw offset value meaning "no data".
const NO_OFFSET: u32 = 0xFFFF_FFFF;

const FLAG_LIST: u16 = 0x8000;
const FLAG_REFERENCE: u16 = 0x2000;
const FLAG_STRUCT: u16 = 0x4000;

const GFF_ID: u32 = tag(b"GFF ");
const VERSION_40: u32 = tag(b"V4.0");
const VERSION_41: u32 = tag(b"V4.1");
const PLATFORM_PS3: u32 = tag(b"PS3 ");
const PLATFORM_X360: u32 = tag(b"X360");

/// Size of a struct template in the template table.
const TEMPLATE_SIZE: usize = 16;
/// Size of a generic entry: type and flags, then the value.
const GENERIC_SIZE: usize = 8;

const fn tag(id: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*id)
}

fn tag_string(id: u32) -> String {
    String::from_utf8_lossy(&id.to_be_bytes()).into_owned()
}

fn present(raw: u32) -> Option<u32> {
    (raw != NO_OFFSET).then_some(raw)
}

fn to_offset(value: usize) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::Format("GFF4: offset out of range".into()))
}

fn add_offset(a: u32, b: u32) -> Result<u32> {
    to_offset(a as usize + b as usize)
}

/// Format version of a GFF4 file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// V4.0: strings are stored inline.
    V40,
    /// V4.1: strings may refer to a shared string table.
    V41,
}

/// Type of a GFF4 field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    Uint8,
    Sint8,
    Uint16,
    Sint16,
    Uint32,
    Sint32,
    Uint64,
    Sint64,
    Float32,
    Float64,
    Vector3f,
    Vector4f,
    Quaternionf,
    String,
    Color4f,
    Matrix4x4f,
    /// Two u32 values: a string reference and an optional direct string.
    TlkString,
    /// A 32-bit Nintendo DS fixed-point value.
    NdsFixed,
    AsciiString,
    /// A reference to a struct, using a struct template.
    Struct,
    /// A value of any type, mapped to a struct.
    Generic,
}

impl FieldType {
    fn from_code(code: u16) -> Result<FieldType> {
        Ok(match code {
            0 => FieldType::Uint8,
            1 => FieldType::Sint8,
            2 => FieldType::Uint16,
            3 => FieldType::Sint16,
            4 => FieldType::Uint32,
            5 => FieldType::Sint32,
            6 => FieldType::Uint64,
            7 => FieldType::Sint64,
            8 => FieldType::Float32,
            9 => FieldType::Float64,
            10 => FieldType::Vector3f,
            12 => FieldType::Vector4f,
            13 => FieldType::Quaternionf,
            14 => FieldType::String,
            15 => FieldType::Color4f,
            16 => FieldType::Matrix4x4f,
            17 => FieldType::TlkString,
            18 => FieldType::NdsFixed,
            20 => FieldType::AsciiString,
            65534 => FieldType::Struct,
            65535 => FieldType::Generic,
            _ => {
                return Err(Error::Unsupported(format!(
                    "GFF4: unknown field type {code}"
                )))
            }
        })
    }

    /// Size of one raw value of this type in bytes, or 0 if it has none.
    fn size(self) -> usize {
        match self {
            FieldType::Uint8 | FieldType::Sint8 => 1,
            FieldType::Uint16 | FieldType::Sint16 => 2,
            FieldType::Uint32 | FieldType::Sint32 | FieldType::Float32 => 4,
            FieldType::Uint64 | FieldType::Sint64 | FieldType::Float64 => 8,
            FieldType::Vector3f => 3 * 4,
            FieldType::Vector4f | FieldType::Quaternionf | FieldType::Color4f => 4 * 4,
            FieldType::Matrix4x4f => 16 * 4,
            FieldType::TlkString => 2 * 4,
            FieldType::String | FieldType::AsciiString => 4,
            _ => 0,
        }
    }
}

/// Cursor over the file data, decoding integers in the file's byte order.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    big_endian: bool,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        let data: &'a [u8] = self.data;
        match self.pos.checked_add(len) {
            Some(end) if end <= data.len() => {
                let bytes = &data[self.pos..end];
                self.pos = end;
                Ok(bytes)
            }
            _ => format_err(format!(
                "GFF4: read of {len} bytes at 0x{:X} is past the end of the file",
                self.pos
            )),
        }
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.bytes(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let bytes = self.array::<2>()?;
        Ok(if self.big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        })
    }

    fn u32(&mut self) -> Result<u32> {
        let bytes = self.array::<4>()?;
        Ok(if self.big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    }

    fn u64(&mut self) -> Result<u64> {
        let bytes = self.array::<8>()?;
        Ok(if self.big_endian {
            u64::from_be_bytes(bytes)
        } else {
            u64::from_le_bytes(bytes)
        })
    }

    /// Read a big-endian u32, whatever the file's byte order.
    fn u32_be(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array::<4>()?))
    }

    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }

    fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.u64()?))
    }
}

/// Decode a Nintendo DS fixed-point value: 19 integer bits, 12 fraction bits, sign bit.
fn nds_fixed(value: u32) -> f64 {
    const FRAC_BITS: u32 = 12;
    const INT_BITS: u32 = 19;

    let frac_mask = (1u32 << FRAC_BITS) - 1;
    let int_mask = ((1u32 << (INT_BITS + FRAC_BITS)) - 1) - frac_mask;
    let sign_mask = 1u32 << (INT_BITS + FRAC_BITS);

    let frac = value & frac_mask;
    let mut int = ((value & int_mask) >> FRAC_BITS) as i32;
    if value & sign_mask != 0 {
        // Negative values are stored as two's complement of the integer part
        int = -(((!int) & (int_mask >> FRAC_BITS) as i32) + 1);
    }

    f64::from(int) + f64::from(frac) / f64::from(1u32 << FRAC_BITS)
}

fn read_uint(r: &mut Reader<'_>, kind: FieldType) -> Result<u64> {
    Ok(match kind {
        FieldType::Uint8 => u64::from(r.u8()?),
        FieldType::Sint8 => i64::from(r.u8()? as i8) as u64,
        FieldType::Uint16 => u64::from(r.u16()?),
        FieldType::Sint16 => i64::from(r.u16()? as i16) as u64,
        FieldType::Uint32 => u64::from(r.u32()?),
        FieldType::Sint32 => i64::from(r.u32()? as i32) as u64,
        FieldType::Uint64 | FieldType::Sint64 => r.u64()?,
        _ => return format_err("GFF4: field is not an integer type"),
    })
}

fn read_float(r: &mut Reader<'_>, kind: FieldType) -> Result<f64> {
    match kind {
        FieldType::Float32 => Ok(f64::from(r.f32()?)),
        FieldType::Float64 => r.f64(),
        FieldType::NdsFixed => Ok(nds_fixed(r.u32()?)),
        _ => format_err("GFF4: field is not a float type"),
    }
}

fn read_array<const N: usize>(r: &mut Reader<'_>) -> Result<[f32; N]> {
    let mut out = [0.0; N];
    for value in &mut out {
        *value = r.f32()?;
    }
    Ok(out)
}

fn read_vec(r: &mut Reader<'_>, len: usize) -> Result<Vec<f32>> {
    (0..len).map(|_| r.f32()).collect()
}

/// Length of a vector or matrix type, which must lie within `min..=max`.
fn vector_length(kind: FieldType, min: usize, max: usize) -> Result<usize> {
    let len = match kind {
        FieldType::Vector3f => 3,
        FieldType::Vector4f | FieldType::Quaternionf | FieldType::Color4f => 4,
        FieldType::Matrix4x4f => 16,
        _ => return format_err("GFF4: field is not a vector or matrix type"),
    };
    if len < min {
        return format_err(format!(
            "GFF4: vector/matrix type is too short ({len} < {min})"
        ));
    }
    if len > max {
        return format_err(format!(
            "GFF4: vector/matrix type is too long ({len} > {max})"
        ));
    }
    Ok(len)
}

/// Read a length-prefixed string. The length counts bytes for 8-bit
/// encodings and code units for UTF-16.
fn read_counted_string(r: &mut Reader<'_>, enc: &'static Encoding) -> Result<String> {
    let length = r.u32()? as usize;
    let unit = if enc == UTF_16LE || enc == UTF_16BE {
        2
    } else {
        1
    };
    let bytes = r.bytes(length * unit)?;
    Ok(enc
        .decode_without_bom_handling(text_before_nul(bytes, unit))
        .0
        .into_owned())
}

/// Read a length-prefixed ASCII string.
fn read_ascii(r: &mut Reader<'_>) -> Result<String> {
    let length = r.u32()? as usize;
    let bytes = r.bytes(length)?;
    Ok(String::from_utf8_lossy(text_before_nul(bytes, 1)).into_owned())
}

/// The part of a fixed-size string buffer before its first NUL character.
/// `unit` is the size of one character in bytes, so a UTF-16 NUL is a whole
/// aligned code unit, and a zero byte inside a wider character is not a
/// terminator. Matches C++ `readStringFixed`, which builds the string from a
/// C string and so stops at the first NUL.
fn text_before_nul(bytes: &[u8], unit: usize) -> &[u8] {
    bytes
        .chunks_exact(unit)
        .position(|c| c.iter().all(|&b| b == 0))
        .map_or(bytes, |i| &bytes[..i * unit])
}

/// Read a NUL-terminated UTF-8 string (shared string table entries).
fn read_terminated_utf8(r: &mut Reader<'_>) -> Result<String> {
    let data = r.data;
    let Some(rest) = data.get(r.pos..) else {
        return format_err(format!(
            "GFF4: string at 0x{:X} is past the end of the file",
            r.pos
        ));
    };
    let len = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    let text = String::from_utf8_lossy(&rest[..len]).into_owned();
    r.pos += (len + 1).min(rest.len());
    Ok(text)
}

/// A field declaration. In a struct template, `offset` is relative to the
/// struct; in a generic entry it is the absolute offset of the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    /// The field's label.
    pub label: u32,
    /// The field's type.
    pub kind: FieldType,
    /// Whether the field holds a list of values instead of a single one.
    pub is_list: bool,
    is_reference: bool,
    is_generic: bool,
    /// Template index for [`FieldType::Struct`] fields.
    struct_index: u16,
    offset: Option<u32>,
}

impl Field {
    /// Validate a raw field declaration.
    fn new(
        label: u32,
        code: u16,
        flags: u16,
        offset: Option<u32>,
        is_generic: bool,
        shared_strings: bool,
    ) -> Result<Field> {
        let is_list = flags & FLAG_LIST != 0;
        let mut is_reference = flags & FLAG_REFERENCE != 0;
        let (kind, struct_index) = if flags & FLAG_STRUCT != 0 {
            (FieldType::Struct, code)
        } else {
            (FieldType::from_code(code)?, 0)
        };

        // A string is always read by reference, so the flag is superfluous
        if kind == FieldType::String {
            is_reference = false;
        }

        // Configurations whose layout is not known
        let unsupported = (is_list
            && matches!(kind, FieldType::AsciiString | FieldType::TlkString))
            || (is_list && is_reference && !matches!(kind, FieldType::Struct | FieldType::Generic))
            || (is_list && !is_reference && kind == FieldType::Generic)
            || (is_generic && kind == FieldType::Generic)
            || (kind == FieldType::AsciiString && shared_strings);
        if unsupported {
            return Err(Error::Unsupported(format!(
                "GFF4: field {label:#X} of type {kind:?} (list {is_list}, reference {is_reference}) is not supported"
            )));
        }

        Ok(Field {
            label,
            kind,
            is_list,
            is_reference,
            is_generic,
            struct_index,
            offset,
        })
    }

    /// This template field, placed in a struct at `base`.
    fn in_struct(&self, base: Option<u32>) -> Field {
        let offset = match (base, self.offset) {
            (Some(base), Some(offset)) => base.checked_add(offset),
            _ => None,
        };
        Field { offset, ..*self }
    }
}

#[derive(Debug)]
struct Template {
    label: u32,
    size: u32,
    fields: Vec<Field>,
}

#[derive(Debug)]
struct Header {
    version: Version,
    platform: u32,
    type_id: u32,
    type_version: u32,
    big_endian: bool,
    struct_count: u32,
    string_count: u32,
    string_offset: u32,
    data_offset: u32,
    /// Offset of the struct template table.
    templates_start: usize,
}

impl Header {
    fn has_shared_strings(&self) -> bool {
        self.string_count > 0 || self.string_offset != NO_OFFSET
    }
}

/// Read the file ID and version. Some files store them as UTF-16LE, which
/// is detected by the zero bytes in between.
fn read_id_and_version(r: &mut Reader<'_>) -> Result<(u32, u32)> {
    let id = r.u32_be()?;
    let version = r.u32_be()?;
    if id & 0x00FF_00FF == 0 && version & 0x00FF_00FF == 0 {
        let version1 = r.u32_be()?;
        let version2 = r.u32_be()?;
        return Ok((
            utf16le_to_ascii(id, version),
            utf16le_to_ascii(version1, version2),
        ));
    }
    Ok((id, version))
}

/// Pack 8 bytes of UTF-16LE characters, given as two u32 words, into 4 ASCII bytes.
fn utf16le_to_ascii(x1: u32, x2: u32) -> u32 {
    (x1 & 0xFF00_0000)
        | ((x1 & 0x0000_FF00) << 8)
        | ((x2 & 0xFF00_0000) >> 16)
        | ((x2 & 0x0000_FF00) >> 8)
}

fn read_header(data: &[u8]) -> Result<Header> {
    let mut r = Reader {
        data,
        pos: 0,
        big_endian: true,
    };

    let (id, version_tag) = read_id_and_version(&mut r)?;
    if id != GFF_ID {
        return format_err("GFF4: not a GFF4 file");
    }
    let version = match version_tag {
        VERSION_40 => Version::V40,
        VERSION_41 => Version::V41,
        _ => {
            return Err(Error::Unsupported(format!(
                "GFF4: unsupported version {}",
                tag_string(version_tag)
            )))
        }
    };

    let platform = r.u32_be()?;
    // PS3 and Xbox 360 are big endian, PC is little endian
    r.big_endian = platform == PLATFORM_PS3 || platform == PLATFORM_X360;

    let type_id = r.u32_be()?;
    let type_version = r.u32_be()?;
    let struct_count = r.u32()?;

    // Only V4.1 has the shared string table
    let (string_count, string_offset) = if version == Version::V41 {
        (r.u32()?, r.u32()?)
    } else {
        (0, NO_OFFSET)
    };

    let data_offset = r.u32()?;

    Ok(Header {
        version,
        platform,
        type_id,
        type_version,
        big_endian: r.big_endian,
        struct_count,
        string_count,
        string_offset,
        data_offset,
        templates_start: r.pos,
    })
}

fn read_templates(data: &[u8], header: &Header) -> Result<Vec<Template>> {
    let mut r = Reader {
        data,
        pos: header.templates_start,
        big_endian: header.big_endian,
    };
    let mut templates = Vec::new();

    for index in 0..header.struct_count as usize {
        r.pos = header.templates_start + index * TEMPLATE_SIZE;

        let label = r.u32_be()?;
        let field_count = r.u32()?;
        let field_offset = r.u32()?;
        let size = r.u32()?;

        let mut fields = Vec::new();
        match present(field_offset) {
            None if field_count != 0 => {
                return format_err(format!(
                    "GFF4: struct template {index} has {field_count} fields but no field table"
                ));
            }
            None => {}
            Some(field_offset) => {
                r.pos = field_offset as usize;
                for _ in 0..field_count {
                    let field_label = r.u32()?;
                    let type_and_flags = r.u32()?;
                    let offset = r.u32()?;
                    fields.push(Field::new(
                        field_label,
                        type_and_flags as u16,
                        (type_and_flags >> 16) as u16,
                        present(offset),
                        false,
                        header.has_shared_strings(),
                    )?);
                }
            }
        }

        templates.push(Template {
            label,
            size,
            fields,
        });
    }

    Ok(templates)
}

fn read_shared_strings(data: &[u8], header: &Header) -> Result<Vec<String>> {
    let mut r = Reader {
        data,
        pos: header.string_offset as usize,
        big_endian: header.big_endian,
    };
    (0..header.string_count)
        .map(|_| read_terminated_utf8(&mut r))
        .collect()
}

/// A GFF4 file, held in memory.
#[derive(Debug)]
pub struct Gff4 {
    data: Vec<u8>,
    version: Version,
    platform: u32,
    type_id: u32,
    type_version: u32,
    big_endian: bool,
    data_offset: u32,
    templates: Vec<Template>,
    shared_strings: Option<Vec<String>>,
}

impl Gff4 {
    /// Parse a GFF4 file from its bytes.
    pub fn parse(data: impl Into<Vec<u8>>) -> Result<Gff4> {
        Self::load(data.into(), None)
    }

    /// Parse a GFF4 file, failing unless its type ID is `type_id`.
    pub fn parse_with_type(data: impl Into<Vec<u8>>, type_id: u32) -> Result<Gff4> {
        Self::load(data.into(), Some(type_id))
    }

    /// Read a whole GFF4 file from a reader.
    pub fn from_reader(mut reader: impl Read) -> Result<Gff4> {
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        Self::parse(data)
    }

    fn load(data: Vec<u8>, expected_type: Option<u32>) -> Result<Gff4> {
        let header = read_header(&data)?;

        if expected_type.is_some_and(|expected| header.type_id != expected) {
            return format_err(format!(
                "GFF4: invalid type (want {}, got {})",
                tag_string(expected_type.unwrap_or_default()),
                tag_string(header.type_id)
            ));
        }
        if header.struct_count == 0 {
            return format_err("GFF4: no structs");
        }

        let templates = read_templates(&data, &header)?;
        let shared_strings = if header.has_shared_strings() {
            Some(read_shared_strings(&data, &header)?)
        } else {
            None
        };

        Ok(Gff4 {
            data,
            version: header.version,
            platform: header.platform,
            type_id: header.type_id,
            type_version: header.type_version,
            big_endian: header.big_endian,
            data_offset: header.data_offset,
            templates,
            shared_strings,
        })
    }

    /// The format version, V4.0 or V4.1.
    pub fn version(&self) -> Version {
        self.version
    }

    /// The platform ID, e.g. `"PC  "` or `"X360"`, as a big-endian u32.
    pub fn platform(&self) -> u32 {
        self.platform
    }

    /// The file's specific type ID, e.g. `"DLG "`, as a big-endian u32.
    pub fn type_id(&self) -> u32 {
        self.type_id
    }

    /// The version of the file's specific type.
    pub fn type_version(&self) -> u32 {
        self.type_version
    }

    /// Whether the file's values are stored big endian (PS3 and Xbox 360).
    pub fn is_big_endian(&self) -> bool {
        self.big_endian
    }

    /// The UTF-16 encoding of strings, according to the platform.
    pub fn native_encoding(&self) -> &'static Encoding {
        if self.big_endian {
            UTF_16BE
        } else {
            UTF_16LE
        }
    }

    /// The top-level struct.
    pub fn top_level(&self) -> Struct<'_> {
        Struct {
            gff: self,
            repr: Repr::Template {
                index: 0,
                base: present(self.data_offset),
            },
        }
    }

    fn reader(&self, pos: usize) -> Reader<'_> {
        Reader {
            data: &self.data,
            pos,
            big_endian: self.big_endian,
        }
    }

    /// Follow a reference, if `is_reference`: the u32 at `offset` is relative to the data section.
    fn deref(&self, is_reference: bool, offset: Option<u32>) -> Result<Option<u32>> {
        let Some(offset) = offset else {
            return Ok(None);
        };
        if !is_reference {
            return Ok(Some(offset));
        }
        let pointer = self.reader(offset as usize).u32()?;
        if pointer == NO_OFFSET {
            return Ok(None);
        }
        add_offset(self.data_offset, pointer).map(Some)
    }

    /// Reader over the value of a field, or `None` for structs and absent values.
    fn value_reader(&self, field: &Field) -> Result<Option<Reader<'_>>> {
        if field.kind == FieldType::Struct {
            return Ok(None);
        }
        Ok(self
            .deref(field.is_reference, field.offset)?
            .map(|offset| self.reader(offset as usize)))
    }

    /// Element count of a field (1 for singular fields). Leaves `r` at the first element.
    fn list_count(&self, r: &mut Reader<'_>, field: &Field) -> Result<u32> {
        if !field.is_list {
            return Ok(1);
        }
        let list = r.u32()?;
        if list == NO_OFFSET {
            return Ok(0);
        }
        r.pos = add_offset(self.data_offset, list)? as usize;
        r.u32()
    }

    fn template(&self, index: u16) -> Result<&Template> {
        match self.templates.get(index as usize) {
            Some(template) => Ok(template),
            None => format_err(format!(
                "GFF4: struct template out of range ({index} >= {})",
                self.templates.len()
            )),
        }
    }

    /// Struct behind a struct-typed field, where the element is at `element`.
    fn struct_at(&self, field: &Field, element: Option<u32>) -> Result<Option<Struct<'_>>> {
        let Some(base) = self.deref(field.is_reference, element)? else {
            return Ok(None);
        };
        self.template(field.struct_index)?;
        Ok(Some(Struct {
            gff: self,
            repr: Repr::Template {
                index: field.struct_index as usize,
                base: Some(base),
            },
        }))
    }

    /// Entry `index` of a generic viewed as a struct (`None` if the entry has no value).
    fn generic_entry(&self, start: u32, is_reference: bool, index: u32) -> Result<Option<Field>> {
        let entry = start as usize + index as usize * GENERIC_SIZE;
        let type_and_flags = self.reader(entry).u32()?;
        let value = to_offset(entry + 4)?;

        let Some(offset) = self.deref(is_reference, Some(value))? else {
            return Ok(None);
        };
        Field::new(
            index,
            type_and_flags as u16,
            (type_and_flags >> 16) as u16,
            Some(offset),
            true,
            self.shared_strings.is_some(),
        )
        .map(Some)
    }

    fn shared_string(&self, index: u32) -> Result<String> {
        if index == NO_OFFSET {
            return Ok(String::new());
        }
        let strings = self.shared_strings.as_deref().unwrap_or_default();
        match strings.get(index as usize) {
            Some(string) => Ok(string.clone()),
            None => format_err(format!(
                "GFF4: shared string index out of range ({index} >= {})",
                strings.len()
            )),
        }
    }

    /// Read a string value at the cursor (C++ `getString(data, field, encoding)`).
    fn read_string_value(
        &self,
        field: &Field,
        r: &mut Reader<'_>,
        enc: &'static Encoding,
    ) -> Result<String> {
        match field.kind {
            FieldType::String => {
                if self.shared_strings.is_some() {
                    return self.shared_string(r.u32()?);
                }
                if field.is_generic {
                    // Generic strings are stored inline and don't advance the cursor
                    return read_counted_string(&mut self.reader(r.pos), enc);
                }
                let pointer = r.u32()?;
                if pointer == NO_OFFSET {
                    return Ok(String::new());
                }
                let offset = add_offset(self.data_offset, pointer)?;
                read_counted_string(&mut self.reader(offset as usize), enc)
            }
            FieldType::AsciiString => read_ascii(&mut self.reader(r.pos)),
            _ => format_err("GFF4: field is not a string type"),
        }
    }

    /// Read a talk string at the cursor: a string reference, then an optional direct string.
    fn read_talk_string(
        &self,
        r: &mut Reader<'_>,
        enc: &'static Encoding,
    ) -> Result<(u32, String)> {
        let string_ref = r.u32()?;
        let offset = r.u32()?;

        let text = if offset == NO_OFFSET {
            String::new()
        } else if self.shared_strings.is_some() {
            self.shared_string(offset)?
        } else if offset != 0 {
            let at = add_offset(self.data_offset, offset)?;
            read_counted_string(&mut self.reader(at as usize), enc)?
        } else {
            String::new()
        };

        Ok((string_ref, text))
    }
}

#[derive(Debug, Clone, Copy)]
enum Repr {
    /// A struct built from template `index`, located at `base`.
    Template { index: usize, base: Option<u32> },
    /// A generic viewed as a struct: `count` entries starting at `start`.
    Generic {
        start: u32,
        count: u32,
        is_reference: bool,
    },
}

/// A struct in a GFF4 file: a handle that reads its fields from the file on demand.
#[derive(Debug, Clone, Copy)]
pub struct Struct<'a> {
    gff: &'a Gff4,
    repr: Repr,
}

impl<'a> Struct<'a> {
    /// The struct's label (a 4-byte, usually upper-case, tag). Generics have label 0.
    pub fn label(&self) -> u32 {
        match self.repr {
            Repr::Template { index, .. } => self.gff.templates[index].label,
            Repr::Generic { .. } => 0,
        }
    }

    /// Look up a field by label. `None` if the struct has no such field.
    pub fn field(&self, label: u32) -> Result<Option<Field>> {
        match self.repr {
            Repr::Template { index, base } => Ok(self.gff.templates[index]
                .fields
                .iter()
                .rev()
                .find(|field| field.label == label)
                .map(|field| field.in_struct(base))),
            Repr::Generic {
                start,
                count,
                is_reference,
            } => {
                if label >= count {
                    return Ok(None);
                }
                self.gff.generic_entry(start, is_reference, label)
            }
        }
    }

    /// All fields of the struct, in declaration order.
    pub fn fields(&self) -> Result<Vec<Field>> {
        match self.repr {
            Repr::Template { index, base } => Ok(self.gff.templates[index]
                .fields
                .iter()
                .map(|field| field.in_struct(base))
                .collect()),
            Repr::Generic {
                start,
                count,
                is_reference,
            } => {
                let mut fields = Vec::new();
                for index in 0..count {
                    if let Some(field) = self.gff.generic_entry(start, is_reference, index)? {
                        fields.push(field);
                    }
                }
                Ok(fields)
            }
        }
    }

    /// Run `read` on the single value of a field. `None` if the field or its value is absent.
    fn with_single<T>(
        &self,
        label: u32,
        read: impl FnOnce(&Field, &mut Reader<'a>) -> Result<T>,
    ) -> Result<Option<T>> {
        let gff = self.gff;
        let Some(field) = self.field(label)? else {
            return Ok(None);
        };
        let Some(mut r) = gff.value_reader(&field)? else {
            return Ok(None);
        };
        if field.is_list {
            return format_err("GFF4: tried reading list as singular value");
        }
        read(&field, &mut r).map(Some)
    }

    /// Run `read` on each element of a field. `None` if the field or its value is absent.
    fn with_list<T>(
        &self,
        label: u32,
        read: impl Fn(&Field, &mut Reader<'a>) -> Result<T>,
    ) -> Result<Option<Vec<T>>> {
        let gff = self.gff;
        let Some(field) = self.field(label)? else {
            return Ok(None);
        };
        let Some(mut r) = gff.value_reader(&field)? else {
            return Ok(None);
        };
        let count = gff.list_count(&mut r, &field)?;
        (0..count)
            .map(|_| read(&field, &mut r))
            .collect::<Result<Vec<T>>>()
            .map(Some)
    }

    pub fn get_uint(&self, label: u32) -> Result<Option<u64>> {
        self.with_single(label, |field, r| read_uint(r, field.kind))
    }

    pub fn get_sint(&self, label: u32) -> Result<Option<i64>> {
        self.with_single(label, |field, r| read_uint(r, field.kind).map(|v| v as i64))
    }

    pub fn get_bool(&self, label: u32) -> Result<Option<bool>> {
        self.with_single(label, |field, r| read_uint(r, field.kind).map(|v| v != 0))
    }

    pub fn get_f32(&self, label: u32) -> Result<Option<f32>> {
        self.with_single(label, |field, r| {
            read_float(r, field.kind).map(|v| v as f32)
        })
    }

    pub fn get_f64(&self, label: u32) -> Result<Option<f64>> {
        self.with_single(label, |field, r| read_float(r, field.kind))
    }

    /// A string, decoded with the file's native UTF-16 encoding.
    pub fn get_string(&self, label: u32) -> Result<Option<String>> {
        self.get_string_encoded(label, self.gff.native_encoding())
    }

    /// Whether a string field holds no string at all (a null pointer), as opposed to an empty one.
    /// `get_string` reads both as an empty string.
    pub fn string_is_null(&self, label: u32) -> Result<bool> {
        let null = self.with_single(label, |field, r| {
            if field.kind != FieldType::String
                || field.is_generic
                || self.gff.shared_strings.is_some()
            {
                return Ok(false);
            }
            Ok(r.u32()? == NO_OFFSET)
        })?;
        Ok(null.unwrap_or(false))
    }

    /// A string, decoded with `enc`.
    pub fn get_string_encoded(&self, label: u32, enc: &'static Encoding) -> Result<Option<String>> {
        let gff = self.gff;
        self.with_single(label, |field, r| gff.read_string_value(field, r, enc))
    }

    /// A talk string: a string reference and its text, decoded with the native UTF-16 encoding.
    pub fn get_talk_string(&self, label: u32) -> Result<Option<(u32, String)>> {
        self.get_talk_string_encoded(label, self.gff.native_encoding())
    }

    /// A talk string, decoding its text with `enc`.
    pub fn get_talk_string_encoded(
        &self,
        label: u32,
        enc: &'static Encoding,
    ) -> Result<Option<(u32, String)>> {
        let gff = self.gff;
        self.with_single(label, |field, r| {
            if field.kind != FieldType::TlkString {
                return format_err("GFF4: field is not of talk string type");
            }
            gff.read_talk_string(r, enc)
        })
    }

    pub fn get_vector3(&self, label: u32) -> Result<Option<[f32; 3]>> {
        self.with_single(label, |field, r| {
            vector_length(field.kind, 3, 3)?;
            read_array(r)
        })
    }

    pub fn get_vector4(&self, label: u32) -> Result<Option<[f32; 4]>> {
        self.with_single(label, |field, r| {
            vector_length(field.kind, 4, 4)?;
            read_array(r)
        })
    }

    /// A 4x4 matrix, in row-major order.
    pub fn get_matrix4x4(&self, label: u32) -> Result<Option<[f32; 16]>> {
        self.with_single(label, |field, r| {
            vector_length(field.kind, 16, 16)?;
            read_array(r)
        })
    }

    /// A vector or matrix of any size, as a flat list of floats.
    pub fn get_vector_matrix(&self, label: u32) -> Result<Option<Vec<f32>>> {
        self.with_single(label, |field, r| {
            let len = vector_length(field.kind, 0, 16)?;
            read_vec(r, len)
        })
    }

    /// All elements of an integer field, as unsigned values.
    pub fn get_uint_list(&self, label: u32) -> Result<Option<Vec<u64>>> {
        self.with_list(label, |field, r| read_uint(r, field.kind))
    }

    pub fn get_sint_list(&self, label: u32) -> Result<Option<Vec<i64>>> {
        self.with_list(label, |field, r| read_uint(r, field.kind).map(|v| v as i64))
    }

    pub fn get_bool_list(&self, label: u32) -> Result<Option<Vec<bool>>> {
        self.with_list(label, |field, r| read_uint(r, field.kind).map(|v| v != 0))
    }

    pub fn get_f32_list(&self, label: u32) -> Result<Option<Vec<f32>>> {
        self.with_list(label, |field, r| {
            read_float(r, field.kind).map(|v| v as f32)
        })
    }

    pub fn get_f64_list(&self, label: u32) -> Result<Option<Vec<f64>>> {
        self.with_list(label, |field, r| read_float(r, field.kind))
    }

    /// Strings of a field, decoded with the native UTF-16 encoding.
    pub fn get_string_list(&self, label: u32) -> Result<Option<Vec<String>>> {
        self.get_string_list_encoded(label, self.gff.native_encoding())
    }

    /// Strings of a field, decoded with `enc`. A missing singular string reads as one empty string.
    pub fn get_string_list_encoded(
        &self,
        label: u32,
        enc: &'static Encoding,
    ) -> Result<Option<Vec<String>>> {
        let gff = self.gff;
        let Some(field) = self.field(label)? else {
            return Ok(None);
        };
        let Some(mut r) = gff.value_reader(&field)? else {
            return Ok((!field.is_list).then(|| vec![String::new()]));
        };
        let count = gff.list_count(&mut r, &field)?;
        (0..count)
            .map(|_| gff.read_string_value(&field, &mut r, enc))
            .collect::<Result<Vec<String>>>()
            .map(Some)
    }

    /// Talk strings of a field, decoded with the native UTF-16 encoding.
    pub fn get_talk_string_list(&self, label: u32) -> Result<Option<Vec<(u32, String)>>> {
        self.get_talk_string_list_encoded(label, self.gff.native_encoding())
    }

    /// Talk strings of a field, decoding their text with `enc`.
    pub fn get_talk_string_list_encoded(
        &self,
        label: u32,
        enc: &'static Encoding,
    ) -> Result<Option<Vec<(u32, String)>>> {
        let gff = self.gff;
        self.with_list(label, |field, r| {
            if field.kind != FieldType::TlkString {
                return format_err("GFF4: field is not of talk string type");
            }
            gff.read_talk_string(r, enc)
        })
    }

    /// Vectors or matrices of a field, each as a flat list of floats.
    pub fn get_vector_matrix_list(&self, label: u32) -> Result<Option<Vec<Vec<f32>>>> {
        self.with_list(label, |field, r| {
            let len = vector_length(field.kind, 0, 16)?;
            read_vec(r, len)
        })
    }

    /// The elements of a list of 3-vectors as the game's save files store them: 16 bytes each, the last 4
    /// being stale memory. (Other files may pack them in 12; `get_vector_matrix_list` reads those.)
    pub fn get_vector3_list_padded(&self, label: u32) -> Result<Option<Vec<[f32; 3]>>> {
        self.with_list(label, |field, r| {
            vector_length(field.kind, 3, 3)?;
            let vector = read_array::<3>(r)?;
            r.bytes(4)?;
            Ok(vector)
        })
    }

    /// A struct field. `None` if absent or null.
    pub fn get_struct(&self, label: u32) -> Result<Option<Struct<'a>>> {
        let gff = self.gff;
        let Some(field) = self.field(label)? else {
            return Ok(None);
        };
        if field.kind != FieldType::Struct {
            return format_err("GFF4: field is not of struct type");
        }
        if field.is_list {
            return format_err("GFF4: tried reading list as singular value");
        }
        gff.struct_at(&field, field.offset)
    }

    /// A generic field, viewed as a struct. `None` if absent or null.
    pub fn get_generic(&self, label: u32) -> Result<Option<Struct<'a>>> {
        let gff = self.gff;
        let Some(field) = self.field(label)? else {
            return Ok(None);
        };
        if field.kind != FieldType::Generic {
            return format_err("GFF4: field is not of generic type");
        }

        // A list of generics is referenced through a pointer
        let Some(entry) = gff.deref(field.is_list, field.offset)? else {
            return Ok(None);
        };
        let (start, count) = if field.is_list {
            let count = gff.reader(entry as usize).u32()?;
            (add_offset(entry, 4)?, count)
        } else {
            (entry, 1)
        };

        Ok(Some(Struct {
            gff,
            repr: Repr::Generic {
                start,
                count,
                is_reference: field.is_reference,
            },
        }))
    }

    /// The elements of a struct list. Null elements are `None`.
    pub fn get_struct_list(&self, label: u32) -> Result<Option<Vec<Option<Struct<'a>>>>> {
        let gff = self.gff;
        let Some(field) = self.field(label)? else {
            return Ok(None);
        };
        if field.kind != FieldType::Struct {
            return format_err("GFF4: field is not of struct type");
        }
        let Some(list) = field.offset else {
            return Ok(Some(Vec::new()));
        };

        // Unlike scalar values, the list header is read at the raw field offset
        let mut r = gff.reader(list as usize);
        let count = gff.list_count(&mut r, &field)?;
        let stride = if field.is_reference {
            4
        } else {
            gff.template(field.struct_index)?.size as usize
        };

        let mut structs = Vec::new();
        for index in 0..count as usize {
            let element = to_offset(r.pos + index * stride)?;
            structs.push(gff.struct_at(&field, Some(element))?);
        }
        Ok(Some(structs))
    }

    /// The raw bytes of a field's elements, if it has a fixed-size type.
    /// The slice is `count * size` bytes long, in the file's byte order.
    pub fn get_data(&self, label: u32) -> Result<Option<&'a [u8]>> {
        let gff = self.gff;
        let Some(field) = self.field(label)? else {
            return Ok(None);
        };
        let Some(mut r) = gff.value_reader(&field)? else {
            return Ok(None);
        };
        let count = gff.list_count(&mut r, &field)? as usize;
        let size = field.kind.size();
        if size == 0 || count == 0 {
            return Ok(None);
        }
        r.bytes(count * size).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::{UTF_16BE, UTF_16LE, UTF_8};

    // Fixtures ported byte for byte from tests/aurora/gff4file.cpp.
    const SINGLE_VALUES: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x50, 0x43, 0x20, 0x20, 0x54, 0x45, 0x53,
        0x54, 0x56, 0x31, 0x2E, 0x30, 0x01, 0x00, 0x00, 0x00, 0x10, 0x01, 0x00, 0x00, 0x53, 0x54,
        0x43, 0x54, 0x13, 0x00, 0x00, 0x00, 0x2C, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x02, 0x00, 0x00,
        0x00, 0x02, 0x00, 0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x04, 0x00,
        0x00, 0x00, 0x04, 0x01, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x05,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x06, 0x01, 0x00, 0x00,
        0x06, 0x00, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x00, 0x07, 0x01, 0x00, 0x00, 0x07, 0x00, 0x00,
        0x00, 0x16, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x1E, 0x00,
        0x00, 0x00, 0x01, 0x02, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x22, 0x00, 0x00, 0x00, 0x00,
        0x03, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x2A, 0x00, 0x00, 0x00, 0x01, 0x03, 0x00, 0x00,
        0x0C, 0x00, 0x00, 0x00, 0x36, 0x00, 0x00, 0x00, 0x02, 0x03, 0x00, 0x00, 0x0D, 0x00, 0x00,
        0x00, 0x46, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x00, 0x56, 0x00,
        0x00, 0x00, 0x03, 0x03, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x5A, 0x00, 0x00, 0x00, 0x04,
        0x03, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x6A, 0x00, 0x00, 0x00, 0x01, 0x04, 0x00, 0x00,
        0x11, 0x00, 0x00, 0x00, 0xAA, 0x00, 0x00, 0x00, 0x02, 0x02, 0x00, 0x00, 0x12, 0x00, 0x00,
        0x00, 0xB2, 0x00, 0x00, 0x00, 0x02, 0x04, 0x00, 0x00, 0x14, 0x00, 0x00, 0x00, 0xB6, 0x00,
        0x00, 0x00, 0x17, 0xE9, 0x18, 0x00, 0xE8, 0xFF, 0x19, 0x00, 0x00, 0x00, 0xE7, 0xFF, 0xFF,
        0xFF, 0x1A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xE6, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xCD, 0xCC, 0xD8, 0x41, 0x33, 0x33, 0x33, 0x33, 0x33, 0x33, 0x3B, 0x40, 0xCD,
        0xCC, 0xE0, 0x41, 0x9A, 0x99, 0xE1, 0x41, 0x66, 0x66, 0xE2, 0x41, 0xCD, 0xCC, 0xE8, 0x41,
        0x9A, 0x99, 0xE9, 0x41, 0x66, 0x66, 0xEA, 0x41, 0x33, 0x33, 0xEB, 0x41, 0xCD, 0xCC, 0xF0,
        0x41, 0x9A, 0x99, 0xF1, 0x41, 0x66, 0x66, 0xF2, 0x41, 0x33, 0x33, 0xF3, 0x41, 0xC0, 0x00,
        0x00, 0x00, 0xCD, 0xCC, 0xF8, 0x41, 0x9A, 0x99, 0xF9, 0x41, 0x66, 0x66, 0xFA, 0x41, 0x33,
        0x33, 0xFB, 0x41, 0x00, 0x00, 0x20, 0x42, 0x66, 0x66, 0x20, 0x42, 0xCD, 0xCC, 0x20, 0x42,
        0x33, 0x33, 0x21, 0x42, 0x00, 0x00, 0x24, 0x42, 0x66, 0x66, 0x24, 0x42, 0xCD, 0xCC, 0x24,
        0x42, 0x33, 0x33, 0x25, 0x42, 0x00, 0x00, 0x28, 0x42, 0x66, 0x66, 0x28, 0x42, 0xCD, 0xCC,
        0x28, 0x42, 0x33, 0x33, 0x29, 0x42, 0x00, 0x00, 0x2C, 0x42, 0x66, 0x66, 0x2C, 0x42, 0xCD,
        0xCC, 0x2C, 0x42, 0x33, 0x33, 0x2D, 0x42, 0x33, 0x00, 0x00, 0x00, 0xD0, 0x00, 0x00, 0x00,
        0xAE, 0x53, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x46, 0x6F, 0x6F, 0x62, 0x61, 0x72, 0x06,
        0x00, 0x00, 0x00, 0x42, 0x00, 0x61, 0x00, 0x72, 0x00, 0x66, 0x00, 0x6F, 0x00, 0x6F, 0x00,
        0x06, 0x00, 0x00, 0x00, 0x51, 0x00, 0x75, 0x00, 0x75, 0x00, 0x75, 0x00, 0x75, 0x00, 0x78,
        0x00,
    ];

    const LIST_VALUES: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x50, 0x43, 0x20, 0x20, 0x54, 0x45, 0x53,
        0x54, 0x56, 0x31, 0x2E, 0x30, 0x01, 0x00, 0x00, 0x00, 0xF8, 0x00, 0x00, 0x00, 0x53, 0x54,
        0x43, 0x54, 0x11, 0x00, 0x00, 0x00, 0x2C, 0x00, 0x00, 0x00, 0x92, 0x02, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x80, 0x04, 0x00, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x02, 0x00, 0x00,
        0x80, 0x08, 0x00, 0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x03, 0x00, 0x00, 0x80, 0x0C, 0x00,
        0x00, 0x00, 0x04, 0x01, 0x00, 0x00, 0x04, 0x00, 0x00, 0x80, 0x10, 0x00, 0x00, 0x00, 0x05,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x00, 0x80, 0x14, 0x00, 0x00, 0x00, 0x06, 0x01, 0x00, 0x00,
        0x06, 0x00, 0x00, 0x80, 0x18, 0x00, 0x00, 0x00, 0x07, 0x01, 0x00, 0x00, 0x07, 0x00, 0x00,
        0x80, 0x1C, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x08, 0x00, 0x00, 0x80, 0x20, 0x00,
        0x00, 0x00, 0x01, 0x02, 0x00, 0x00, 0x09, 0x00, 0x00, 0x80, 0x24, 0x00, 0x00, 0x00, 0x00,
        0x03, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x80, 0x28, 0x00, 0x00, 0x00, 0x01, 0x03, 0x00, 0x00,
        0x0C, 0x00, 0x00, 0x80, 0x2C, 0x00, 0x00, 0x00, 0x02, 0x03, 0x00, 0x00, 0x0D, 0x00, 0x00,
        0x80, 0x30, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x80, 0x34, 0x00,
        0x00, 0x00, 0x03, 0x03, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x80, 0x38, 0x00, 0x00, 0x00, 0x04,
        0x03, 0x00, 0x00, 0x10, 0x00, 0x00, 0x80, 0x3C, 0x00, 0x00, 0x00, 0x02, 0x02, 0x00, 0x00,
        0x12, 0x00, 0x00, 0x80, 0x40, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x4B, 0x00, 0x00,
        0x00, 0x52, 0x00, 0x00, 0x00, 0x5C, 0x00, 0x00, 0x00, 0x66, 0x00, 0x00, 0x00, 0x76, 0x00,
        0x00, 0x00, 0x86, 0x00, 0x00, 0x00, 0xA2, 0x00, 0x00, 0x00, 0xBE, 0x00, 0x00, 0x00, 0xCE,
        0x00, 0x00, 0x00, 0xEA, 0x00, 0x00, 0x00, 0x12, 0x01, 0x00, 0x00, 0x46, 0x01, 0x00, 0x00,
        0x7A, 0x01, 0x00, 0x00, 0x8A, 0x01, 0x00, 0x00, 0xBE, 0x01, 0x00, 0x00, 0x82, 0x02, 0x00,
        0x00, 0x03, 0x00, 0x00, 0x00, 0x17, 0x18, 0x19, 0x03, 0x00, 0x00, 0x00, 0xE9, 0xE8, 0xE7,
        0x03, 0x00, 0x00, 0x00, 0x21, 0x00, 0x22, 0x00, 0x23, 0x00, 0x03, 0x00, 0x00, 0x00, 0xDF,
        0xFF, 0xDE, 0xFF, 0xDD, 0xFF, 0x03, 0x00, 0x00, 0x00, 0x2B, 0x00, 0x00, 0x00, 0x2C, 0x00,
        0x00, 0x00, 0x2D, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0xD5, 0xFF, 0xFF, 0xFF, 0xD4,
        0xFF, 0xFF, 0xFF, 0xD3, 0xFF, 0xFF, 0xFF, 0x03, 0x00, 0x00, 0x00, 0x35, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x36, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x37, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0xCB, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xCA, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xC9, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0x03, 0x00, 0x00, 0x00, 0x66, 0x66, 0x74, 0x42, 0x66, 0x66, 0x78, 0x42,
        0x66, 0x66, 0x7C, 0x42, 0x03, 0x00, 0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x66, 0xC6, 0x51,
        0x40, 0x66, 0x66, 0x66, 0x66, 0x66, 0x06, 0x52, 0x40, 0x66, 0x66, 0x66, 0x66, 0x66, 0x46,
        0x52, 0x40, 0x03, 0x00, 0x00, 0x00, 0x33, 0x33, 0xA2, 0x42, 0x66, 0x66, 0xA2, 0x42, 0x9A,
        0x99, 0xA2, 0x42, 0x33, 0x33, 0xA4, 0x42, 0x66, 0x66, 0xA4, 0x42, 0x9A, 0x99, 0xA4, 0x42,
        0x33, 0x33, 0xA6, 0x42, 0x66, 0x66, 0xA6, 0x42, 0x9A, 0x99, 0xA6, 0x42, 0x03, 0x00, 0x00,
        0x00, 0x33, 0x33, 0xB6, 0x42, 0x66, 0x66, 0xB6, 0x42, 0x9A, 0x99, 0xB6, 0x42, 0xCD, 0xCC,
        0xB6, 0x42, 0x33, 0x33, 0xB8, 0x42, 0x66, 0x66, 0xB8, 0x42, 0x9A, 0x99, 0xB8, 0x42, 0xCD,
        0xCC, 0xB8, 0x42, 0x33, 0x33, 0xBA, 0x42, 0x66, 0x66, 0xBA, 0x42, 0x9A, 0x99, 0xBA, 0x42,
        0xCD, 0xCC, 0xBA, 0x42, 0x03, 0x00, 0x00, 0x00, 0x33, 0x33, 0xCA, 0x42, 0x66, 0x66, 0xCA,
        0x42, 0x9A, 0x99, 0xCA, 0x42, 0xCD, 0xCC, 0xCA, 0x42, 0x33, 0x33, 0xCC, 0x42, 0x66, 0x66,
        0xCC, 0x42, 0x9A, 0x99, 0xCC, 0x42, 0xCD, 0xCC, 0xCC, 0x42, 0x33, 0x33, 0xCE, 0x42, 0x66,
        0x66, 0xCE, 0x42, 0x9A, 0x99, 0xCE, 0x42, 0xCD, 0xCC, 0xCE, 0x42, 0x03, 0x00, 0x00, 0x00,
        0x92, 0x02, 0x00, 0x00, 0xA2, 0x02, 0x00, 0x00, 0xB2, 0x02, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x00, 0x33, 0x33, 0xDE, 0x42, 0x66, 0x66, 0xDE, 0x42, 0x9A, 0x99, 0xDE, 0x42, 0xCD, 0xCC,
        0xDE, 0x42, 0x33, 0x33, 0xE0, 0x42, 0x66, 0x66, 0xE0, 0x42, 0x9A, 0x99, 0xE0, 0x42, 0xCD,
        0xCC, 0xE0, 0x42, 0x33, 0x33, 0xE2, 0x42, 0x66, 0x66, 0xE2, 0x42, 0x9A, 0x99, 0xE2, 0x42,
        0xCD, 0xCC, 0xE2, 0x42, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF0, 0x42, 0x33, 0x33, 0xF0,
        0x42, 0x66, 0x66, 0xF0, 0x42, 0x9A, 0x99, 0xF0, 0x42, 0x00, 0x00, 0xF2, 0x42, 0x33, 0x33,
        0xF2, 0x42, 0x66, 0x66, 0xF2, 0x42, 0x9A, 0x99, 0xF2, 0x42, 0x00, 0x00, 0xF4, 0x42, 0x33,
        0x33, 0xF4, 0x42, 0x66, 0x66, 0xF4, 0x42, 0x9A, 0x99, 0xF4, 0x42, 0x00, 0x00, 0xF6, 0x42,
        0x33, 0x33, 0xF6, 0x42, 0x66, 0x66, 0xF6, 0x42, 0x9A, 0x99, 0xF6, 0x42, 0x00, 0x00, 0x02,
        0x43, 0x9A, 0x19, 0x02, 0x43, 0x33, 0x33, 0x02, 0x43, 0xCD, 0x4C, 0x02, 0x43, 0x00, 0x00,
        0x03, 0x43, 0x9A, 0x19, 0x03, 0x43, 0x33, 0x33, 0x03, 0x43, 0xCD, 0x4C, 0x03, 0x43, 0x00,
        0x00, 0x04, 0x43, 0x9A, 0x19, 0x04, 0x43, 0x33, 0x33, 0x04, 0x43, 0xCD, 0x4C, 0x04, 0x43,
        0x00, 0x00, 0x05, 0x43, 0x9A, 0x19, 0x05, 0x43, 0x33, 0x33, 0x05, 0x43, 0xCD, 0x4C, 0x05,
        0x43, 0x00, 0x00, 0x0C, 0x43, 0x9A, 0x19, 0x0C, 0x43, 0x33, 0x33, 0x0C, 0x43, 0xCD, 0x4C,
        0x0C, 0x43, 0x00, 0x00, 0x0D, 0x43, 0x9A, 0x19, 0x0D, 0x43, 0x33, 0x33, 0x0D, 0x43, 0xCD,
        0x4C, 0x0D, 0x43, 0x00, 0x00, 0x0E, 0x43, 0x9A, 0x19, 0x0E, 0x43, 0x33, 0x33, 0x0E, 0x43,
        0xCD, 0x4C, 0x0E, 0x43, 0x00, 0x00, 0x0F, 0x43, 0x9A, 0x19, 0x0F, 0x43, 0x33, 0x33, 0x0F,
        0x43, 0xCD, 0x4C, 0x0F, 0x43, 0x03, 0x00, 0x00, 0x00, 0xAE, 0x53, 0x00, 0x00, 0xAE, 0x63,
        0x00, 0x00, 0xAE, 0x73, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x42, 0x00, 0x61, 0x00, 0x72,
        0x00, 0x30, 0x00, 0x30, 0x00, 0x31, 0x00, 0x06, 0x00, 0x00, 0x00, 0x42, 0x00, 0x61, 0x00,
        0x72, 0x00, 0x30, 0x00, 0x30, 0x00, 0x32, 0x00, 0x06, 0x00, 0x00, 0x00, 0x42, 0x00, 0x61,
        0x00, 0x72, 0x00, 0x30, 0x00, 0x30, 0x00, 0x33, 0x00,
    ];

    const REF_VALUES: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x50, 0x43, 0x20, 0x20, 0x54, 0x45, 0x53,
        0x54, 0x56, 0x31, 0x2E, 0x30, 0x01, 0x00, 0x00, 0x00, 0x10, 0x01, 0x00, 0x00, 0x53, 0x54,
        0x43, 0x54, 0x13, 0x00, 0x00, 0x00, 0x2C, 0x00, 0x00, 0x00, 0x18, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x20, 0x04, 0x00, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x02, 0x00, 0x00,
        0x20, 0x08, 0x00, 0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x03, 0x00, 0x00, 0x20, 0x0C, 0x00,
        0x00, 0x00, 0x04, 0x01, 0x00, 0x00, 0x04, 0x00, 0x00, 0x20, 0x10, 0x00, 0x00, 0x00, 0x05,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x00, 0x20, 0x14, 0x00, 0x00, 0x00, 0x06, 0x01, 0x00, 0x00,
        0x06, 0x00, 0x00, 0x20, 0x18, 0x00, 0x00, 0x00, 0x07, 0x01, 0x00, 0x00, 0x07, 0x00, 0x00,
        0x20, 0x1C, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x08, 0x00, 0x00, 0x20, 0x20, 0x00,
        0x00, 0x00, 0x01, 0x02, 0x00, 0x00, 0x09, 0x00, 0x00, 0x20, 0x24, 0x00, 0x00, 0x00, 0x00,
        0x03, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x20, 0x28, 0x00, 0x00, 0x00, 0x01, 0x03, 0x00, 0x00,
        0x0C, 0x00, 0x00, 0x20, 0x2C, 0x00, 0x00, 0x00, 0x02, 0x03, 0x00, 0x00, 0x0D, 0x00, 0x00,
        0x20, 0x30, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x20, 0x34, 0x00,
        0x00, 0x00, 0x03, 0x03, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x20, 0x38, 0x00, 0x00, 0x00, 0x04,
        0x03, 0x00, 0x00, 0x10, 0x00, 0x00, 0x20, 0x3C, 0x00, 0x00, 0x00, 0x01, 0x04, 0x00, 0x00,
        0x11, 0x00, 0x00, 0x20, 0x40, 0x00, 0x00, 0x00, 0x02, 0x02, 0x00, 0x00, 0x12, 0x00, 0x00,
        0x20, 0x44, 0x00, 0x00, 0x00, 0x02, 0x04, 0x00, 0x00, 0x14, 0x00, 0x00, 0x20, 0x48, 0x00,
        0x00, 0x00, 0x4C, 0x00, 0x00, 0x00, 0x4D, 0x00, 0x00, 0x00, 0x4E, 0x00, 0x00, 0x00, 0x50,
        0x00, 0x00, 0x00, 0x52, 0x00, 0x00, 0x00, 0x56, 0x00, 0x00, 0x00, 0x5A, 0x00, 0x00, 0x00,
        0x62, 0x00, 0x00, 0x00, 0x6A, 0x00, 0x00, 0x00, 0x6E, 0x00, 0x00, 0x00, 0x76, 0x00, 0x00,
        0x00, 0x82, 0x00, 0x00, 0x00, 0x92, 0x00, 0x00, 0x00, 0xA2, 0x00, 0x00, 0x00, 0xB2, 0x00,
        0x00, 0x00, 0xC2, 0x00, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x0A, 0x01, 0x00, 0x00, 0x0E,
        0x01, 0x00, 0x00, 0x17, 0xE9, 0x18, 0x00, 0xE8, 0xFF, 0x19, 0x00, 0x00, 0x00, 0xE7, 0xFF,
        0xFF, 0xFF, 0x1A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xE6, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0xCD, 0xCC, 0xD8, 0x41, 0x33, 0x33, 0x33, 0x33, 0x33, 0x33, 0x3B, 0x40,
        0xCD, 0xCC, 0xE0, 0x41, 0x9A, 0x99, 0xE1, 0x41, 0x66, 0x66, 0xE2, 0x41, 0xCD, 0xCC, 0xE8,
        0x41, 0x9A, 0x99, 0xE9, 0x41, 0x66, 0x66, 0xEA, 0x41, 0x33, 0x33, 0xEB, 0x41, 0xCD, 0xCC,
        0xF0, 0x41, 0x9A, 0x99, 0xF1, 0x41, 0x66, 0x66, 0xF2, 0x41, 0x33, 0x33, 0xF3, 0x41, 0x06,
        0x00, 0x00, 0x00, 0x42, 0x00, 0x61, 0x00, 0x72, 0x00, 0x66, 0x00, 0x6F, 0x00, 0x6F, 0x00,
        0xCD, 0xCC, 0xF8, 0x41, 0x9A, 0x99, 0xF9, 0x41, 0x66, 0x66, 0xFA, 0x41, 0x33, 0x33, 0xFB,
        0x41, 0x00, 0x00, 0x20, 0x42, 0x66, 0x66, 0x20, 0x42, 0xCD, 0xCC, 0x20, 0x42, 0x33, 0x33,
        0x21, 0x42, 0x00, 0x00, 0x24, 0x42, 0x66, 0x66, 0x24, 0x42, 0xCD, 0xCC, 0x24, 0x42, 0x33,
        0x33, 0x25, 0x42, 0x00, 0x00, 0x28, 0x42, 0x66, 0x66, 0x28, 0x42, 0xCD, 0xCC, 0x28, 0x42,
        0x33, 0x33, 0x29, 0x42, 0x00, 0x00, 0x2C, 0x42, 0x66, 0x66, 0x2C, 0x42, 0xCD, 0xCC, 0x2C,
        0x42, 0x33, 0x33, 0x2D, 0x42, 0x33, 0x00, 0x00, 0x00, 0x18, 0x01, 0x00, 0x00, 0xAE, 0x53,
        0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x46, 0x6F, 0x6F, 0x62, 0x61, 0x72, 0x06, 0x00, 0x00,
        0x00, 0x51, 0x00, 0x75, 0x00, 0x75, 0x00, 0x75, 0x00, 0x75, 0x00, 0x78, 0x00,
    ];

    const STRUCTS: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x50, 0x43, 0x20, 0x20, 0x54, 0x45, 0x53,
        0x54, 0x56, 0x31, 0x2E, 0x30, 0x03, 0x00, 0x00, 0x00, 0xA0, 0x00, 0x00, 0x00, 0x53, 0x43,
        0x54, 0x31, 0x04, 0x00, 0x00, 0x00, 0x4C, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x53,
        0x43, 0x54, 0x32, 0x02, 0x00, 0x00, 0x00, 0x7C, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
        0x53, 0x43, 0x54, 0x33, 0x01, 0x00, 0x00, 0x00, 0x94, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01,
        0x00, 0x00, 0x01, 0x00, 0x00, 0x40, 0x01, 0x00, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x01,
        0x00, 0x00, 0x40, 0x03, 0x00, 0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x40,
        0x05, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x02, 0x00, 0x00, 0x02, 0x00, 0x00, 0x40, 0x01, 0x00, 0x00, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x17, 0x18, 0x19, 0x1A, 0x1B,
        0x1C, 0x1D,
    ];

    const LISTS: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x50, 0x43, 0x20, 0x20, 0x54, 0x45, 0x53,
        0x54, 0x56, 0x31, 0x2E, 0x30, 0x03, 0x00, 0x00, 0x00, 0x88, 0x00, 0x00, 0x00, 0x53, 0x43,
        0x54, 0x31, 0x02, 0x00, 0x00, 0x00, 0x4C, 0x00, 0x00, 0x00, 0x2A, 0x00, 0x00, 0x00, 0x53,
        0x43, 0x54, 0x32, 0x02, 0x00, 0x00, 0x00, 0x64, 0x00, 0x00, 0x00, 0x0B, 0x00, 0x00, 0x00,
        0x53, 0x43, 0x54, 0x33, 0x01, 0x00, 0x00, 0x00, 0x7C, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01,
        0x00, 0x00, 0x01, 0x00, 0x00, 0xC0, 0x01, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x00, 0x00, 0x02, 0x00, 0x00, 0xC0,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x17, 0x05, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x18, 0x0E, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00, 0x19, 0x1A, 0x1B, 0x19, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
        0x1C, 0x1D, 0x1E, 0x24, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x1F, 0x20,
    ];

    const STRUCTS_REF: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x50, 0x43, 0x20, 0x20, 0x54, 0x45, 0x53,
        0x54, 0x56, 0x31, 0x2E, 0x30, 0x03, 0x00, 0x00, 0x00, 0xA0, 0x00, 0x00, 0x00, 0x53, 0x43,
        0x54, 0x31, 0x04, 0x00, 0x00, 0x00, 0x4C, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x53,
        0x43, 0x54, 0x32, 0x02, 0x00, 0x00, 0x00, 0x7C, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00,
        0x53, 0x43, 0x54, 0x33, 0x01, 0x00, 0x00, 0x00, 0x94, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01,
        0x00, 0x00, 0x01, 0x00, 0x00, 0x40, 0x01, 0x00, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x01,
        0x00, 0x00, 0x40, 0x06, 0x00, 0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x40,
        0x0B, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x02, 0x00, 0x00, 0x02, 0x00, 0x00, 0x60, 0x01, 0x00, 0x00, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x17, 0x18, 0x10, 0x00, 0x00,
        0x00, 0x19, 0x10, 0x00, 0x00, 0x00, 0x1A, 0x10, 0x00, 0x00, 0x00, 0x1B,
    ];

    const LISTS_REF: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x50, 0x43, 0x20, 0x20, 0x54, 0x45, 0x53,
        0x54, 0x56, 0x31, 0x2E, 0x30, 0x03, 0x00, 0x00, 0x00, 0x88, 0x00, 0x00, 0x00, 0x53, 0x43,
        0x54, 0x31, 0x02, 0x00, 0x00, 0x00, 0x4C, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x00, 0x00, 0x53,
        0x43, 0x54, 0x32, 0x02, 0x00, 0x00, 0x00, 0x64, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00,
        0x53, 0x43, 0x54, 0x33, 0x01, 0x00, 0x00, 0x00, 0x7C, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01,
        0x00, 0x00, 0x01, 0x00, 0x00, 0xC0, 0x01, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x00, 0x00, 0x02, 0x00, 0x00, 0xE0,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x17, 0x05, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x18, 0x0E, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x00, 0x00, 0x19, 0x1F, 0x00,
        0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x00, 0x00, 0x1A,
        0x30, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x00,
        0x00, 0x1B,
    ];

    const GENERIC: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x30, 0x50, 0x43, 0x20, 0x20, 0x54, 0x45, 0x53,
        0x54, 0x56, 0x31, 0x2E, 0x30, 0x02, 0x00, 0x00, 0x00, 0x6C, 0x00, 0x00, 0x00, 0x53, 0x43,
        0x54, 0x31, 0x03, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x00, 0x53,
        0x43, 0x54, 0x32, 0x01, 0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00,
        0x00, 0xFF, 0xFF, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0xFF, 0xFF,
        0x00, 0xA0, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x17, 0x01, 0x00, 0x00, 0x40, 0x18, 0x0E, 0x00,
        0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2A, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x2B, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2C, 0x00, 0x00, 0x00,
        0x19, 0x1A, 0x1B,
    ];

    const SHARED: &[u8] = &[
        0x47, 0x46, 0x46, 0x20, 0x56, 0x34, 0x2E, 0x31, 0x50, 0x43, 0x20, 0x20, 0x54, 0x45, 0x53,
        0x54, 0x56, 0x31, 0x2E, 0x30, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x58, 0x00,
        0x00, 0x00, 0x4C, 0x00, 0x00, 0x00, 0x53, 0x54, 0x43, 0x54, 0x02, 0x00, 0x00, 0x00, 0x34,
        0x00, 0x00, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x17, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x6F,
        0x6F, 0x62, 0x61, 0x72, 0x00,
    ];

    /// Common V4.0 PC header: "TEST" file type, "V1.0" type version.
    fn file_header(version: &[u8; 4], struct_count: u32, data_offset: u32) -> Vec<u8> {
        let mut out = b"GFF ".to_vec();
        out.extend_from_slice(version);
        out.extend_from_slice(b"PC  ");
        out.extend_from_slice(b"TEST");
        out.extend_from_slice(b"V1.0");
        out.extend_from_slice(&struct_count.to_le_bytes());
        out.extend_from_slice(&data_offset.to_le_bytes());
        out
    }

    /// A V4.0 PC file with one template, which has no fields, and no data.
    fn empty_file() -> Vec<u8> {
        let mut out = file_header(b"V4.0", 1, 0x2C);
        out.extend_from_slice(b"STCT");
        out.extend_from_slice(&0u32.to_le_bytes()); // field count
        out.extend_from_slice(&NO_OFFSET.to_le_bytes()); // field table
        out.extend_from_slice(&0u32.to_le_bytes()); // struct size
        out
    }

    /// A V4.0 PC file with one struct holding a uint8 and a float32.
    fn minimal_file() -> Vec<u8> {
        let mut out = file_header(b"V4.0", 1, 0x44);
        out.extend_from_slice(b"STCT");
        out.extend_from_slice(&2u32.to_le_bytes()); // field count
        out.extend_from_slice(&0x2Cu32.to_le_bytes()); // field table
        out.extend_from_slice(&8u32.to_le_bytes()); // struct size
        for (label, type_code, offset) in [(256u32, 0u32, 0u32), (512, 8, 4)] {
            out.extend_from_slice(&label.to_le_bytes());
            out.extend_from_slice(&type_code.to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
        }
        out.extend_from_slice(&[0x17, 0, 0, 0]);
        out.extend_from_slice(&1.5f32.to_le_bytes());
        out
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!((actual - expected).abs() < 1e-4, "{actual} != {expected}");
    }

    fn assert_all_close(actual: &[f32], expected: &[f32]) {
        assert_eq!(actual.len(), expected.len());
        for (a, e) in actual.iter().zip(expected) {
            assert_close(*a, *e);
        }
    }

    #[test]
    fn rejects_bad_magic() {
        let mut data = empty_file();
        data[0] = b'X';
        assert!(matches!(Gff4::parse(data), Err(Error::Format(_))));
    }

    #[test]
    fn rejects_unknown_version() {
        let mut data = empty_file();
        data[4..8].copy_from_slice(b"V3.2");
        assert!(matches!(Gff4::parse(data), Err(Error::Unsupported(_))));
    }

    #[test]
    fn rejects_zero_structs() {
        let data = file_header(b"V4.0", 0, 0x1C);
        assert!(matches!(Gff4::parse(data), Err(Error::Format(_))));
    }

    #[test]
    fn enforces_type() {
        assert!(Gff4::parse_with_type(empty_file(), tag(b"TEST")).is_ok());
        assert!(matches!(
            Gff4::parse_with_type(empty_file(), tag(b"NOPE")),
            Err(Error::Format(_))
        ));
    }

    #[test]
    fn reads_header() {
        let gff = Gff4::parse(empty_file()).unwrap();
        assert_eq!(gff.version(), Version::V40);
        assert_eq!(gff.type_id(), tag(b"TEST"));
        assert_eq!(gff.type_version(), tag(b"V1.0"));
        assert_eq!(gff.platform(), tag(b"PC  "));
        assert!(!gff.is_big_endian());
        assert_eq!(gff.native_encoding(), UTF_16LE);
        assert_eq!(gff.top_level().label(), tag(b"STCT"));
    }

    #[test]
    fn minimal_struct() {
        let gff = Gff4::parse(minimal_file()).unwrap();
        let top = gff.top_level();

        assert_eq!(top.fields().unwrap().len(), 2);
        assert_eq!(top.get_uint(256).unwrap(), Some(0x17));
        assert_eq!(top.get_f32(512).unwrap(), Some(1.5));
        assert_eq!(top.get_uint(999).unwrap(), None);
    }

    #[test]
    fn truncated_data_is_an_error() {
        let mut data = minimal_file();
        data.truncate(data.len() - 2);
        let gff = Gff4::parse(data).unwrap();
        assert!(gff.top_level().get_f32(512).is_err());
    }

    #[test]
    fn utf16_header_is_detected() {
        // "GFF " and "V4.0" stored as UTF-16LE, followed by the usual fields
        let mut data: Vec<u8> = "GFF ".bytes().flat_map(|c| [c, 0]).collect();
        data.extend("V4.0".bytes().flat_map(|c| [c, 0]));
        data.extend_from_slice(b"PC  TEST");
        data.extend_from_slice(b"V1.0");
        data.extend_from_slice(&1u32.to_le_bytes());
        data.extend_from_slice(&0x34u32.to_le_bytes());
        data.extend_from_slice(b"STCT");
        data.extend_from_slice(&[0; 12]);

        let gff = Gff4::parse(data).unwrap();
        assert_eq!(gff.version(), Version::V40);
        assert_eq!(gff.type_id(), tag(b"TEST"));
        assert_eq!(gff.platform(), tag(b"PC  "));
    }

    #[test]
    fn version_41_big_endian_with_shared_strings() {
        let mut out = b"GFF ".to_vec();
        out.extend_from_slice(b"V4.1");
        out.extend_from_slice(b"PS3 ");
        out.extend_from_slice(b"TEST");
        out.extend_from_slice(b"V1.0");
        out.extend_from_slice(&1u32.to_be_bytes()); // struct count
        out.extend_from_slice(&1u32.to_be_bytes()); // shared string count
        out.extend_from_slice(&52u32.to_be_bytes()); // shared string offset
        out.extend_from_slice(&52u32.to_be_bytes()); // data offset
        out.extend_from_slice(b"STCT");
        out.extend_from_slice(&0u32.to_be_bytes()); // field count
        out.extend_from_slice(&NO_OFFSET.to_be_bytes()); // field table
        out.extend_from_slice(&0u32.to_be_bytes()); // struct size
        out.extend_from_slice(b"Foobar\0");

        let gff = Gff4::parse(out).unwrap();
        assert_eq!(gff.version(), Version::V41);
        assert!(gff.is_big_endian());
        assert_eq!(gff.native_encoding(), UTF_16BE);
        assert_eq!(
            gff.shared_strings.as_deref(),
            Some(&["Foobar".to_string()][..])
        );
    }

    #[test]
    fn nds_fixed_point() {
        assert_close(nds_fixed(0x0000_5300) as f32, 5.1875);
        assert_close(nds_fixed(0x0000_5000) as f32, 5.0);
        assert_close(nds_fixed(0xFFFF_F000) as f32, -1.0);
        assert_eq!(nds_fixed(0x8000_0000), -524_288.0);
    }

    #[test]
    fn from_reader_reads_all_bytes() {
        let gff = Gff4::from_reader(std::io::Cursor::new(minimal_file())).unwrap();
        assert_eq!(gff.top_level().get_uint(256).unwrap(), Some(0x17));
    }

    // --- Single values ---

    #[test]
    fn single_header() {
        let gff = Gff4::parse(SINGLE_VALUES).unwrap();
        assert_eq!(gff.type_id(), tag(b"TEST"));
        assert_eq!(gff.type_version(), tag(b"V1.0"));
        assert_eq!(gff.platform(), tag(b"PC  "));
        assert_eq!(gff.top_level().label(), tag(b"STCT"));
        assert_eq!(gff.top_level().fields().unwrap().len(), 19);
    }

    #[test]
    fn single_field_types() {
        const EXPECTED: [(u32, FieldType); 19] = [
            (256, FieldType::Uint8),
            (257, FieldType::Sint8),
            (258, FieldType::Uint16),
            (259, FieldType::Sint16),
            (260, FieldType::Uint32),
            (261, FieldType::Sint32),
            (262, FieldType::Uint64),
            (263, FieldType::Sint64),
            (512, FieldType::Float32),
            (513, FieldType::Float64),
            (514, FieldType::NdsFixed),
            (768, FieldType::Vector3f),
            (769, FieldType::Vector4f),
            (770, FieldType::Quaternionf),
            (771, FieldType::Color4f),
            (772, FieldType::Matrix4x4f),
            (1024, FieldType::String),
            (1025, FieldType::TlkString),
            (1026, FieldType::AsciiString),
        ];

        let gff = Gff4::parse(SINGLE_VALUES).unwrap();
        let top = gff.top_level();
        for (label, kind) in EXPECTED {
            let field = top.field(label).unwrap().unwrap();
            assert_eq!(field.kind, kind, "label {label}");
            assert!(!field.is_list);
        }
        assert!(top.field(9999).unwrap().is_none());
    }

    #[test]
    fn single_integers() {
        let gff = Gff4::parse(SINGLE_VALUES).unwrap();
        let top = gff.top_level();

        assert_eq!(top.get_uint(256).unwrap(), Some(23));
        assert_eq!(top.get_uint(258).unwrap(), Some(24));
        assert_eq!(top.get_uint(260).unwrap(), Some(25));
        assert_eq!(top.get_uint(262).unwrap(), Some(26));

        // Signed values come back sign-extended
        assert_eq!(top.get_uint(257).unwrap(), Some((-23i64) as u64));
        assert_eq!(top.get_uint(259).unwrap(), Some((-24i64) as u64));
        assert_eq!(top.get_uint(261).unwrap(), Some((-25i64) as u64));
        assert_eq!(top.get_uint(263).unwrap(), Some((-26i64) as u64));

        assert_eq!(top.get_uint(9999).unwrap(), None);
        assert!(top.get_uint(1024).is_err());

        assert_eq!(top.get_sint(256).unwrap(), Some(23));
        assert_eq!(top.get_sint(257).unwrap(), Some(-23));
        assert_eq!(top.get_sint(259).unwrap(), Some(-24));
        assert_eq!(top.get_sint(261).unwrap(), Some(-25));
        assert_eq!(top.get_sint(263).unwrap(), Some(-26));
        assert_eq!(top.get_sint(9999).unwrap(), None);
        assert!(top.get_sint(1024).is_err());
    }

    #[test]
    fn single_bools() {
        let gff = Gff4::parse(SINGLE_VALUES).unwrap();
        let top = gff.top_level();
        for label in 256..=263 {
            assert_eq!(top.get_bool(label).unwrap(), Some(true), "label {label}");
        }
        assert_eq!(top.get_bool(9999).unwrap(), None);
        assert!(top.get_bool(1024).is_err());
    }

    #[test]
    fn single_floats() {
        let gff = Gff4::parse(SINGLE_VALUES).unwrap();
        let top = gff.top_level();

        assert_close(top.get_f32(512).unwrap().unwrap(), 27.1);
        assert_close(top.get_f32(513).unwrap().unwrap(), 27.2);
        assert_close(top.get_f32(514).unwrap().unwrap(), 5.23);
        assert!((top.get_f64(513).unwrap().unwrap() - 27.2).abs() < 1e-4);
        assert_eq!(top.get_f32(9999).unwrap(), None);
        assert!(top.get_f32(1024).is_err());
    }

    /// A length-prefixed string: the u32 length, then the raw bytes.
    fn counted(length: u32, data: &[u8]) -> Vec<u8> {
        let mut out = length.to_le_bytes().to_vec();
        out.extend_from_slice(data);
        out
    }

    /// The UTF-16 code units, in the given byte order.
    fn utf16(units: &[u16], big_endian: bool) -> Vec<u8> {
        units
            .iter()
            .flat_map(|u| {
                if big_endian {
                    u.to_be_bytes()
                } else {
                    u.to_le_bytes()
                }
            })
            .collect()
    }

    fn reader(bytes: &[u8]) -> Reader<'_> {
        Reader {
            data: bytes,
            pos: 0,
            big_endian: false,
        }
    }

    #[test]
    fn counted_string_drops_trailing_nul() {
        let bytes = counted(7, b"Foobar\0");
        let mut r = reader(&bytes);
        assert_eq!(read_counted_string(&mut r, UTF_8).unwrap(), "Foobar");
        assert_eq!(r.pos, bytes.len());
    }

    #[test]
    fn counted_string_stops_at_first_nul() {
        // "Foo", a NUL, then bytes that are not valid UTF-8.
        let bytes = counted(8, b"Foo\0\xFF\xFEjk");
        let mut r = reader(&bytes);
        assert_eq!(read_counted_string(&mut r, UTF_8).unwrap(), "Foo");
        assert_eq!(r.pos, bytes.len());
    }

    #[test]
    fn counted_string_empty() {
        for bytes in [counted(0, b""), counted(1, b"\0"), counted(3, b"\0\0\0")] {
            let mut r = reader(&bytes);
            assert_eq!(read_counted_string(&mut r, UTF_8).unwrap(), "");
        }
    }

    #[test]
    fn counted_utf16_drops_trailing_nul() {
        for big_endian in [false, true] {
            let units: Vec<u16> = "Barfoo".encode_utf16().chain([0]).collect();
            let enc = if big_endian { UTF_16BE } else { UTF_16LE };
            let bytes = counted(units.len() as u32, &utf16(&units, big_endian));
            let mut r = reader(&bytes);
            assert_eq!(read_counted_string(&mut r, enc).unwrap(), "Barfoo");
            assert_eq!(r.pos, bytes.len());
        }
    }

    #[test]
    fn counted_utf16_stops_at_first_nul_unit() {
        // 'A', a NUL code unit, then an unpaired surrogate and more text.
        let units = [0x0041, 0x0000, 0xD800, 0x0042];
        for big_endian in [false, true] {
            let enc = if big_endian { UTF_16BE } else { UTF_16LE };
            let bytes = counted(units.len() as u32, &utf16(&units, big_endian));
            let mut r = reader(&bytes);
            assert_eq!(read_counted_string(&mut r, enc).unwrap(), "A");
        }
    }

    #[test]
    fn counted_utf16_zero_byte_in_a_character_is_not_a_nul() {
        // U+0100 has a zero byte (but not a zero code unit), then a real NUL.
        let units = [0x0100, 0x0000, 0xD800];
        for big_endian in [false, true] {
            let enc = if big_endian { UTF_16BE } else { UTF_16LE };
            let bytes = counted(units.len() as u32, &utf16(&units, big_endian));
            let mut r = reader(&bytes);
            assert_eq!(read_counted_string(&mut r, enc).unwrap(), "\u{100}");
        }
    }

    #[test]
    fn counted_utf16_empty() {
        for big_endian in [false, true] {
            let bytes = counted(1, &utf16(&[0], big_endian));
            let mut r = reader(&bytes);
            let enc = if big_endian { UTF_16BE } else { UTF_16LE };
            assert_eq!(read_counted_string(&mut r, enc).unwrap(), "");
        }
    }

    #[test]
    fn ascii_string_stops_at_first_nul() {
        let bytes = counted(7, b"Foobar\0");
        let mut r = reader(&bytes);
        assert_eq!(read_ascii(&mut r).unwrap(), "Foobar");

        let bytes = counted(5, b"Foo\0\xFF");
        let mut r = reader(&bytes);
        assert_eq!(read_ascii(&mut r).unwrap(), "Foo");
    }

    #[test]
    fn single_strings() {
        let gff = Gff4::parse(SINGLE_VALUES).unwrap();
        let top = gff.top_level();

        assert_eq!(top.get_string(1024).unwrap().as_deref(), Some("Barfoo"));
        assert_eq!(top.get_string(1026).unwrap().as_deref(), Some("Foobar"));
        assert_eq!(top.get_string(9999).unwrap(), None);
        assert!(top.get_string(512).is_err());

        assert_eq!(
            top.get_string_encoded(1024, UTF_16LE).unwrap().as_deref(),
            Some("Barfoo")
        );
        assert_eq!(
            top.get_string_encoded(1026, UTF_8).unwrap().as_deref(),
            Some("Foobar")
        );
        assert!(top.get_string_encoded(512, UTF_8).is_err());
    }

    #[test]
    fn single_talk_strings() {
        let gff = Gff4::parse(SINGLE_VALUES).unwrap();
        let top = gff.top_level();

        assert_eq!(
            top.get_talk_string(1025).unwrap(),
            Some((51, "Quuuux".to_string()))
        );
        assert_eq!(
            top.get_talk_string_encoded(1025, UTF_16LE).unwrap(),
            Some((51, "Quuuux".to_string()))
        );
        assert_eq!(top.get_talk_string(9999).unwrap(), None);
        assert!(top.get_talk_string(512).is_err());
    }

    #[test]
    fn single_vectors() {
        let gff = Gff4::parse(SINGLE_VALUES).unwrap();
        let top = gff.top_level();

        assert_all_close(&top.get_vector3(768).unwrap().unwrap(), &[28.1, 28.2, 28.3]);
        assert_all_close(
            &top.get_vector4(769).unwrap().unwrap(),
            &[29.1, 29.2, 29.3, 29.4],
        );
        assert_all_close(
            &top.get_vector4(770).unwrap().unwrap(),
            &[30.1, 30.2, 30.3, 30.4],
        );
        assert_all_close(
            &top.get_vector4(771).unwrap().unwrap(),
            &[31.1, 31.2, 31.3, 31.4],
        );
        assert_all_close(
            &top.get_matrix4x4(772).unwrap().unwrap(),
            &[
                40.0, 40.1, 40.2, 40.3, 41.0, 41.1, 41.2, 41.3, 42.0, 42.1, 42.2, 42.3, 43.0, 43.1,
                43.2, 43.3,
            ],
        );

        assert_eq!(top.get_vector3(9999).unwrap(), None);
        assert!(top.get_vector3(1024).is_err());
        assert!(top.get_vector3(769).is_err(), "a vector4 is not a vector3");
        assert!(top.get_matrix4x4(768).is_err(), "a vector3 is not a matrix");
    }

    #[test]
    fn single_vector_matrices() {
        let gff = Gff4::parse(SINGLE_VALUES).unwrap();
        let top = gff.top_level();

        assert_all_close(
            &top.get_vector_matrix(768).unwrap().unwrap(),
            &[28.1, 28.2, 28.3],
        );
        assert_eq!(top.get_vector_matrix(769).unwrap().unwrap().len(), 4);
        assert_eq!(top.get_vector_matrix(770).unwrap().unwrap().len(), 4);
        assert_eq!(top.get_vector_matrix(771).unwrap().unwrap().len(), 4);
        assert_eq!(top.get_vector_matrix(772).unwrap().unwrap().len(), 16);
        assert_eq!(top.get_vector_matrix(9999).unwrap(), None);
        assert!(top.get_vector_matrix(1024).is_err());
    }

    #[test]
    fn single_data() {
        let gff = Gff4::parse(SINGLE_VALUES).unwrap();
        let top = gff.top_level();

        // Three consecutive floats, as stored in the file
        assert_eq!(top.get_data(768).unwrap().unwrap().len(), 12);
        assert_eq!(top.get_data(9999).unwrap(), None);
        // A string's raw form is its 4-byte pointer
        assert_eq!(top.get_data(1024).unwrap().unwrap(), &[0xC0, 0, 0, 0]);
    }

    // --- Lists ---

    #[test]
    fn list_values() {
        let gff = Gff4::parse(LIST_VALUES).unwrap();
        let top = gff.top_level();

        // A list can't be read as a single value
        assert!(top.get_uint(256).is_err());
        assert_eq!(top.get_uint_list(256).unwrap(), Some(vec![23, 24, 25]));
        assert_eq!(top.get_uint_list(258).unwrap().unwrap()[..2], [33, 34]);
        assert_eq!(top.get_uint_list(9999).unwrap(), None);

        let strings = top.get_string_list(1024).unwrap().unwrap();
        assert_eq!(strings, ["Bar001", "Bar002", "Bar003"]);
        assert_eq!(top.get_string_list(9999).unwrap(), None);
        assert!(top.get_string_list(512).is_err());
    }

    #[test]
    fn list_of_references() {
        let gff = Gff4::parse(REF_VALUES).unwrap();
        let top = gff.top_level();

        // A single reference reads like a list of one
        assert_eq!(top.get_uint_list(256).unwrap(), Some(vec![23]));
        assert_eq!(top.get_string(1024).unwrap().as_deref(), Some("Barfoo"));
        assert_eq!(top.get_string(1026).unwrap().as_deref(), Some("Foobar"));
        assert_eq!(top.get_string(9999).unwrap(), None);
        assert!(top.get_string(512).is_err());
    }

    // --- Structs and generics ---

    #[test]
    fn nested_structs() {
        let gff = Gff4::parse(STRUCTS).unwrap();
        let top = gff.top_level();

        assert_eq!(top.label(), tag(b"SCT1"));
        assert_eq!(top.get_uint(256).unwrap(), Some(23));

        let s1 = top.get_struct(257).unwrap().unwrap();
        let s2 = top.get_struct(258).unwrap().unwrap();
        let s3 = top.get_struct(259).unwrap().unwrap();
        assert_eq!(s1.label(), tag(b"SCT2"));
        assert_eq!(s1.get_uint(512).unwrap(), Some(24));
        assert_eq!(s2.label(), tag(b"SCT2"));
        assert_eq!(s2.get_uint(512).unwrap(), Some(26));
        assert_eq!(s3.label(), tag(b"SCT2"));
        assert_eq!(s3.get_uint(512).unwrap(), Some(28));

        let s4 = s1.get_struct(513).unwrap().unwrap();
        let s5 = s2.get_struct(513).unwrap().unwrap();
        let s6 = s3.get_struct(513).unwrap().unwrap();
        assert_eq!(s4.label(), tag(b"SCT3"));
        assert_eq!(s4.get_uint(768).unwrap(), Some(25));
        assert_eq!(s5.get_uint(768).unwrap(), Some(27));
        assert_eq!(s6.get_uint(768).unwrap(), Some(29));

        assert!(top.get_struct(256).is_err(), "a uint8 is not a struct");
        assert_eq!(top.get_struct(9999).unwrap().map(|s| s.label()), None);
    }

    #[test]
    fn nested_structs_by_reference() {
        let gff = Gff4::parse(STRUCTS_REF).unwrap();
        let top = gff.top_level();
        assert_eq!(top.get_uint(256).unwrap(), Some(23));

        let s1 = top.get_struct(257).unwrap().unwrap();
        assert_eq!(s1.label(), tag(b"SCT2"));
        assert_eq!(s1.get_uint(512).unwrap(), Some(24));
    }

    #[test]
    fn struct_lists() {
        let gff = Gff4::parse(LISTS).unwrap();
        let top = gff.top_level();
        assert_eq!(top.get_uint(256).unwrap(), Some(23));

        let list = top.get_struct_list(257).unwrap().unwrap();
        assert_eq!(list.len(), 3);
        let values: Vec<_> = list
            .iter()
            .map(|s| {
                let s = s.expect("list element is null");
                assert_eq!(s.label(), tag(b"SCT2"));
                s.get_uint(512).unwrap().unwrap()
            })
            .collect();
        assert_eq!(values, [24, 27, 30]);
    }

    #[test]
    fn struct_lists_by_reference() {
        let gff = Gff4::parse(LISTS_REF).unwrap();
        let top = gff.top_level();

        let list = top.get_struct_list(257).unwrap().unwrap();
        assert_eq!(list.len(), 3);
        let values: Vec<_> = list
            .iter()
            .map(|s| {
                s.expect("list element is null")
                    .get_uint(512)
                    .unwrap()
                    .unwrap()
            })
            .collect();
        assert_eq!(values, [24, 25, 26]);
    }

    #[test]
    fn generics() {
        let gff = Gff4::parse(GENERIC).unwrap();
        let top = gff.top_level();
        assert_eq!(top.label(), tag(b"SCT1"));

        let generic1 = top.get_generic(256).unwrap().unwrap();
        assert_eq!(generic1.label(), 0);
        assert_eq!(generic1.get_uint(0).unwrap(), Some(23));

        let generic2 = top.get_generic(257).unwrap().unwrap();
        let s1 = generic2.get_struct(0).unwrap().unwrap();
        assert_eq!(s1.get_uint(512).unwrap(), Some(24));

        let generic3 = top.get_generic(258).unwrap().unwrap();
        assert_eq!(generic3.get_uint(0).unwrap(), Some(25));
        assert_eq!(generic3.get_uint(1).unwrap(), Some(26));
        assert_eq!(generic3.get_uint(2).unwrap(), Some(27));
        assert_eq!(generic3.fields().unwrap().len(), 3);

        assert!(generic1.get_generic(0).is_err(), "a uint8 is not a generic");
        assert!(top.get_generic(256).is_ok());
    }

    #[test]
    fn shared_strings() {
        let gff = Gff4::parse(SHARED).unwrap();
        let top = gff.top_level();

        assert_eq!(gff.version(), Version::V41);
        assert_eq!(top.get_string(256).unwrap().as_deref(), Some("Foobar"));
        assert_eq!(
            top.get_talk_string(257).unwrap(),
            Some((23, "Foobar".to_string()))
        );
    }

    #[test]
    fn shared_string_index_out_of_range() {
        let gff = Gff4::parse(SHARED).unwrap();
        assert!(gff.shared_string(1).is_err());
        assert_eq!(gff.shared_string(NO_OFFSET).unwrap(), "");
    }
}
