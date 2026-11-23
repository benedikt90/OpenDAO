//! Diff of the area records of two real saves in the same area (ignored; `DAO_SAVES`). Lists the
//! top-level fields of the area entry that differ, and for the creature and placeable lists, how
//! many records differ.

use std::path::PathBuf;

use aurora::gff4_write::{Record, Value};
use dragonage::das;

fn saves_dir() -> PathBuf {
    match std::env::var("DAO_SAVES") {
        Ok(p) => PathBuf::from(p),
        Err(_) => {
            let home = std::env::var("HOME").unwrap_or_default();
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        }
    }
}

/// The entry of the area `area` in the area list.
fn area_entry(root: &Record, area: &str) -> Option<Record> {
    let Some(Value::Struct(areas) | Value::Generic(areas)) = root.get(16001) else {
        return None;
    };
    areas.fields().iter().find_map(|(_, v)| match v {
        Value::Struct(a) | Value::Generic(a) => match a.get(1) {
            Some(Value::String(t)) if t == area => Some(a.clone()),
            _ => None,
        },
        _ => None,
    })
}

fn records(list: Option<&Value>) -> Vec<Record> {
    match list {
        Some(Value::List(_, items)) => items
            .iter()
            .filter_map(|v| match v {
                Value::Struct(r) => Some(r.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn area_records_of_consecutive_saves_in_one_area() {
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    let a = slots.iter().find(|s| s.name == "Slot_18").unwrap();
    let b = slots.iter().find(|s| s.name == "Slot_20").unwrap();
    let ra = das::parse(&std::fs::read(&a.das).unwrap()).unwrap();
    let rb = das::parse(&std::fs::read(&b.das).unwrap()).unwrap();
    let area = "cli210ar_fort_second_floor";
    let ea = area_entry(&ra, area).expect("area in Slot_18");
    let eb = area_entry(&rb, area).expect("area in Slot_20");
    let labels: std::collections::BTreeSet<u32> = ea
        .fields()
        .iter()
        .chain(eb.fields().iter())
        .map(|(l, _)| *l)
        .collect();
    for label in labels {
        let va = ea.get(label).map(|v| format!("{v:?}"));
        let vb = eb.get(label).map(|v| format!("{v:?}"));
        if va != vb {
            println!(
                "AREADIFF label {label}: slot18 {} vs slot20 {}",
                va.map_or("-".into(), |s| s.chars().take(60).collect::<String>()),
                vb.map_or("-".into(), |s| s.chars().take(60).collect::<String>())
            );
        }
    }
    for label in [16010u32, 16011, 16012, 16017, 16623] {
        let (la, lb) = (records(ea.get(label)), records(eb.get(label)));
        let differing = la.iter().zip(lb.iter()).filter(|(x, y)| x != y).count();
        println!(
            "AREALIST {label}: slot18 {} records, slot20 {}, differing (same index) {differing}",
            la.len(),
            lb.len()
        );
    }
}
