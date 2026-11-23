//! A saved creature's class is its package's `StartingClass` (pass 396).
//!
//! Every creature record of the 21 real saves (area creatures and party members; the hero excluded) stores its
//! package's `StartingClass` (`packages_base`) as its class base (property 27): 17,947 of 17,992 records over the
//! samples, the 45 others being the hero. The blueprint's `CurrentClass` base agrees in only 12,574, so the port's
//! blueprint reading was the wrong source for the class (the Redcliffe undead: base 1, package 2, saved class 19).
//!
//! Ignored: needs `DAO_PATH` (the install) and the sample saves (`DAO_SAVES`, default: the cache folder).
//! Run: `DAO_PATH=... cargo test -p dragonage --release --test creature_class_saves_real -- --ignored --nocapture`.

use std::path::PathBuf;

use aurora::dao::index_dao_with_names;
use aurora::gff3::Gff3;
use aurora::gff4_write::{Record, Value};
use dragonage::das::{self, label};
use dragonage::rules::tables::Tables;

fn collect<'a>(value: &'a Value, out: &mut Vec<&'a Record>) {
    match value {
        Value::Struct(r) | Value::Generic(r) => {
            if r.get(label::TEMPLATERESREF).is_some()
                && r.get(label::SAVEGAME_CREATURE_STATS).is_some()
            {
                out.push(r);
            }
            for (_, v) in r.fields() {
                collect(v, out);
            }
        }
        Value::List(_, items) => items.iter().for_each(|v| collect(v, out)),
        _ => {}
    }
}

/// A saved creature's base of property `index`, from its `CREATURE_STATS` list.
fn stat_base(creature: &Record, index: u32) -> Option<f32> {
    let (Value::Struct(stats) | Value::Generic(stats)) =
        creature.get(label::SAVEGAME_CREATURE_STATS)?
    else {
        return None;
    };
    let (Value::Struct(list) | Value::Generic(list)) = stats.get(label::SAVEGAME_STATLIST)? else {
        return None;
    };
    for (_, entry) in list.fields() {
        let (Value::Struct(e) | Value::Generic(e)) = entry else {
            continue;
        };
        let at = match e.get(label::SAVEGAME_STATPROPERTY_INDEX) {
            Some(Value::Sint32(v)) => *v as u32,
            Some(Value::Uint32(v)) => *v,
            Some(Value::Uint16(v)) => u32::from(*v),
            Some(Value::Sint16(v)) => *v as u32,
            _ => continue,
        };
        if at == index {
            if let Some(Value::Float32(b)) = e.get(label::SAVEGAME_STATPROPERTY_BASE) {
                return Some(*b);
            }
        }
    }
    None
}

#[test]
#[ignore = "needs DAO_PATH (the install) and the real saves"]
fn every_saved_creatures_class_is_its_packages_starting_class() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let dir = std::env::var_os("DAO_SAVES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").expect("HOME");
            PathBuf::from(home).join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        });
    let (rm, _names) = index_dao_with_names(&game).expect("index the install");
    let tables = Tables::load(&rm);
    let utc = aurora::filetype::from_extension("utc").expect("utc");

    let (mut checked, mut wrong) = (0, Vec::new());
    for slot in das::list_slots(&dir).expect("the saves folder") {
        let root = das::parse(&std::fs::read(&slot.das).expect("read")).expect("parse");
        let mut records = Vec::new();
        for (_, v) in root.fields() {
            collect(v, &mut records);
        }
        for record in records {
            let Some(Value::String(template)) = record.get(label::TEMPLATERESREF) else {
                continue;
            };
            let name = template.strip_suffix(".utc").unwrap_or(template);
            if name == "default_player" {
                continue;
            }
            let Some(class) = stat_base(record, 27) else {
                continue;
            };
            let Ok(data) = rm.get(name, utc) else {
                continue;
            };
            let Ok(gff) = Gff3::parse_expecting(&data, u32::from_be_bytes(*b"UTC ")) else {
                continue;
            };
            let package = gff.top().get_sint("Package").ok().flatten().unwrap_or(0) as i32;
            let Some(&starting) = tables.package_classes.get(&package) else {
                continue;
            };
            checked += 1;
            if class as i32 != starting {
                wrong.push(format!(
                    "{name}: saved {class}, package {package} gives {starting}"
                ));
            }
        }
    }
    eprintln!("{checked} creature records checked, {} differ", wrong.len());
    assert!(checked > 5000, "only {checked} creature records checked");
    assert!(
        wrong.is_empty(),
        "{} of {checked} differ: {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(10)]
    );
}
