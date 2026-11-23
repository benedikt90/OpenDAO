//! GFF4 writer and tree reader: the inverse of [`crate::gff4`], for V4.0 files on PC (little
//! endian, strings inline as counted UTF-16LE, no shared string table).
//!
//! The layout is the one the reader expects: a 28-byte header (`GFF `, `V4.0`, platform, type,
//! type version, struct count, data offset), one 16-byte template per struct type, a 12-byte field
//! table per template, then the data. The root struct is the first block of the data, so it sits
//! at `data_offset`. Pointers in the data are relative to `data_offset`, and `0xFFFF_FFFF` means
//! "no data".
//!
//! Templates are derived from the values. A struct field, or a list of structs, gets one template
//! built from every record that fills it (the file needs one template per list). A label missing
//! from some record of that list is written with the type's default (0, empty string, empty list,
//! no struct), so it reads back as the default. Struct fields are always references.

use std::collections::BTreeMap;

use crate::error::{format_err, Error, Result};
use crate::gff4::{FieldType, Gff4, Struct};

const NO_OFFSET: u32 = 0xFFFF_FFFF;
const HEADER_SIZE: usize = 28;
const TEMPLATE_SIZE: usize = 16;
const FIELD_SIZE: usize = 12;

const FLAG_LIST: u16 = 0x8000;
const FLAG_STRUCT: u16 = 0x4000;
const FLAG_REFERENCE: u16 = 0x2000;

/// A value of a GFF4 field.
#[derive(Debug, Clone)]
pub enum Value {
    Uint8(u8),
    Sint8(i8),
    Uint16(u16),
    Sint16(i16),
    Uint32(u32),
    Sint32(i32),
    Uint64(u64),
    Sint64(i64),
    Float32(f32),
    Float64(f64),
    Vector3f([f32; 3]),
    Vector4f([f32; 4]),
    Quaternionf([f32; 4]),
    Color4f([f32; 4]),
    String(String),
    /// A talk-table reference and its text (both stored; the text is the cached copy).
    TlkString(u32, String),
    Struct(Record),
    /// A generic: a table of entries keyed by index `0..n`, each with its own type (a scalar, or a
    /// struct). The file holds it as a generic list, so each generic keeps its own types.
    Generic(Record),
    /// A list. The element type is kept, so that an empty list still has one.
    List(FieldType, Vec<Value>),
}

/// Equal when the same type holds the same bits. Floats compare by their bits, so a NaN (which the
/// real saves hold) equals itself, and `-0.0` differs from `0.0`: a round trip keeps the bits.
impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        use Value::*;
        fn bits<const N: usize>(a: &[f32; N], b: &[f32; N]) -> bool {
            a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        match (self, other) {
            (Uint8(a), Uint8(b)) => a == b,
            (Sint8(a), Sint8(b)) => a == b,
            (Uint16(a), Uint16(b)) => a == b,
            (Sint16(a), Sint16(b)) => a == b,
            (Uint32(a), Uint32(b)) => a == b,
            (Sint32(a), Sint32(b)) => a == b,
            (Uint64(a), Uint64(b)) => a == b,
            (Sint64(a), Sint64(b)) => a == b,
            (Float32(a), Float32(b)) => a.to_bits() == b.to_bits(),
            (Float64(a), Float64(b)) => a.to_bits() == b.to_bits(),
            (Vector3f(a), Vector3f(b)) => bits(a, b),
            (Vector4f(a), Vector4f(b)) => bits(a, b),
            (Quaternionf(a), Quaternionf(b)) => bits(a, b),
            (Color4f(a), Color4f(b)) => bits(a, b),
            (String(a), String(b)) => a == b,
            (TlkString(r1, t1), TlkString(r2, t2)) => r1 == r2 && t1 == t2,
            (Struct(a), Struct(b)) => a == b,
            (Generic(a), Generic(b)) => a == b,
            (List(ka, a), List(kb, b)) => ka == kb && a == b,
            _ => false,
        }
    }
}

/// A struct: its fields by label, in the order they were first set. Two records are equal when
/// they hold the same labels with equal values, in any order (a file's field order is not part of
/// its meaning, and a read-back record follows its template's order).
#[derive(Debug, Clone, Default)]
pub struct Record {
    fields: Vec<(u32, Value)>,
    /// The tag of the template the record was read from (big-endian, 0 for none). Only the choice of a
    /// generic entry's template uses it; it is no part of the record's value.
    tag: u32,
    /// The labels of strings the file holds as no string at all (a null pointer), as opposed to an empty
    /// one. They read as empty strings; the writer gives them back as null.
    nulls: Vec<u32>,
}

impl PartialEq for Record {
    fn eq(&self, other: &Record) -> bool {
        self.fields.len() == other.fields.len()
            && self
                .fields
                .iter()
                .all(|(label, value)| other.get(*label) == Some(value))
    }
}

impl Record {
    pub fn new() -> Record {
        Record::default()
    }

    /// Set a field, replacing any value it had. A set string is no null pointer any more.
    pub fn set(&mut self, label: u32, value: Value) {
        self.nulls.retain(|&l| l != label);
        match self.fields.iter_mut().find(|(l, _)| *l == label) {
            Some(slot) => slot.1 = value,
            None => self.fields.push((label, value)),
        }
    }

    /// Remove a field, if it has one (a record kept from a file has its fields removed this way).
    pub fn remove(&mut self, label: u32) {
        self.fields.retain(|(l, _)| *l != label);
        self.nulls.retain(|&l| l != label);
    }

    pub fn get(&self, label: u32) -> Option<&Value> {
        self.fields
            .iter()
            .find(|(l, _)| *l == label)
            .map(|(_, v)| v)
    }

    /// A field about to be edited. As with `set`, editing a null string makes its value explicit.
    pub fn get_mut(&mut self, label: u32) -> Option<&mut Value> {
        self.nulls.retain(|&l| l != label);
        self.fields
            .iter_mut()
            .find(|(l, _)| *l == label)
            .map(|(_, value)| value)
    }

    pub fn fields(&self) -> &[(u32, Value)] {
        &self.fields
    }

    /// Move the values out of an owned record when merging them into another template.
    pub fn into_fields(self) -> Vec<(u32, Value)> {
        self.fields
    }

