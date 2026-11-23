//! Probe over the real saves: every slot of `DAO_SAVES` (default `sample_saves/dao` in the cache)
//! is parsed as `SAVE`, and its top-level labels are printed. Ignored by default.

use std::path::PathBuf;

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

/// An integer field of any width, as i64.
fn int_of(value: Option<&aurora::gff4_write::Value>) -> Option<i64> {
    use aurora::gff4_write::Value;
    Some(match value? {
        Value::Uint8(v) => i64::from(*v),
        Value::Sint8(v) => i64::from(*v),
        Value::Uint16(v) => i64::from(*v),
        Value::Sint16(v) => i64::from(*v),
        Value::Uint32(v) => i64::from(*v),
        Value::Sint32(v) => i64::from(*v),
        Value::Uint64(v) => i64::try_from(*v).ok()?,
        Value::Sint64(v) => *v,
        _ => return None,
    })
}

/// One line per slot: the facts the field ids say, for checking the editor's labels.
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_facts_per_slot() {
    use aurora::gff4_write::Value;
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    for slot in &slots {
        let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
        let campaign = match root.get(16000) {
            Some(Value::Struct(c)) => match c.get(16014) {
                Some(Value::String(s)) => s.clone(),
                _ => "?".into(),
            },
            _ => "?".into(),
        };
        let pc = match root.get(16002) {
            Some(Value::Struct(p)) => p,
            _ => panic!("no playerchar"),
        };
        let hero = match pc.get(16208) {
            Some(Value::Struct(h)) => h,
            _ => panic!("no hero"),
        };
        let template = match hero.get(3) {
            Some(Value::String(s)) => s.clone(),
            _ => "?".into(),
        };
        let pos = match hero.get(4) {
            Some(Value::Vector3f(v)) => *v,
            _ => [f32::NAN; 3],
        };
        let played = int_of(pc.get(16298)).expect("time played");
        let party = match root.get(16003) {
            Some(Value::Struct(p)) => p,
            _ => panic!("no party"),
        };
        let money = int_of(party.get(16212)).expect("money");
        let pool = match party.get(16204) {
            Some(Value::List(_, items)) => items.len(),
            _ => 0,
        };
        let backpack = match party.get(16210) {
            Some(Value::List(_, items)) => items.len(),
            _ => 0,
        };
        let stats = match hero.get(16209) {
            Some(Value::Struct(s)) => s,
            _ => panic!("no stats"),
        };
        let statlist = match stats.get(16350) {
            Some(Value::List(_, items)) => items.clone(),
            _ => Vec::new(),
        };
        let mut level = String::new();
        for item in &statlist {
            if let Value::Struct(s) = item {
                if let (Some(Value::Uint32(i)), Some(Value::Uint32(b))) =
                    (s.get(16353), s.get(16300))
                {
                    if *i == 15 || *i == 19 {
                        level.push_str(&format!(" stat{i}={b}"));
                    }
                }
            }
        }
        let areas = match root.get(16001) {
            Some(Value::Struct(a)) => a.fields().len(),
            _ => 0,
        };
        println!(
            "{} campaign={campaign} hero={template} pos={pos:?} played={played} money={money} pool={pool} backpack={backpack} areas={areas}{level}",
            slot.name
        );
    }
}

/// The stat list of the hero in slot 1, as (index, base) pairs, and the heroic list.
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_hero_stats() {
    use aurora::gff4_write::Value;
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    let root = das::parse(&std::fs::read(&slots[0].das).unwrap()).unwrap();
    let Some(Value::Struct(pc) | Value::Generic(pc)) = root.get(16002) else {
        panic!()
    };
    let Some(Value::Struct(hero) | Value::Generic(hero)) = pc.get(16208) else {
        panic!()
    };
    let Some(Value::Struct(stats) | Value::Generic(stats)) = hero.get(16209) else {
        panic!()
    };
    for label in [16350u32, 16351, 16352] {
        match stats.get(label) {
            Some(Value::List(_, items)) => {
                let pairs: Vec<String> = items
                    .iter()
                    .filter_map(|v| match v {
                        Value::Struct(s) => Some(format!(
                            "{}={}",
                            int_of(s.get(16353)).unwrap_or(-1),
                            int_of(s.get(16300)).unwrap_or(-1)
                        )),
                        _ => None,
                    })
                    .collect();
                println!("label {label}: {}", pairs.join(" "));
            }
            Some(Value::Struct(s)) => {
                let fields: Vec<String> = s
                    .fields()
                    .iter()
                    .map(|(l, v)| format!("{l}:{:?}", short(v)))
                    .collect();
                println!("label {label} struct: {}", fields.join(" "));
            }
            other => println!("label {label}: {other:?}"),
        }
    }
}

