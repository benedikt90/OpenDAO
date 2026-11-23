//! GFF4 writer round trips: every tree the writer takes reads back as the same tree through the
//! reader in `gff4.rs`.

use aurora::gff4::{FieldType, Gff4};
use aurora::gff4_write::{read, write, Record, Value};

fn sample() -> Record {
    let mut hero = Record::new();
    hero.set(3, Value::String("default_player".into()));
    hero.set(4, Value::Vector3f([134.4, 127.0, -0.13]));
    hero.set(5, Value::Vector4f([0.0, 0.0, -0.9, 0.4]));
    hero.set(23, Value::Uint32(121));
    hero.set(16212, Value::Sint32(-1));
    let mut stats = Record::new();
    stats.set(16300, Value::Uint32(7));
    stats.set(16353, Value::Uint32(15));
    hero.set(
        16209,
        Value::Struct({
            let mut s = Record::new();
            s.set(
                16350,
                Value::List(
                    FieldType::Struct,
                    vec![Value::Struct(stats.clone()), Value::Struct(stats)],
                ),
            );
            s.set(
                16306,
                Value::List(
                    FieldType::Uint32,
                    vec![Value::Uint32(3080), Value::Uint32(4020)],
                ),
            );
            s
        }),
    );

    // A list whose records differ: the second has a field the first lacks.
    let mut a = Record::new();
    a.set(1, Value::Uint16(5));
    a.set(2, Value::String("sword".into()));
    // The writer gives the label the second record has a default in this one, so it is set here.
    a.set(7, Value::Float32(0.0));
    let mut b = Record::new();
    b.set(1, Value::Uint16(9));
    b.set(2, Value::String("ünïcödé ✓".into()));
    b.set(7, Value::Float32(2.5));

    let mut root = Record::new();
    root.set(16002, Value::Struct(hero));
    root.set(
        16210,
        Value::List(FieldType::Struct, vec![Value::Struct(a), Value::Struct(b)]),
    );
    root.set(
        16016,
        Value::List(
            FieldType::Uint8,
            vec![Value::Uint8(0), Value::Uint8(255), Value::Uint8(7)],
        ),
    );
    root.set(16001, Value::List(FieldType::Struct, vec![]));
    root.set(16806, Value::String(String::new()));
    root.set(16807, Value::Float64(-0.125));
    root.set(16808, Value::Uint64(u64::MAX));
    root.set(16809, Value::Sint64(i64::MIN));
    root.set(16810, Value::Sint8(-8));
    root.set(16811, Value::Uint8(200));
    root.set(16812, Value::Sint16(-300));
    root.set(16813, Value::Uint16(60000));
    root.set(
        16814,
        Value::List(
            FieldType::String,
            vec![Value::String("a".into()), Value::String("bc".into())],
        ),
    );
    root
}

#[test]
fn writer_output_reads_back_as_the_same_tree() {
    let root = sample();
    let bytes = write(&root, *b"SAVE", *b"V1.1").unwrap();
    let gff = Gff4::parse(bytes).unwrap();
    assert_eq!(gff.type_id(), u32::from_be_bytes(*b"SAVE"));
    assert_eq!(gff.type_version(), u32::from_be_bytes(*b"V1.1"));
    assert!(!gff.is_big_endian());
    assert_eq!(read(&gff).unwrap(), root);
}

#[test]
fn writing_the_read_back_tree_gives_the_same_bytes() {
    let root = sample();
    let first = write(&root, *b"SAVE", *b"V1.1").unwrap();
    let reread = read(&Gff4::parse(first.clone()).unwrap()).unwrap();
    let second = write(&reread, *b"SAVE", *b"V1.1").unwrap();
    assert_eq!(first, second);
}

