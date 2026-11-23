//! Probe: where a real save's tree changes in a write and read back (ignored; `DAO_SAVES`).

use std::path::PathBuf;

use aurora::gff4_write::{Record, Value};
use dragonage::das;

/// Writes every slot's tree with the port's writer into `DAO_WRITE_OUT` (a scratch folder; never the sample
/// folder) and prints the sizes, so the game's layout can be compared with it (gaps/saves.md, section 22).
#[test]
#[ignore = "needs DAO_SAVES and DAO_WRITE_OUT (a scratch folder)"]
fn probe_write_layouts_to_a_scratch_folder() {
    let Ok(out) = std::env::var("DAO_WRITE_OUT") else {
        return;
    };
    let dir = saves_dir();
    for n in 1..=21 {
        let original = std::fs::read(dir.join(format!("Slot_{n}")).join("savegame.das")).unwrap();
        let written = das::write(&das::parse(&original).unwrap()).unwrap();
        let folder = PathBuf::from(&out).join(format!("Slot_{n}"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("savegame.das"), &written).unwrap();
        eprintln!(
            "slot {n:>2}: game {} bytes, written {} bytes",
            original.len(),
            written.len()
        );
    }
}

fn saves_dir() -> PathBuf {
    match std::env::var("DAO_SAVES") {
        Ok(p) => PathBuf::from(p),
        Err(_) => {
            let home = std::env::var("HOME").unwrap_or_default();
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        }
    }
}

/// Collect the paths where two trees differ (up to `max` of them).
fn diff(a: &Record, b: &Record, path: &str, out: &mut Vec<String>, max: usize) {
    if out.len() >= max {
        return;
    }
    for (label, va) in a.fields() {
        let here = format!("{path}/{label}");
        match b.get(*label) {
            None => out.push(format!(
                "{here}: missing after the round trip (was {})",
                format!("{va:?}").chars().take(160).collect::<String>()
            )),
            Some(vb) => value_diff(va, vb, &here, out, max),
        }
    }
    for (label, _) in b.fields() {
        if a.get(*label).is_none() {
            out.push(format!("{path}/{label}: added by the round trip"));
        }
    }
}

fn value_diff(a: &Value, b: &Value, path: &str, out: &mut Vec<String>, max: usize) {
    match (a, b) {
        (Value::Struct(x), Value::Struct(y)) | (Value::Generic(x), Value::Generic(y)) => {
            diff(x, y, path, out, max)
        }
        (Value::List(ka, xa), Value::List(kb, xb)) => {
            if ka != kb {
                out.push(format!("{path}: list kind {ka:?} became {kb:?}"));
            }
            if xa.len() != xb.len() {
                out.push(format!(
                    "{path}: list length {} became {}",
                    xa.len(),
                    xb.len()
                ));
            }
            for (i, (x, y)) in xa.iter().zip(xb.iter()).enumerate() {
                value_diff(x, y, &format!("{path}[{i}]"), out, max);
            }
        }
        _ if a == b => {}
        _ => out.push(
            format!("{path}: {a:?} became {b:?}")
                .chars()
                .take(300)
                .collect(),
        ),
    }
}

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_dead_creatures() {
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    for slot in &slots {
        let session = das::load_into_session(&std::fs::read(&slot.das).unwrap()).unwrap();
        let r = &session.restore;
        let dead: Vec<String> = r
            .creatures
            .iter()
            .filter(|c| c.current_health.is_some_and(|h| h <= 0.0))
            .map(|c| format!("{}:{:?}", c.template, c.current_health))
            .collect();
        println!(
            "DEAD {} area {} creatures {} dead {} {:?}",
            slot.name,
            r.area,
            r.creatures.len(),
            dead.len(),
            dead.iter().take(4).collect::<Vec<_>>()
        );
    }
}

/// Stat 7 (health) of the current area's creatures in a slot: its base and its other floats.
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_health_stat() {
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    for name in ["Slot_19", "Slot_17"] {
        let slot = slots.iter().find(|s| s.name == name).unwrap();
        let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
        let Some(Value::Generic(areas) | Value::Struct(areas)) = root.get(16001) else {
            continue;
        };
        let Some(Value::Struct(campaign)) = root.get(16000) else {
            continue;
        };
        let Some(Value::String(cur)) = campaign.get(17101) else {
            continue;
        };
        for (_, entry) in areas.fields() {
            let Value::Struct(a) = entry else { continue };
            if !matches!(a.get(1), Some(Value::String(t)) if t == cur) {
                continue;
            }
            let Some(Value::List(_, creatures)) = a.get(16011) else {
                continue;
            };
            for c in creatures {
                let Value::Struct(c) = c else { continue };
                let template = match c.get(3) {
                    Some(Value::String(s)) => s.clone(),
                    _ => String::new(),
                };
                let mut stat7 = String::from("none");
                if let Some(Value::Struct(sheet)) = c.get(16209) {
                    if let Some(Value::List(_, items)) = sheet.get(16350) {
                        for item in items {
                            if let Value::Struct(s) = item {
                                if matches!(s.get(16353), Some(Value::Uint16(7))) {
                                    stat7 = format!("{:?}", s.fields());
                                }
                            }
                        }
                    }
                }
                println!(
                    "HEALTHSTAT {name} {template} {}",
                    stat7.chars().take(200).collect::<String>()
                );
            }
        }
    }
}

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_party_store_type() {
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    let slot = slots.iter().find(|s| s.name == "Slot_2").unwrap();
    let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
    let Some(Value::Struct(campaign)) = root.get(16000) else {
        panic!()
    };
    let Some(Value::Generic(table)) = campaign.get(17000) else {
        panic!("no table")
    };
    for (_, entry) in table.fields() {
        if let Value::Struct(e) = entry {
            if let Some(Value::String(name)) = e.get(17001) {
                if name.starts_with("PARTY_STORE") {
                    println!("STORE {name} {:?}", e.get(17003));
                }
            }
        }
    }
}

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_round_trip_differences() {
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    let slot = slots.iter().find(|s| s.name == "Slot_1").unwrap();
    let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
    let again = das::parse(&das::write(&root).unwrap()).unwrap();
    let mut out = Vec::new();
    diff(&root, &again, "", &mut out, 25);
    for line in &out {
        println!("RTDIFF {line}");
    }
    println!("RTDIFF total shown {}", out.len());
}