fn short(v: &aurora::gff4_write::Value) -> String {
    use aurora::gff4_write::Value;
    match v {
        Value::Float32(f) => format!("{f}"),
        Value::Uint32(u) => format!("{u}u"),
        Value::Sint32(i) => format!("{i}"),
        Value::Uint8(u) => format!("{u}u8"),
        Value::Struct(r) => format!(
            "{{{}}}",
            r.fields()
                .iter()
                .map(|(l, v)| format!("{l}={}", short(v)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::List(_, items) => format!("[{}]", items.len()),
        other => format!("{other:?}").chars().take(30).collect(),
    }
}

/// Per slot: the met's area name and level, and the campaign's entry area (17101).
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_met() {
    use aurora::gff4_write::Value;
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    for slot in &slots {
        let met = das::parse_met(&std::fs::read(&slot.met).unwrap()).unwrap();
        let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
        let camp = match root.get(16000) {
            Some(Value::Struct(c)) => c,
            _ => panic!(),
        };
        let entry = match camp.get(17101) {
            Some(Value::String(s)) => s.clone(),
            _ => "?".into(),
        };
        let area_name = match met.get(16800) {
            Some(Value::String(s)) => s.clone(),
            _ => "?".into(),
        };
        println!(
            "MET {} area_name={area_name} met_level={} entry={entry} met_16803={:?} met_16806={:?}",
            slot.name,
            int_of(met.get(16802)).unwrap_or(-1),
            int_of(met.get(16803)),
            int_of(met.get(16806)),
        );
    }
}

/// `das::facts` for every slot, in the order of time played.
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_facts_api() {
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    let mut rows = Vec::new();
    for slot in &slots {
        let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
        let f = das::facts(&root).unwrap_or_else(|e| panic!("{}: {e}", slot.name));
        rows.push((f.time_played, slot.name.clone(), f));
    }
    rows.sort_by_key(|r| r.0);
    for (_, name, f) in rows {
        println!(
            "FACTS {name} played={} level={} xp={} money={} pool={} backpack={} areas={} pos={:?} ori={:?} campaign={} template={}",
            f.time_played, f.hero_level, f.hero_experience, f.money, f.pool_members, f.backpack_items, f.areas, f.hero_position, f.hero_orientation, f.campaign, f.hero_template
        );
    }
}

/// The children of the game state, the world map and the campaign, one level down.
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_area_pointers() {
    use aurora::gff4_write::Value;
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    let root = das::parse(&std::fs::read(&slots[0].das).unwrap()).unwrap();
    for (name, label) in [
        ("game_state", 16005u32),
        ("version", 16004),
        ("storysofar", 16008),
    ] {
        if let Some(Value::Struct(s) | Value::Generic(s)) = root.get(label) {
            for (l, v) in s.fields() {
                println!("{name}.{l}: {}", short(v));
            }
        }
    }
    let Some(Value::Struct(camp) | Value::Generic(camp)) = root.get(16000) else {
        panic!()
    };
    for label in [16780u32, 16504, 16840] {
        if let Some(Value::Struct(s) | Value::Generic(s)) = camp.get(label) {
            for (l, v) in s.fields() {
                println!("camp.{label}.{l}: {}", short(v));
            }
        }
    }
    for (l, v) in camp.fields() {
        if !matches!(v, Value::Struct(_)) {
            println!("camp.{l}: {}", short(v));
        }
    }
}

/// Every entry of the hero's stat generic, as index -> fields.
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_stat_entries() {
    use aurora::gff4_write::Value;
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    let root = das::parse(&std::fs::read(&slots[0].das).unwrap()).unwrap();
    let Some(Value::Struct(pc) | Value::Generic(pc)) = root.get(16002) else {
        panic!()
    };
    let Some(Value::Struct(hero) | Value::Generic(hero)) = pc.get(16208) else {
        panic!()
    };
    let Some(Value::Struct(stats) | Value::Generic(stats)) = hero.get(16209) else {
        panic!()
    };
    let Some(Value::Struct(list) | Value::Generic(list)) = stats.get(16350) else {
        panic!()
    };
    for (label, entry) in list.fields() {
        println!("entry {label}: {}", short(entry));
    }
}

/// The plot manager (16400) of slots 1 and 2: its fields and the first entries of its list.
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_plot_store() {
    use aurora::gff4_write::Value;
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    for name in ["Slot_2", "Slot_1"] {
        let slot = slots.iter().find(|s| s.name == name).unwrap();
        let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
        let Some(Value::Struct(party) | Value::Generic(party)) = root.get(16003) else {
            panic!()
        };
        let Some(manager) = party.get(16400) else {
            panic!("no 16400")
        };
        println!("PLOTS {name} manager={}", short(manager));
        if let Value::Struct(m) = manager {
            for (l, v) in m.fields() {
                println!("PLOTS {name} field {l}: {}", short(v));
            }
            if let Some(Value::List(kind, items)) = m.get(16401) {
                let vals: Vec<String> = items.iter().map(short).collect();
                println!(
                    "PLOTS {name} 16401 kind {kind:?} n={} first {:?}",
                    vals.len(),
                    &vals[..vals.len().min(12)]
                );
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(format!(
                        "{}/plots-{name}.txt",
                        std::env::var("PLOT_OUT").unwrap_or("/tmp".into())
                    ))
                    .ok();
                if let Some(f) = file.as_mut() {
                    use std::io::Write;
                    for v in &vals {
                        writeln!(f, "{v}").ok();
                    }
                }
            }
        }
    }
}

/// The raw value of the hero's name field in slot 2.
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_hero_name() {
    use aurora::gff4_write::Value;
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    let slot = slots.iter().find(|s| s.name == "Slot_2").unwrap();
    let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
    let Some(Value::Struct(pc) | Value::Generic(pc)) = root.get(16002) else {
        panic!()
    };
    let Some(Value::Struct(hero) | Value::Generic(hero)) = pc.get(16208) else {
        panic!()
    };
    println!(
        "NAME {:?}",
        hero.get(16255)
            .map(|v| format!("{v:?}").chars().take(200).collect::<String>())
    );
}

/// Membership flags of the pool members of slot 17 and slot 1.
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_membership() {
    use aurora::gff4_write::Value;
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    for name in ["Slot_19", "Slot_2"] {
        let slot = slots.iter().find(|s| s.name == name).unwrap();
        let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
        let Some(Value::Struct(party) | Value::Generic(party)) = root.get(16003) else {
            panic!()
        };
        let Some(Value::List(_, pool)) = party.get(16204) else {
            panic!()
        };
        for item in pool {
            let Value::Struct(m) = item else { continue };
            let t = match m.get(3) {
                Some(Value::String(s)) => s.clone(),
                _ => "?".into(),
            };
            let f = |l: u32| {
                format!(
                    "{:?}",
                    m.get(l)
                        .map(|v| format!("{v:?}").chars().take(24).collect::<String>())
                )
            };
            println!(
                "MEMBER {name} {t} 16203={} 16279={} 16280={} 16281={} 16282={}",
                f(16203),
                f(16279),
                f(16280),
                f(16281),
                f(16282)
            );
        }
        println!(
            "PARTY {name} leader={:?} selected={:?}",
            party.get(16278),
            party.get(16270)
        );
    }
}

/// The restore of every slot: area, companions, money and item counts.
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_restore_all() {
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    for slot in &slots {
        let root = das::parse(&std::fs::read(&slot.das).unwrap()).unwrap();
        let r = dragonage::save_session::restore_from_tree(&root)
            .unwrap_or_else(|e| panic!("{}: {e}", slot.name));
        let names: Vec<&str> = r.companions.iter().map(|c| c.template.as_str()).collect();
        println!(
            "RESTORE {} area={} companions={names:?} money={} backpack={} equipment={} hero_stats={} hero_pos={:?}",
            slot.name,
            r.area,
            r.money,
            r.backpack.len(),
            r.equipment.len(),
            r.hero.stats.len(),
            r.hero.position
        );
    }
}

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn probe_all_slots_parse() {
    let slots = das::list_slots(&saves_dir()).expect("saves folder");
    println!("{} slots", slots.len());
    for slot in &slots {
        let bytes = std::fs::read(&slot.das).expect("savegame.das");
        match das::parse(&bytes) {
            Ok(root) => {
                let labels: Vec<u32> = root.fields().iter().map(|(l, _)| *l).collect();
                println!("{} {} bytes OK labels {:?}", slot.name, bytes.len(), labels);
            }
            Err(e) => println!("{} {} bytes ERROR {e}", slot.name, bytes.len()),
        }
        let met = std::fs::read(&slot.met).expect("savegame.das.met");
        match das::parse_met(&met) {
            Ok(root) => println!("  met OK {} fields", root.fields().len()),
            Err(e) => println!("  met ERROR {e}"),
        }
    }
}
