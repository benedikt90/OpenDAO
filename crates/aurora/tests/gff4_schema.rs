//! The GFF4 writer's layout rules, found in pass 375 against the real saves and DAOrigins.exe: the field table is
//! sorted by label (the game bisects it), a string's count includes its NUL, and a tree written in its own
//! file's templates gives the file back.

use aurora::gff4::{FieldType, Gff4};
use aurora::gff4_write::{read, write, write_with_schema, Record, Schema, Value};

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn tree() -> Record {
    let mut inner = Record::new();
    inner.set(7, Value::Float32(1.5));
    inner.set(3, Value::String("inner".into()));
    let mut root = Record::new();
    root.set(40, Value::Struct(inner.clone()));
    root.set(
        20,
        Value::List(
            FieldType::Struct,
            vec![Value::Struct(inner.clone()), Value::Struct(inner)],
        ),
    );
    root.set(10, Value::Vector3f([1.0, 2.0, 3.0]));
    root.set(
        30,
        Value::List(FieldType::Uint8, vec![Value::Uint8(1), Value::Uint8(2)]),
    );
    root
}

/// The game finds a field by a bisection over the template's field table (`FUN_004d5230` in DAOrigins.exe),
/// so the table must be sorted by label whatever order the record was filled in.
#[test]
fn a_field_table_is_sorted_by_label() {
    let mut root = Record::new();
    root.set(30, Value::Uint32(3));
    root.set(10, Value::Uint32(1));
    root.set(20, Value::Uint32(2));
    let bytes = write(&root, *b"TEST", *b"V1.1").unwrap();
    let table = u32_at(&bytes, 28 + 8) as usize;
    let labels: Vec<u32> = (0..3).map(|i| u32_at(&bytes, table + 12 * i)).collect();
    assert_eq!(labels, [10, 20, 30]);
}

/// A string's count includes its NUL, as in every real file (an empty string has count 1).
#[test]
fn a_string_count_includes_its_nul() {
    let mut root = Record::new();
    root.set(1, Value::String("ab".into()));
    root.set(2, Value::String(String::new()));
    let bytes = write(&root, *b"TEST", *b"V1.1").unwrap();
    let data = u32_at(&bytes, 24) as usize;
    let count_of = |pointer_at: usize| {
        let pointer = u32_at(&bytes, data + pointer_at) as usize;
        u32_at(&bytes, data + pointer)
    };
    assert_eq!(count_of(0), 3);
    assert_eq!(count_of(4), 1);
}

/// Writing a read-back tree in the file's own templates gives the file's bytes.
#[test]
fn a_tree_written_in_its_own_schema_gives_the_same_bytes() {
    let bytes = write(&tree(), *b"SAVE", *b"V1.1").unwrap();
    let schema = Schema::parse(&bytes).unwrap();
    let back = read(&Gff4::parse(bytes.clone()).unwrap()).unwrap();
    assert_eq!(back, tree());
    let again = write_with_schema(&back, &schema, *b"SAVE", *b"V1.1").unwrap();
    assert_eq!(again, bytes);
}

/// A field the schema lacks is added to its template, and an integer is cast to the stored width.
#[test]
fn a_schema_gains_the_fields_a_tree_adds() {
    let mut base = Record::new();
    base.set(5, Value::Uint32(1));
    let schema = Schema::parse(&write(&base, *b"TEST", *b"V1.1").unwrap()).unwrap();
    let mut tree = Record::new();
    tree.set(5, Value::Sint32(-4));
    tree.set(2, Value::String("extra".into()));
    let out = write_with_schema(&tree, &schema, *b"TEST", *b"V1.1").unwrap();
    let back = read(&Gff4::parse(out).unwrap()).unwrap();
    assert_eq!(back.get(5), Some(&Value::Uint32(-4i32 as u32)));
    assert_eq!(back.get(2), Some(&Value::String("extra".into())));
}

/// The writer does not turn a string into a number.
#[test]
fn a_value_of_the_wrong_kind_for_the_schema_is_refused() {
    let mut base = Record::new();
    base.set(5, Value::Uint32(1));
    let schema = Schema::parse(&write(&base, *b"TEST", *b"V1.1").unwrap()).unwrap();
    let mut tree = Record::new();
    tree.set(5, Value::String("x".into()));
    assert!(write_with_schema(&tree, &schema, *b"TEST", *b"V1.1").is_err());
}
