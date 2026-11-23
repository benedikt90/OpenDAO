//! Generic tables: records in one list whose tables hold different types under the same index.
//! The writer keeps each generic's own entry types, so the records round-trip unchanged.

use aurora::gff4::{FieldType, Gff4};
use aurora::gff4_write::{read, write, Record, Value};

fn table(entries: Vec<Value>) -> Value {
    let mut r = Record::new();
    for (i, v) in entries.into_iter().enumerate() {
        r.set(i as u32, v);
    }
    Value::Generic(r)
}

fn creature(value: Value) -> Record {
    let mut c = Record::new();
    c.set(23, Value::Uint32(7));
    c.set(
        17000,
        table(vec![
            Value::Struct(var("k", value.clone())),
            Value::Sint32(4),
        ]),
    );
    c
}

fn var(name: &str, value: Value) -> Record {
    let mut v = Record::new();
    v.set(17001, Value::String(name.into()));
    v.set(17003, value);
    v
}

#[test]
fn generic_tables_of_different_types_in_one_list_round_trip() {
    let mut root = Record::new();
    root.set(
        16011,
        Value::List(
            FieldType::Struct,
            vec![
                Value::Struct(creature(Value::Sint32(-100))),
                Value::Struct(creature(Value::Float32(0.5))),
            ],
        ),
    );
    let bytes = write(&root, *b"SAVE", *b"V1.1").unwrap();
    let back = read(&Gff4::parse(bytes.clone()).unwrap()).unwrap();
    assert_eq!(back, root);
    // Writing the read-back tree gives the same bytes
    assert_eq!(write(&back, *b"SAVE", *b"V1.1").unwrap(), bytes);
}

#[test]
fn a_wide_scalar_and_a_struct_entry_in_a_generic_round_trip() {
    let mut root = Record::new();
    root.set(
        1,
        table(vec![
            Value::Float64(2.25),
            Value::Struct(var("x", Value::Uint8(9))),
            Value::Sint16(-3),
        ]),
    );
    let back = read(&Gff4::parse(write(&root, *b"TEST", *b"V1.1").unwrap()).unwrap()).unwrap();
    assert_eq!(back, root);
}

#[test]
fn strings_inside_a_generic_are_refused() {
    let mut root = Record::new();
    root.set(1, table(vec![Value::String("no".into())]));
    assert!(write(&root, *b"TEST", *b"V1.1").is_err());
}