#[test]
fn editing_an_id_preserves_null_and_explicit_empty_strings_inside_a_list() {
    let mut outer = Record::new();
    let mut absent = Record::new();
    absent.set(23, Value::Uint32(100));
    let mut empty = Record::new();
    empty.set(23, Value::Uint32(101));
    empty.set(3, Value::String(String::new()));
    outer.set(
        1,
        Value::List(
            FieldType::Struct,
            vec![Value::Struct(absent), Value::Struct(empty)],
        ),
    );
    let roundtrip = |record: &Record| {
        let bytes = write(record, *b"SAVE", *b"V1.1").unwrap();
        read(&Gff4::parse(bytes).unwrap()).unwrap()
    };
    let mut loaded = roundtrip(&outer);
    loaded.visit_records_mut(&mut |row| {
        *row = row.map_fields(|label, value| match (label, value) {
            (23, Value::Uint32(id)) => Value::Uint32(id + 1),
            _ => value.clone(),
        });
    });
    let mut ids = Vec::new();
    roundtrip(&loaded).visit_records(&mut |row| {
        if let Some(Value::Uint32(id)) = row.get(23) {
            ids.push((*id, row.is_null(3)));
        }
    });
    assert_eq!(ids, [(101, true), (102, false)]);
}

#[test]
fn a_label_missing_from_one_record_of_a_list_reads_back_as_its_default() {
    let mut a = Record::new();
    a.set(1, Value::Uint8(1));
    let mut b = Record::new();
    b.set(2, Value::Sint32(-4));
    let mut root = Record::new();
    root.set(
        10,
        Value::List(FieldType::Struct, vec![Value::Struct(a), Value::Struct(b)]),
    );
    let back = read(&Gff4::parse(write(&root, *b"TEST", *b"V1.1").unwrap()).unwrap()).unwrap();
    let Some(Value::List(FieldType::Struct, items)) = back.get(10) else {
        panic!("list lost: {back:?}");
    };
    let Value::Struct(first) = &items[0] else {
        panic!()
    };
    let Value::Struct(second) = &items[1] else {
        panic!()
    };
    assert_eq!(first.get(1), Some(&Value::Uint8(1)));
    assert_eq!(first.get(2), Some(&Value::Sint32(0)));
    assert_eq!(second.get(1), Some(&Value::Uint8(0)));
    assert_eq!(second.get(2), Some(&Value::Sint32(-4)));
}

#[test]
fn an_empty_record_and_an_empty_list_round_trip() {
    let mut root = Record::new();
    root.set(1, Value::Struct(Record::new()));
    root.set(2, Value::List(FieldType::Uint32, Vec::new()));
    let back = read(&Gff4::parse(write(&root, *b"TEST", *b"V1.1").unwrap()).unwrap()).unwrap();
    assert_eq!(back, root);
}

#[test]
fn a_mixed_field_is_refused() {
    let mut root = Record::new();
    let mut a = Record::new();
    a.set(1, Value::Uint8(1));
    let mut b = Record::new();
    b.set(1, Value::String("x".into()));
    root.set(
        10,
        Value::List(FieldType::Struct, vec![Value::Struct(a), Value::Struct(b)]),
    );
    assert!(write(&root, *b"TEST", *b"V1.1").is_err());
}

#[test]
fn truncated_writer_output_is_refused() {
    let bytes = write(&sample(), *b"SAVE", *b"V1.1").unwrap();
    for len in [0, 4, 27, 40, bytes.len() / 2] {
        assert!(
            Gff4::parse(bytes[..len].to_vec()).is_err()
                || read(&Gff4::parse(bytes[..len].to_vec()).unwrap()).is_err()
        );
    }
}

/// The files the game writes hold no pointer for a generic with no entry (an area's empty ScriptVarTable): an empty generic
/// reads back as an absent one (pass 794).
#[test]
fn an_empty_generic_is_a_null_pointer() {
    let mut full = Record::new();
    full.set(0, Value::Sint32(5));
    let mut a = Record::new();
    a.set(3, Value::Generic(full));
    let mut b = Record::new();
    b.set(3, Value::Generic(Record::new()));
    let mut root = Record::new();
    root.set(
        10,
        Value::List(FieldType::Struct, vec![Value::Struct(a), Value::Struct(b)]),
    );
    let bytes = write(&root, *b"TEST", *b"V1.1").unwrap();
    let back = read(&Gff4::parse(bytes).unwrap()).unwrap();
    let Some(Value::List(_, items)) = back.get(10) else {
        panic!("the list")
    };
    let (Value::Struct(first), Value::Struct(second)) = (&items[0], &items[1]) else {
        panic!("the records")
    };
    assert!(matches!(first.get(3), Some(Value::Generic(g)) if !g.fields().is_empty()));
    assert!(
        !matches!(second.get(3), Some(Value::Generic(g)) if !g.fields().is_empty()),
        "an empty generic is null: {:?}",
        second.get(3)
    );
}