    /// Make a record with transformed field values, preserving field order,
    /// template and any null strings that the transformation leaves empty.
    pub fn map_fields(&self, mut transform: impl FnMut(u32, &Value) -> Value) -> Self {
        let mut nulls = Vec::with_capacity(self.nulls.len());
        let fields = self
            .fields
            .iter()
            .map(|(label, value)| {
                let mapped = transform(*label, value);
                if matches!(&mapped, Value::String(s) if s.is_empty()) && self.is_null(*label) {
                    nulls.push(*label);
                }
                (*label, mapped)
            })
            .collect();
        Self {
            fields,
            nulls,
            tag: self.tag,
        }
    }

    /// Visit the root and its nested records in field and list order.
    pub fn visit_records(&self, visit: &mut impl FnMut(&Record)) {
        fn descend(value: &Value, visit: &mut impl FnMut(&Record)) {
            match value {
                Value::Struct(r) | Value::Generic(r) => r.visit_records(visit),
                Value::List(_, entries) => entries.iter().for_each(|v| descend(v, visit)),
                _ => {}
            }
        }
        visit(self);
        for (_, value) in &self.fields {
            descend(value, visit);
        }
    }

    /// Visit records for editing without touching scalar fields or their null-pointer flags.
    pub fn visit_records_mut(&mut self, visit: &mut impl FnMut(&mut Record)) {
        fn descend(value: &mut Value, visit: &mut impl FnMut(&mut Record)) {
            match value {
                Value::Struct(r) | Value::Generic(r) => r.visit_records_mut(visit),
                Value::List(_, entries) => entries.iter_mut().for_each(|v| descend(v, visit)),
                _ => {}
            }
        }
        visit(self);
        for (_, value) in &mut self.fields {
            descend(value, visit);
        }
    }

    /// The tag of the template the record was read from (0 if it was not read from a file).
    pub fn tag(&self) -> u32 {
        self.tag
    }

    /// Name the template a new record is written with, as another record of its kind read from a file names it: a
    /// generic's entry with no tag is given the template that holds the most of its fields, which may be another kind's.
    pub fn set_tag(&mut self, tag: u32) {
        self.tag = tag;
    }

    /// Whether the string `label` was a null pointer in the file this record was read from.
    pub fn is_null(&self, label: u32) -> bool {
        self.nulls.contains(&label)
    }
}

impl Value {
    /// The field type this value is written as. A list reports its element type.
    fn kind(&self) -> FieldType {
        match self {
            Value::Uint8(_) => FieldType::Uint8,
            Value::Sint8(_) => FieldType::Sint8,
            Value::Uint16(_) => FieldType::Uint16,
            Value::Sint16(_) => FieldType::Sint16,
            Value::Uint32(_) => FieldType::Uint32,
            Value::Sint32(_) => FieldType::Sint32,
            Value::Uint64(_) => FieldType::Uint64,
            Value::Sint64(_) => FieldType::Sint64,
            Value::Float32(_) => FieldType::Float32,
            Value::Float64(_) => FieldType::Float64,
            Value::Vector3f(_) => FieldType::Vector3f,
            Value::Vector4f(_) => FieldType::Vector4f,
            Value::Quaternionf(_) => FieldType::Quaternionf,
            Value::Color4f(_) => FieldType::Color4f,
            Value::String(_) => FieldType::String,
            Value::TlkString(..) => FieldType::TlkString,
            Value::Struct(_) => FieldType::Struct,
            Value::Generic(_) => FieldType::Generic,
            Value::List(element, _) => *element,
        }
    }
}

/// The on-disk type code of a non-struct field type.
fn type_code(kind: FieldType) -> Result<u16> {
    Ok(match kind {
        FieldType::Uint8 => 0,
        FieldType::Sint8 => 1,
        FieldType::Uint16 => 2,
        FieldType::Sint16 => 3,
        FieldType::Uint32 => 4,
        FieldType::Sint32 => 5,
        FieldType::Uint64 => 6,
        FieldType::Sint64 => 7,
        FieldType::Float32 => 8,
        FieldType::Float64 => 9,
        FieldType::Vector3f => 10,
        FieldType::Vector4f => 12,
        FieldType::String => STRING_CODE,
        FieldType::TlkString => TLK_CODE,
        FieldType::Generic => GENERIC_CODE,
        FieldType::Quaternionf => 13,
        FieldType::Color4f => 15,
        other => {
            return Err(Error::Unsupported(format!(
                "GFF4 writer: no type code for {other:?}"
            )))
        }
    })
}

/// The type code of a generic field.
const GENERIC_CODE: u16 = 0xFFFF;
/// The type code of a string.
const STRING_CODE: u16 = 14;
/// The type code of a talk string.
const TLK_CODE: u16 = 17;

/// The size of one stored scalar, in bytes, by type code. Pointers (strings, structs, lists) are 4, and a
/// talk string is its reference and its text pointer.
fn code_size(code: u16) -> usize {
    match code {
        0 | 1 => 1,
        2 | 3 => 2,
        6 | 7 | 9 | TLK_CODE => 8,
        // A 3-vector takes 16 bytes, in a struct and in a list: the last 4 are stale memory
        10 | 12 | 13 | 15 => 16,
        _ => 4,
    }
}

/// The alignment of a stored scalar, by type code.
fn code_align(code: u16) -> usize {
    match code {
        10 | 12 | 13 | 15 => 16,
        6 | 7 | 9 => 8,
        _ => 4,
    }
}

fn round4(n: usize) -> usize {
    n.div_ceil(4) * 4
}

/// An integer value as a wide integer (a float is not one).
fn as_int(value: &Value) -> Option<i128> {
    Some(match value {
        Value::Uint8(v) => i128::from(*v),
        Value::Sint8(v) => i128::from(*v),
        Value::Uint16(v) => i128::from(*v),
        Value::Sint16(v) => i128::from(*v),
        Value::Uint32(v) => i128::from(*v),
        Value::Sint32(v) => i128::from(*v),
        Value::Uint64(v) => i128::from(*v),
        Value::Sint64(v) => i128::from(*v),
        _ => return None,
    })
}

