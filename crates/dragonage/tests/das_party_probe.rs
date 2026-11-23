//! Probe of the party's approval list and pool member ids in the real saves (ignored).

use std::path::PathBuf;

use aurora::gff4_write::Value;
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

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_party_ids() {
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    for name in ["Slot_17", "Slot_19", "Slot_2"] {
        let slot = slots.iter().find(|s| s.name == name).unwrap();
        let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
        let Some(Value::Struct(party)) = root.get(16003) else {
            panic!()
        };
        println!(
            "PARTY {name} hero_object_id=23 leader={:?}",
            party.get(16278)
        );
        if let Some(Value::List(_, approvals)) = party.get(16275) {
            for a in approvals {
                if let Value::Struct(a) = a {
                    println!(
                        "APPROVAL {name} id={:?} level={:?}",
                        a.get(16276),
                        a.get(16277)
                    );
                }
            }
        }
        // The current area's creature records (16011) by object id
        let mut in_area = Vec::new();
        if let Some(Value::Struct(areas)) = root.get(16001) {
            for (_, entry) in areas.fields() {
                let Value::Struct(a) = entry else { continue };
                let Some(Value::String(tag)) = a.get(1) else {
                    continue;
                };
                let current = match root.get(16000) {
                    Some(Value::Struct(c)) => c.get(17101),
                    _ => None,
                };
                let Some(Value::String(current)) = current else {
                    continue;
                };
                if tag != current {
                    continue;
                }
                if let Some(Value::List(_, creatures)) = a.get(16011) {
                    for c in creatures {
                        if let Value::Struct(c) = c {
                            in_area.push((c.get(23).cloned(), c.get(3).cloned()));
                        }
                    }
                }
            }
        }
        println!(
            "AREA {name} creature records in the current area: {}",
            in_area.len()
        );
        for (id, t) in &in_area {
            println!("AREACREATURE {name} id={id:?} template={t:?}");
        }
        if let Some(Value::List(_, pool)) = party.get(16204) {
            for item in pool {
                let Value::Struct(m) = item else { continue };
                let t = match m.get(3) {
                    Some(Value::String(s)) => s.clone(),
                    _ => "?".into(),
                };
                println!(
                    "OBJID {name} {t} id={:?} 16203={:?}",
                    m.get(23),
                    m.get(16203)
                );
            }
        }
    }
}