/// The little-endian bytes of a scalar value stored as the type `code`. An integer is cast to the stored
/// width (as the C++ engine does), and a float or an integer may fill a float field; a vector may fill
/// a vector of its size. Anything else is an error: the writer does not turn a string into a number.
fn scalar_bytes_as(code: u16, value: &Value) -> Result<Vec<u8>> {
    let int = as_int(value);
    let float = match value {
        Value::Float32(v) => Some(f64::from(*v)),
        Value::Float64(v) => Some(*v),
        _ => None,
    };
    let vector: Option<&[f32]> = match value {
        Value::Vector3f(v) => Some(v),
        Value::Vector4f(v) | Value::Quaternionf(v) | Value::Color4f(v) => Some(v),
        _ => None,
    };
    let bad = || -> Result<Vec<u8>> {
        format_err(format!(
            "GFF4 writer: {:?} does not fit a field of type code {code}",
            value.kind()
        ))
    };
    Ok(match code {
        0 | 1 => match int {
            Some(v) => vec![v as u8],
            None => return bad(),
        },
        2 | 3 => match int {
            Some(v) => (v as u16).to_le_bytes().to_vec(),
            None => return bad(),
        },
        4 | 5 => match int {
            Some(v) => (v as u32).to_le_bytes().to_vec(),
            None => return bad(),
        },
        6 | 7 => match int {
            Some(v) => (v as u64).to_le_bytes().to_vec(),
            None => return bad(),
        },
        8 => match (value, float, int) {
            (Value::Float32(v), _, _) => v.to_le_bytes().to_vec(),
            (_, Some(v), _) => (v as f32).to_le_bytes().to_vec(),
            (_, _, Some(v)) => (v as f32).to_le_bytes().to_vec(),
            _ => return bad(),
        },
        9 => match (value, float, int) {
            (Value::Float64(v), _, _) => v.to_le_bytes().to_vec(),
            (_, Some(v), _) => v.to_le_bytes().to_vec(),
            (_, _, Some(v)) => (v as f64).to_le_bytes().to_vec(),
            _ => return bad(),
        },
        10 | 12 | 13 | 15 => {
            let want = if code == 10 { 3 } else { 4 };
            match vector {
                Some(v) if v.len() == want => v.iter().flat_map(|c| c.to_le_bytes()).collect(),
                _ => return bad(),
            }
        }
        _ => return bad(),
    })
}

/// The little-endian bytes of a scalar value in its own type.
fn scalar_bytes(value: &Value) -> Result<Vec<u8>> {
    let code = match value {
        Value::Uint8(_) => 0,
        Value::Sint8(_) => 1,
        Value::Uint16(_) => 2,
        Value::Sint16(_) => 3,
        Value::Uint32(_) => 4,
        Value::Sint32(_) => 5,
        Value::Uint64(_) => 6,
        Value::Sint64(_) => 7,
        Value::Float32(_) => 8,
        Value::Float64(_) => 9,
        Value::Vector3f(_) => 10,
        Value::Vector4f(_) => 12,
        Value::Quaternionf(_) => 13,
        Value::Color4f(_) => 15,
        other => {
            return Err(Error::Unsupported(format!(
                "GFF4 writer: {:?} is not a scalar",
                other.kind()
            )))
        }
    };
    scalar_bytes_as(code, value)
}

/// A field of a template, as the file records it.
#[derive(Debug, Clone, Copy)]
struct TField {
    label: u32,
    /// The type code, or for a struct field (or a list of structs) the template index.
    code: u16,
    /// `FLAG_LIST`, `FLAG_STRUCT` and `FLAG_REFERENCE`.
    flags: u16,
    offset: u32,
}

impl TField {
    fn is_list(&self) -> bool {
        self.flags & FLAG_LIST != 0
    }
    fn is_struct(&self) -> bool {
        self.flags & FLAG_STRUCT != 0
    }
    fn is_ref(&self) -> bool {
        self.flags & FLAG_REFERENCE != 0
    }
    fn is_generic(&self) -> bool {
        !self.is_struct() && self.code == GENERIC_CODE
    }
}

#[derive(Debug, Clone, Default)]
struct Template {
    /// The struct's tag as the file stores it (big-endian), 0 for none.
    label: u32,
    /// The fields, sorted by label: the game finds a field by a binary search over this table
    /// (`FUN_004d5230` in DAOrigins.exe).
    fields: Vec<TField>,
    size: u32,
}

/// The struct templates of a save format: what a game's own files declare once and share between their
/// structs. [`write_with_schema`] writes a tree in these templates (the field order, the types, which structs
/// are inline and which by reference), so the file has the layout the game writes. Fields a tree has that the
/// schema lacks are added to its template.
#[derive(Debug, Clone, Default)]
pub struct Schema {
    templates: Vec<Template>,
}

impl Schema {
    /// The templates of a GFF4 file, from its bytes (the header and the template tables are enough).
    pub fn parse(bytes: &[u8]) -> Result<Schema> {
        let u32_at = |at: usize| -> Result<u32> {
            match bytes.get(at..at + 4) {
                Some(b) => Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                None => format_err("GFF4 schema: the template tables are cut off"),
            }
        };
        if bytes.get(..8) != Some(b"GFF V4.0") {
            return format_err("GFF4 schema: not a GFF V4.0 file");
        }
        let count = u32_at(20)? as usize;
        let mut templates = Vec::with_capacity(count);
        for i in 0..count {
            let at = HEADER_SIZE + i * TEMPLATE_SIZE;
            let label = u32::from_be_bytes([
                bytes.get(at).copied().unwrap_or(0),
                bytes.get(at + 1).copied().unwrap_or(0),
                bytes.get(at + 2).copied().unwrap_or(0),
                bytes.get(at + 3).copied().unwrap_or(0),
            ]);
            let n = u32_at(at + 4)? as usize;
            let table = u32_at(at + 8)?;
            let size = u32_at(at + 12)?;
            let mut fields = Vec::with_capacity(n);
            for k in 0..n {
                let f = table as usize + k * FIELD_SIZE;
                let type_and_flags = u32_at(f + 4)?;
                fields.push(TField {
                    label: u32_at(f)?,
                    code: type_and_flags as u16,
                    flags: (type_and_flags >> 16) as u16,
                    offset: u32_at(f + 8)?,
                });
            }
            if fields.windows(2).any(|w| w[0].label >= w[1].label) {
                return format_err(format!("GFF4 schema: template {i} is not sorted by label"));
            }
            templates.push(Template {
                label,
                fields,
                size,
            });
        }
        Ok(Schema { templates })
    }

    /// The number of templates.
    pub fn len(&self) -> usize {
        self.templates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.templates.is_empty()
    }
}

/// Builds the templates and the data of one file.
struct Builder {
    templates: Vec<Template>,
    /// How many of the templates came from the schema.
    schema_len: usize,
    data: Vec<u8>,
    /// The labels of the struct fields being built, outermost first (for error messages).
    path: Vec<u32>,
    /// The template of each record shape already built (see `template_for_record`).
    shapes: crate::det::HashMap<String, usize>,
    /// The template chosen for each generic entry (by the record's address; the tree is not changed
    /// while the file is built).
    entries: crate::det::HashMap<usize, usize>,
    /// The data offsets of bytes the file leaves unwritten (the 4 bytes after a 3-vector in its 16-byte
    /// slot). The game's files hold stale memory there, so they never match a rewrite byte for byte.
    padding: Vec<u32>,
}

/// The shape of a record: its labels, the kinds of its values, and the shapes of its structs.
/// Two records with the same shape share a template.
fn shape_key(record: &Record) -> String {
    let mut key = String::from("{");
    for (label, value) in record.fields() {
        key.push_str(&format!("{label}:"));
        match value {
            Value::Struct(child) | Value::Generic(child) => {
                key.push_str(if matches!(value, Value::Generic(_)) {
                    "G"
                } else {
                    "S"
                });
                key.push_str(&shape_key(child));
            }
            Value::List(kind, items) => {
                // Every item: the template of a list covers all of its items, so the key must too
                key.push_str(&format!("L{kind:?}["));
                for item in items {
                    match item {
                        Value::Struct(child) => key.push_str(&shape_key(child)),
                        Value::Generic(child) => key.push_str(&format!("G{}", shape_key(child))),
                        other => key.push_str(&format!("{:?}", other.kind())),
                    }
                    key.push('|');
                }
                key.push(']');
            }
            other => key.push_str(&format!("{:?}", other.kind())),
        }
        key.push(',');
    }
    key.push('}');
    key
}

impl Builder {
    fn new(schema: &Schema) -> Builder {
        Builder {
            templates: schema.templates.clone(),
            schema_len: schema.templates.len(),
            data: Vec::new(),
            path: Vec::new(),
            shapes: crate::det::HashMap::default(),
            entries: crate::det::HashMap::default(),
            padding: Vec::new(),
        }
    }

    /// A type mismatch within one label of the struct being built, naming where it is.
    fn mismatch_here<T>(&self, label: u32, expected: &Value, actual: &Value) -> Result<T> {
        let path: Vec<String> = self.path.iter().map(|l| format!("{l:#x}")).collect();
        format_err(format!(
            "GFF4 writer: field {label:#x} holds {:?} and {:?} (under {})",
            expected.kind(),
            actual.kind(),
            path.join(" / ")
        ))
    }

    /// `scalar_bytes_as`, with the field's label and path in the error.
    fn scalar_here(&self, label: u32, code: u16, value: &Value) -> Result<Vec<u8>> {
        scalar_bytes_as(code, value).or_else(|_| {
            let path: Vec<String> = self.path.iter().map(|l| format!("{l:#x}")).collect();
            format_err(format!(
                "GFF4 writer: field {label:#x} (type code {code}) holds {:?} (under {})",
                value.kind(),
                path.join(" / ")
            ))
        })
    }

    /// The field of template `tid` with `label`.
    fn field_of(&self, tid: usize, label: u32) -> Option<TField> {
        let fields = &self.templates[tid].fields;
        fields
            .binary_search_by_key(&label, |f| f.label)
            .ok()
            .map(|i| fields[i])
    }

    /// The code, the flags and the stored size of a new field that holds `present` (the values the field has
    /// in every record that uses its template). Creates the templates of struct values.
    fn infer_field(&mut self, label: u32, present: &[&Value]) -> Result<(u16, u16, usize)> {
        let first = present[0];
        Ok(match first {
            Value::List(element, _) => {
                let mut items: Vec<&Value> = Vec::new();
                for value in present {
                    match value {
                        Value::List(e, list) if e == element => items.extend(list.iter()),
                        other => return self.mismatch_here(label, first, other),
                    }
                }
                if *element == FieldType::Struct {
                    let children = struct_records(&items, label)?;
                    let code = self.template_for(&children)? as u16;
                    (code, FLAG_LIST | FLAG_STRUCT | FLAG_REFERENCE, 4)
                } else {
                    (type_code(*element)?, FLAG_LIST, 4)
                }
            }
            Value::Generic(_) => {
                for value in present {
                    if !matches!(value, Value::Generic(_)) {
                        return self.mismatch_here(label, first, value);
                    }
                }
                // A generic is written as a generic list (flags list and reference): its entries are
                // typed one by one, so records never unify their tables
                (GENERIC_CODE, FLAG_LIST | FLAG_REFERENCE, 4)
            }
            Value::Struct(_) => {
                let mut children = Vec::new();
                for value in present {
                    match value {
                        Value::Struct(r) => children.push(r),
                        other => return self.mismatch_here(label, first, other),
                    }
                }
                let child = self.template_for(&children)? as u16;
                (child, FLAG_STRUCT | FLAG_REFERENCE, 4)
            }
            Value::String(_) => {
                for value in present {
                    if !matches!(value, Value::String(_)) {
                        return self.mismatch_here(label, first, value);
                    }
                }
                (STRING_CODE, 0, 4)
            }
            Value::TlkString(..) => {
                for value in present {
                    if !matches!(value, Value::TlkString(..)) {
                        return self.mismatch_here(label, first, value);
                    }
                }
                (TLK_CODE, 0, 8)
            }
            scalar => {
                for value in present {
                    if value.kind() != scalar.kind() {
                        return self.mismatch_here(label, first, value);
                    }
                }
                let code = type_code(scalar.kind())?;
                (code, 0, code_size(code))
            }
        })
    }

    /// Give template `tid` a field for every label of `records` it lacks, after its last field. The
    /// field table stays sorted by label (the game searches it); the offsets only grow.
    fn extend_template(&mut self, tid: usize, records: &[&Record]) -> Result<()> {
        let mut labels: Vec<u32> = Vec::new();
        for record in records {
            for (label, _) in record.fields() {
                if self.field_of(tid, *label).is_none() && !labels.contains(label) {
                    labels.push(*label);
                }
            }
        }
        labels.sort_unstable();
        for label in labels {
            let present: Vec<&Value> = records.iter().filter_map(|r| r.get(label)).collect();
            self.path.push(label);
            let (code, flags, size) = self.infer_field(label, &present)?;
            self.path.pop();
            let template = &mut self.templates[tid];
            let offset = round4(template.size as usize) as u32;
            template.size = offset + round4(size) as u32;
            let at = template.fields.partition_point(|f| f.label < label);
            template.fields.insert(
                at,
                TField {
                    label,
                    code,
                    flags,
                    offset,
                },
            );
        }
        Ok(())
    }

    /// A new template for the records (all instances of one struct). Its index is reserved before its
    /// children's, so the root is template 0.
    fn template_for(&mut self, records: &[&Record]) -> Result<usize> {
        let index = self.templates.len();
        self.templates.push(Template::default());
        self.extend_template(index, records)?;
        Ok(index)
    }

    /// The template of one record, shared with every record of the same shape. A generic's struct
    /// entries are each their own record, so without sharing a save would need one template per
    /// entry (the file stores a template index in 16 bits).
    fn template_for_record(&mut self, record: &Record) -> Result<usize> {
        let key = shape_key(record);
        if let Some(&index) = self.shapes.get(&key) {
            return Ok(index);
        }
        let index = self.template_for(&[record])?;
        if index > usize::from(u16::MAX) {
            return format_err("GFF4 writer: more than 65535 struct templates");
        }
        self.shapes.insert(key, index);
        Ok(index)
    }

    /// Whether a value can sit in a field without a conversion that loses its meaning.
    fn fits(&self, field: &TField, value: &Value) -> bool {
        match value {
            Value::Struct(_) => field.is_struct() && !field.is_list(),
            Value::List(..) => field.is_list() && !field.is_generic(),
            Value::Generic(_) => field.is_generic(),
            Value::String(_) => !field.is_list() && !field.is_struct() && field.code == STRING_CODE,
            Value::TlkString(..) => {
                !field.is_list() && !field.is_struct() && field.code == TLK_CODE
            }
            scalar => {
                !field.is_list()
                    && !field.is_struct()
                    && type_code(scalar.kind()).is_ok_and(|c| c == field.code)
            }
        }
    }

    /// The template of a generic entry: the one its record names (a record read from a file keeps its
    /// template's tag), else the schema template that holds all of its fields and has the fewest others,
    /// else a new one.
    fn entry_template(&mut self, record: &Record) -> Result<usize> {
        let key = record as *const Record as usize;
        if let Some(&t) = self.entries.get(&key) {
            return Ok(t);
        }
        let mut found = None;
        if record.tag != 0 {
            found = (0..self.schema_len).find(|&t| self.templates[t].label == record.tag);
        }
        if found.is_none() && !record.fields().is_empty() {
            // The schema template that holds the most of the record's fields (the others are added to it),
            // with the fewest it does not use
            let mut best: Option<(usize, usize, usize)> = None;
            for t in 0..self.schema_len {
                if self.templates[t].label == 0 {
                    continue;
                }
                let mut held = 0;
                let mut clash = false;
                for (label, value) in record.fields() {
                    match self.field_of(t, *label) {
                        Some(f) if self.fits(&f, value) => held += 1,
                        Some(_) => clash = true,
                        None => {}
                    }
                }
                if clash || held == 0 {
                    continue;
                }
                let spare = self.templates[t].fields.len() - held;
                if best.is_none_or(|(_, h, s)| held > h || (held == h && spare < s)) {
                    best = Some((t, held, spare));
                }
            }
            found = best.map(|(t, _, _)| t);
        }
        let t = match found {
            Some(t) => t,
            None => self.template_for_record(record)?,
        };
        self.entries.insert(key, t);
        Ok(t)
    }

    /// Note every record that is an instance of a schema template, by template. The templates of the
    /// instances are then extended with the fields the schema lacks.
    fn collect<'r>(
        &mut self,
        tid: usize,
        record: &'r Record,
        instances: &mut BTreeMap<usize, Vec<&'r Record>>,
    ) -> Result<()> {
        instances.entry(tid).or_default().push(record);
        for (label, value) in record.fields() {
            let Some(field) = self.field_of(tid, *label) else {
                continue;
            };
            match value {
                Value::Struct(child) if field.is_struct() && !field.is_list() => {
                    self.collect(usize::from(field.code), child, instances)?;
                }
                Value::List(_, items) if field.is_struct() && field.is_list() => {
                    for item in items {
                        if let Value::Struct(child) = item {
                            self.collect(usize::from(field.code), child, instances)?;
                        }
                    }
                }
                value if field.is_generic() => {
                    for entry in generic_items(field.label, value)? {
                        if let Value::Struct(child) = entry {
                            let t = self.entry_template(child)?;
                            self.collect(t, child, instances)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Append `size` bytes (0xFF) at a 4-byte boundary, and return their offset in the data.
    fn alloc(&mut self, size: usize) -> u32 {
        self.alloc_aligned(size, 4, 0)
    }

    /// Append `size` bytes (0xFF) so that the byte `lead` bytes in sits on a multiple of `align`, and return
    /// their offset in the data. The gap is filled with 0xFF, as in the game's files.
    fn alloc_aligned(&mut self, size: usize, align: usize, lead: usize) -> u32 {
        while !(self.data.len() + lead).is_multiple_of(align.max(4))
            || !self.data.len().is_multiple_of(4)
        {
            self.data.push(0xFF);
        }
        let at = self.data.len();
        // The game's buffers are 0xFF until written: the bytes of a struct no field covers stay so
        self.data.resize(at + size, 0xFF);
        at as u32
    }

    /// The alignment of a struct block: its widest member's (16 for a vector, a quaternion or a color, 8 for
    /// a 64-bit number), looking into inline structs.
    fn template_align(&self, tid: usize) -> usize {
        self.templates[tid]
            .fields
            .iter()
            .map(|f| {
                if f.is_list() || f.is_generic() {
                    4
                } else if f.is_struct() {
                    if f.is_ref() {
                        4
                    } else {
                        self.template_align(usize::from(f.code))
                    }
                } else {
                    code_align(f.code)
                }
            })
            .max()
            .unwrap_or(4)
    }

    fn put(&mut self, at: u32, bytes: &[u8]) {
        let at = at as usize;
        self.data[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// A counted UTF-16LE string. The count includes a terminating NUL unit, as in every real file
    /// (an empty string has count 1); the reader cuts at the NUL.
    fn emit_string(&mut self, text: &str) -> u32 {
        let units: Vec<u16> = text.encode_utf16().collect();
        let bytes = (units.len() + 1) * 2;
        // The block is not padded here: the next one pads (with 0xFF) to its own boundary, so the last
        // block of a file ends where its data does
        let at = self.alloc(4 + bytes);
        self.put(at, &((units.len() + 1) as u32).to_le_bytes());
        for (i, unit) in units.iter().enumerate() {
            self.put(at + 4 + (i * 2) as u32, &unit.to_le_bytes());
        }
        self.put(at + 4 + (units.len() * 2) as u32, &[0, 0]);
        at
    }

    /// One record as an instance of template `tid`, in a block of its own. A missing record is written
    /// with defaults.
    fn emit_record(&mut self, tid: usize, record: Option<&Record>) -> Result<u32> {
        let base = self.alloc_aligned(
            self.templates[tid].size as usize,
            self.template_align(tid),
            0,
        );
        self.fill(tid, base, record)?;
        Ok(base)
    }

    /// The fields of a record as an instance of template `tid` at `base`, in the template's order. The
    /// data a field points to is allocated as the field is written (depth first), as the game does.
    fn fill(&mut self, tid: usize, base: u32, record: Option<&Record>) -> Result<()> {
        for i in 0..self.templates[tid].fields.len() {
            let field = self.templates[tid].fields[i];
            let value = record.and_then(|r| r.get(field.label));
            self.path.push(field.label);
            self.emit_field(base + field.offset, &field, value, record)?;
            self.path.pop();
        }
        Ok(())
    }

    /// Write one field at `at`. `value` is None when the record has no such label.
    fn emit_field(
        &mut self,
        at: u32,
        field: &TField,
        value: Option<&Value>,
        record: Option<&Record>,
    ) -> Result<()> {
        if field.is_generic() {
            let pointer = match value {
                None => NO_OFFSET,
                Some(value) => {
                    let items = generic_items(field.label, value)?;
                    // A generic with no entries is no generic in the files the game writes (an area's empty
                    // ScriptVarTable and trigger list are null in the real saves), as with the lists below
                    if items.is_empty() {
                        NO_OFFSET
                    } else {
                        self.emit_generic(&items)?
                    }
                }
            };
            self.put(at, &pointer.to_le_bytes());
            return Ok(());
        }
        if field.is_list() {
            let pointer = match value {
                None => NO_OFFSET,
                // A list with no items is no list in the files the game writes
                Some(Value::List(_, items)) if items.is_empty() => NO_OFFSET,
                Some(Value::List(_, items)) => self.emit_list(field, items)?,
                Some(other) => return self.mismatch_here(field.label, &Value::Uint8(0), other),
            };
            self.put(at, &pointer.to_le_bytes());
            return Ok(());
        }
        if field.is_struct() {
            let child = usize::from(field.code);
            let inner = match value {
                None => None,
                Some(Value::Struct(r)) => Some(r),
                Some(other) => return self.mismatch_here(field.label, &Value::Uint8(0), other),
            };
            if field.is_ref() {
                let pointer = match inner {
                    Some(r) => self.emit_record(child, Some(r))?,
                    None => NO_OFFSET,
                };
                self.put(at, &pointer.to_le_bytes());
            } else {
                self.fill(child, at, inner)?;
            }
            return Ok(());
        }
        match field.code {
            STRING_CODE => {
                let pointer = match value {
                    None => NO_OFFSET,
                    Some(Value::String(s)) => {
                        if s.is_empty() && record.is_some_and(|r| r.is_null(field.label)) {
                            NO_OFFSET
                        } else {
                            self.emit_string(s)
                        }
                    }
                    Some(other) => return self.mismatch_here(field.label, &Value::Uint8(0), other),
                };
                self.put(at, &pointer.to_le_bytes());
            }
            TLK_CODE => {
                let (reference, text) = match value {
                    None => (0, ""),
                    Some(Value::TlkString(r, t)) => (*r, t.as_str()),
                    // A plain string in a talk string field is a text with no talk table entry (reference -1)
                    Some(Value::String(t)) => (NO_OFFSET, t.as_str()),
                    Some(other) => return self.mismatch_here(field.label, &Value::Uint8(0), other),
                };
                self.put(at, &reference.to_le_bytes());
                // The text is a cached copy of the talk table's: the game stores none (offset 0)
                let pointer = if text.is_empty() {
                    0
                } else {
                    self.emit_string(text)
                };
                self.put(at + 4, &pointer.to_le_bytes());
            }
            code => {
                match value {
                    Some(value) => {
                        let bytes = self.scalar_here(field.label, code, value)?;
                        self.put(at, &bytes);
                    }
                    // A field the record lacks is written as zero
                    None => self.put(at, &vec![0u8; code_size(code)]),
                }
                if code == 10 {
                    self.padding.extend(at + 12..at + 16);
                }
            }
        }
        Ok(())
    }

    /// A generic: a count and `n` entries in order. Each entry is 8 bytes: its type and flags, then its
    /// value (a pointer to its struct, or to its scalar's bytes). Strings, lists and nested generics are not
    /// written inside a generic yet.
    fn emit_generic(&mut self, fields: &[&Value]) -> Result<u32> {
        let n = fields.len();
        let table = self.alloc(4 + n * 8);
        self.put(table, &(n as u32).to_le_bytes());
        for (i, value) in fields.iter().copied().enumerate() {
            let (code, flags, word): (u16, u16, [u8; 4]) = match value {
                Value::Struct(child) => {
                    let tid = self.entry_template(child)?;
                    let pointer = self.emit_record(tid, Some(child))?;
                    // The generic's reference flag already dereferenced the value, so the entry
                    // itself is not a reference (the reader would dereference twice)
                    (tid as u16, FLAG_STRUCT, pointer.to_le_bytes())
                }
                Value::Generic(_) | Value::List(..) | Value::String(_) | Value::TlkString(..) => {
                    return Err(Error::Unsupported(format!(
                        "GFF4 writer: {:?} inside a generic is not written yet",
                        value.kind()
                    )))
                }
                scalar => {
                    // The reader takes every value of a generic list through a pointer (the list's
                    // reference flag), so a scalar is a pointer to its bytes here too.
                    let bytes = scalar_bytes(scalar)?;
                    let code = type_code(scalar.kind())?;
                    let pointer = self.alloc(bytes.len());
                    self.put(pointer, &bytes);
                    (code, 0, pointer.to_le_bytes())
                }
            };
            let at = table + 4 + (i as u32) * 8;
            let type_and_flags = (u32::from(flags) << 16) | u32::from(code);
            self.put(at, &type_and_flags.to_le_bytes());
            self.put(at + 4, &word);
        }
        Ok(table)
    }

    /// A list block: the count, then the elements (inline structs, pointers to structs or strings, or
    /// scalars). The data of the elements follows the block, element by element.
    fn emit_list(&mut self, field: &TField, items: &[Value]) -> Result<u32> {
        let child = usize::from(field.code);
        let stride = if field.is_struct() {
            if field.is_ref() {
                4
            } else {
                self.templates[child].size as usize
            }
        } else if field.code == STRING_CODE {
            4
        } else {
            code_size(field.code)
        };
        // The elements are aligned for their type: the count in front of them is what moves the block
        let align = if field.is_struct() && !field.is_ref() {
            self.template_align(child)
        } else if field.is_struct() || field.code == STRING_CODE {
            4
        } else {
            code_align(field.code)
        };
        let at = self.alloc_aligned(4 + items.len() * stride, align, 4);
        self.put(at, &(items.len() as u32).to_le_bytes());
        for (i, item) in items.iter().enumerate() {
            let slot = at + 4 + (i * stride) as u32;
            match item {
                Value::Struct(r) if field.is_struct() => {
                    if field.is_ref() {
                        let pointer = self.emit_record(child, Some(r))?;
                        self.put(slot, &pointer.to_le_bytes());
                    } else {
                        self.fill(child, slot, Some(r))?;
                    }
                }
                Value::String(s) if field.code == STRING_CODE && !field.is_struct() => {
                    let pointer = self.emit_string(s);
                    self.put(slot, &pointer.to_le_bytes());
                }
                other if !field.is_struct() && field.code != STRING_CODE => {
                    let bytes = self.scalar_here(field.label, field.code, other)?;
                    self.put(slot, &bytes);
                    if field.code == 10 {
                        self.padding.extend(slot + 12..slot + 16);
                    }
                }
                other => return mismatch(field.label, &Value::Uint8(0), other),
            }
        }
        Ok(at)
    }
}

/// The entries of a generic from the value that holds them: a [`Value::Generic`] or a struct whose labels
/// are the indexes `0..n`, or a list (its items in order).
fn generic_items(label: u32, value: &Value) -> Result<Vec<&Value>> {
    match value {
        Value::Generic(entries) | Value::Struct(entries) => {
            let mut fields: Vec<(u32, &Value)> =
                entries.fields().iter().map(|(l, v)| (*l, v)).collect();
            fields.sort_by_key(|(l, _)| *l);
            for (i, (l, _)) in fields.iter().enumerate() {
                if *l != i as u32 {
                    return format_err(format!(
                        "GFF4 writer: generic {label:#x} has entry {l} where {i} is due"
                    ));
                }
            }
            Ok(fields.into_iter().map(|(_, v)| v).collect())
        }
        Value::List(_, items) => Ok(items.iter().collect()),
        other => format_err(format!(
            "GFF4 writer: field {label:#x} holds {:?} where a generic is due",
            other.kind()
        )),
    }
}

fn struct_records<'a>(items: &[&'a Value], label: u32) -> Result<Vec<&'a Record>> {
    items
        .iter()
        .map(|v| match v {
            Value::Struct(r) => Ok(r),
            _ => format_err(format!("GFF4 writer: list {label:#x} holds a non-struct")),
        })
        .collect()
}

fn mismatch<T>(label: u32, expected: &Value, actual: &Value) -> Result<T> {
    format_err(format!(
        "GFF4 writer: field {label:#x} holds {:?} and {:?}",
        expected.kind(),
        actual.kind()
    ))
}

/// Write `root` as a V4.0 PC GFF4 file of type `type_id` (for example `*b"SAVE"`) and type
/// version `type_version` (for example `*b"V1.1"`). The templates are derived from the values.
pub fn write(root: &Record, type_id: [u8; 4], type_version: [u8; 4]) -> Result<Vec<u8>> {
    write_with_schema(root, &Schema::default(), type_id, type_version)
}

/// Write `root` in the templates of `schema` (the root is template 0), adding the fields the tree has that
/// a template lacks. A tree read from a file of that schema is written with the file's layout.
pub fn write_with_schema(
    root: &Record,
    schema: &Schema,
    type_id: [u8; 4],
    type_version: [u8; 4],
) -> Result<Vec<u8>> {
    write_with_schema_padding(root, schema, type_id, type_version).map(|(bytes, _)| bytes)
}

/// [`write_with_schema`], and the positions in the file of the bytes it leaves as padding (the 4 bytes after
/// a 3-vector in its 16-byte slot). A game's file holds stale memory there; a byte comparison with
/// one skips these.
pub fn write_with_schema_padding(
    root: &Record,
    schema: &Schema,
    type_id: [u8; 4],
    type_version: [u8; 4],
) -> Result<(Vec<u8>, Vec<usize>)> {
    let mut builder = Builder::new(schema);
    if schema.is_empty() {
        builder.template_for(&[root])?;
    } else {
        let mut instances = BTreeMap::new();
        builder.collect(0, root, &mut instances)?;
        for (tid, records) in &instances {
            builder.extend_template(*tid, records)?;
        }
    }
    let root_at = builder.emit_record(0, Some(root))?;
    debug_assert_eq!(root_at, 0);

    let struct_count = builder.templates.len();
    let field_total: usize = builder.templates.iter().map(|t| t.fields.len()).sum();
    let tables_end = HEADER_SIZE + struct_count * TEMPLATE_SIZE + field_total * FIELD_SIZE;
    // The data starts on a 16-byte boundary when a template has a field of 16-byte alignment (a vector, a
    // quaternion or a color), else on a 4-byte one, after padding of 0xFF bytes
    let wide = builder.templates.iter().any(|t| {
        t.fields
            .iter()
            .any(|f| !f.is_struct() && matches!(f.code, 10 | 12 | 13 | 15))
    });
    let data_offset = tables_end.next_multiple_of(if wide { 16 } else { 4 });

    let mut out = Vec::with_capacity(data_offset + builder.data.len());
    out.extend_from_slice(b"GFF ");
    out.extend_from_slice(b"V4.0");
    out.extend_from_slice(b"PC  ");
    out.extend_from_slice(&type_id);
    out.extend_from_slice(&type_version);
    out.extend_from_slice(&(struct_count as u32).to_le_bytes());
    out.extend_from_slice(&(data_offset as u32).to_le_bytes());

    let mut field_at = HEADER_SIZE + struct_count * TEMPLATE_SIZE;
    for template in &builder.templates {
        out.extend_from_slice(&template.label.to_be_bytes());
        out.extend_from_slice(&(template.fields.len() as u32).to_le_bytes());
        let table = if template.fields.is_empty() {
            NO_OFFSET
        } else {
            field_at as u32
        };
        out.extend_from_slice(&table.to_le_bytes());
        out.extend_from_slice(&template.size.to_le_bytes());
        field_at += template.fields.len() * FIELD_SIZE;
    }
    for template in &builder.templates {
        for field in &template.fields {
            let type_and_flags = (u32::from(field.flags) << 16) | u32::from(field.code);
            out.extend_from_slice(&field.label.to_le_bytes());
            out.extend_from_slice(&type_and_flags.to_le_bytes());
            out.extend_from_slice(&field.offset.to_le_bytes());
        }
    }
    debug_assert_eq!(out.len(), tables_end);
    out.resize(data_offset, 0xFF);
    out.extend_from_slice(&builder.data);
    let padding = builder
        .padding
        .iter()
        .map(|&p| data_offset + p as usize)
        .collect();
    Ok((out, padding))
}

/// Read a GFF4 file into a record tree, using each field's declared type. Fails on the types the
/// writer does not produce (generics, TLK strings and the reader's unusual layouts).
pub fn read(gff: &Gff4) -> Result<Record> {
    read_struct(&gff.top_level())
}

fn read_struct(s: &Struct<'_>) -> Result<Record> {
    let mut record = Record::new();
    record.tag = s.label();
    for field in s.fields()? {
        if let Some(value) = read_field(s, field.kind, field.is_list, field.label)? {
            record.set(field.label, value);
            // After the set: `set` makes a string no null pointer, so the read's null mark comes last
            if field.kind == FieldType::String && !field.is_list && s.string_is_null(field.label)? {
                record.nulls.push(field.label);
            }
        }
    }
    Ok(record)
}

fn read_field(s: &Struct<'_>, kind: FieldType, is_list: bool, label: u32) -> Result<Option<Value>> {
    if kind == FieldType::Generic {
        // A generic (or a list of them) holds fields of their own types, keyed by index. It is
        // read as a record, so the writer stores it as a struct.
        return Ok(match s.get_generic(label)? {
            Some(generic) => Some(Value::Generic(read_struct(&generic)?)),
            None => None,
        });
    }
    if is_list {
        let items = read_list(s, kind, label)?;
        return Ok(Some(Value::List(kind, items)));
    }
    Ok(match kind {
        FieldType::Uint8 => s.get_uint(label)?.map(|v| Value::Uint8(v as u8)),
        FieldType::Uint16 => s.get_uint(label)?.map(|v| Value::Uint16(v as u16)),
        FieldType::Uint32 => s.get_uint(label)?.map(|v| Value::Uint32(v as u32)),
        FieldType::Uint64 => s.get_uint(label)?.map(Value::Uint64),
        FieldType::Sint8 => s.get_sint(label)?.map(|v| Value::Sint8(v as i8)),
        FieldType::Sint16 => s.get_sint(label)?.map(|v| Value::Sint16(v as i16)),
        FieldType::Sint32 => s.get_sint(label)?.map(|v| Value::Sint32(v as i32)),
        FieldType::Sint64 => s.get_sint(label)?.map(Value::Sint64),
        FieldType::Float32 => s.get_f32(label)?.map(Value::Float32),
        FieldType::Float64 => s.get_f64(label)?.map(Value::Float64),
        FieldType::Vector3f => s.get_vector3(label)?.map(Value::Vector3f),
        FieldType::Vector4f => s.get_vector4(label)?.map(Value::Vector4f),
        FieldType::Quaternionf => s.get_vector4(label)?.map(Value::Quaternionf),
        FieldType::Color4f => s.get_vector4(label)?.map(Value::Color4f),
        FieldType::String => s.get_string(label)?.map(Value::String),
        FieldType::TlkString => s
            .get_talk_string(label)?
            .map(|(reference, text)| Value::TlkString(reference, text)),
        FieldType::Struct => match s.get_struct(label)? {
            Some(child) => Some(Value::Struct(read_struct(&child)?)),
            None => None,
        },
        other => {
            return Err(Error::Unsupported(format!(
                "GFF4 reader: fields of {other:?} are not decoded"
            )))
        }
    })
}

fn read_list(s: &Struct<'_>, element: FieldType, label: u32) -> Result<Vec<Value>> {
    Ok(match element {
        FieldType::Struct => s
            .get_struct_list(label)?
            .unwrap_or_default()
            .into_iter()
            .map(|child| match child {
                Some(c) => read_struct(&c).map(Value::Struct),
                None => format_err("GFF4 reader: null struct in a list"),
            })
            .collect::<Result<_>>()?,
        FieldType::String => s
            .get_string_list(label)?
            .unwrap_or_default()
            .into_iter()
            .map(Value::String)
            .collect(),
        FieldType::Uint8 | FieldType::Uint16 | FieldType::Uint32 | FieldType::Uint64 => s
            .get_uint_list(label)?
            .unwrap_or_default()
            .into_iter()
            .map(|v| match element {
                FieldType::Uint8 => Value::Uint8(v as u8),
                FieldType::Uint16 => Value::Uint16(v as u16),
                FieldType::Uint32 => Value::Uint32(v as u32),
                _ => Value::Uint64(v),
            })
            .collect(),
        FieldType::Sint8 | FieldType::Sint16 | FieldType::Sint32 | FieldType::Sint64 => s
            .get_sint_list(label)?
            .unwrap_or_default()
            .into_iter()
            .map(|v| match element {
                FieldType::Sint8 => Value::Sint8(v as i8),
                FieldType::Sint16 => Value::Sint16(v as i16),
                FieldType::Sint32 => Value::Sint32(v as i32),
                _ => Value::Sint64(v),
            })
            .collect(),
        FieldType::Float32 => s
            .get_f32_list(label)?
            .unwrap_or_default()
            .into_iter()
            .map(Value::Float32)
            .collect(),
        FieldType::Float64 => s
            .get_f64_list(label)?
            .unwrap_or_default()
            .into_iter()
            .map(Value::Float64)
            .collect(),
        FieldType::Vector3f => s
            .get_vector3_list_padded(label)?
            .unwrap_or_default()
            .into_iter()
            .map(Value::Vector3f)
            .collect(),
        FieldType::Vector4f | FieldType::Quaternionf | FieldType::Color4f => s
            .get_vector_matrix_list(label)?
            .unwrap_or_default()
            .into_iter()
            .map(|v| {
                let q = [v[0], v[1], v[2], v[3]];
                match element {
                    FieldType::Quaternionf => Value::Quaternionf(q),
                    FieldType::Color4f => Value::Color4f(q),
                    _ => Value::Vector4f(q),
                }
            })
            .collect(),
        other => {
            return Err(Error::Unsupported(format!(
                "GFF4 reader: lists of {other:?} are not decoded"
            )))
        }
    })
}
