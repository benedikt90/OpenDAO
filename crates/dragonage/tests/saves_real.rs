//! Ground-truth tests over the 21 real Dragon Age: Origins sample saves (one playthrough).
//!
//! The expected values are in `saves_real/expected.rs`. They were decoded from the save bytes by
//! `src-rs/scripts/saves_extract.py` (the aurora GFF4 reader dumps the tree; the field ids are
//! hypotheses, each checked against the saves; see `gaps/saves-tests.md`), independently of
//! `dragonage::das`. Regenerate them with
//! `saves_extract.py --json FILE --plo-dir DIR` and `saves_expected.py FILE`.
//!
//! Layers:
//! - Table self-checks (run by default): play order, timeline properties, identities.
//! - Format (ignored, real saves): raw headers, root fields, DDS, JPEG.
//! - API (ignored, feature `saves-api`): `dragonage::das` parse, facts, write, round trips, and
//!   the decoded records (party, plots, script variables, the current area).
//! - Session (feature `saves-session`): load a `.das` into the play session. Needs
//!   `das::load_into_session`, which is not written yet (see `gaps/saves-tests.md`).
//!
//! The real-save tests read `$DAO_SAVES` (the `Saves` folder) or the cache default, and skip with
//! a message when it is absent. Run them with
//! `cargo test -p dragonage --test saves_real --features saves-api -- --ignored`.

#[path = "saves_real/expected.rs"]
mod expected;

use expected::{SlotTruth, SLOTS};

// ----------------------------------------------------------------------------
// Table self-checks: no save files needed.
// ----------------------------------------------------------------------------

/// The slots in play order (the table's `play_order`).
fn in_play_order() -> Vec<&'static SlotTruth> {
    let mut v: Vec<&SlotTruth> = SLOTS.iter().collect();
    v.sort_by_key(|t| t.play_order);
    v
}

/// Assert that `value` never goes down along the play order.
fn non_decreasing<T: PartialOrd + Copy + std::fmt::Debug>(
    name: &str,
    value: impl Fn(&SlotTruth) -> T,
) {
    for pair in in_play_order().windows(2) {
        let (a, b) = (value(pair[0]), value(pair[1]));
        assert!(
            a <= b,
            "{name} goes down from slot {} ({a:?}) to slot {} ({b:?})",
            pair[0].slot,
            pair[1].slot
        );
    }
}

#[test]
fn table_slots_are_numbered_and_ordered_by_playtime() {
    for (i, t) in SLOTS.iter().enumerate() {
        assert_eq!(t.slot as usize, i + 1);
    }
    let mut by_time: Vec<&SlotTruth> = SLOTS.iter().collect();
    by_time.sort_by_key(|t| (t.met_playtime, t.slot));
    for (i, t) in by_time.iter().enumerate() {
        assert_eq!(t.play_order as usize, i, "play order of slot {}", t.slot);
    }
    // The play order is not the slot order.
    let played: Vec<u32> = in_play_order().iter().map(|t| t.slot).collect();
    assert_ne!(played, (1..=21).collect::<Vec<u32>>());
}

#[test]
fn timeline_progress_never_decreases() {
    non_decreasing("playtime (.met)", |t| t.met_playtime);
    non_decreasing("playtime (save)", |t| t.playtime);
    non_decreasing("hero level", |t| t.hero_level);
    non_decreasing("hero xp", |t| t.hero_xp);
    non_decreasing("area count", |t| t.area_count);
    non_decreasing("plot set bits", |t| t.plot_set_bits);
    non_decreasing("plots with bits", |t| t.plots_with_bits);
    non_decreasing("script variables", |t| t.script_var_count);
    non_decreasing("journal complete", |t| t.journal_complete);
    non_decreasing("storysofar events", |t| t.storysofar_events);
    non_decreasing("storysofar level-ups", |t| t.storysofar_levelups);
    // The world timer's day grows; its time of day is not monotone (it wraps within a day).
    non_decreasing("world timer day", |t| t.world_timer_day);
    non_decreasing("hero talents", |t| t.hero_talent_count);
    non_decreasing("hero skills", |t| t.hero_skill_count);
    non_decreasing("hero strength", |t| t.hero_attributes[0]);
    non_decreasing("hero magic", |t| t.hero_attributes[3]);
}

#[test]
fn timeline_creature_count_has_the_documented_exceptions() {
    // Creatures in areas can die between saves. The only decreases in play order are these.
    let mut dec: Vec<(u32, u32)> = Vec::new();
    for p in in_play_order().windows(2) {
        if p[1].creatures_total < p[0].creatures_total {
            dec.push((p[0].slot, p[1].slot));
        }
    }
    assert_eq!(dec, vec![(12, 11), (16, 4)]);
}

#[test]
fn timeline_playtime_matches_the_save_except_slot_18() {
    for t in SLOTS.iter() {
        if t.slot == 18 {
            // The `.met` says one second more than the save for this slot.
            assert_eq!(t.met_playtime, t.playtime + 1);
        } else {
            assert_eq!(t.met_playtime, t.playtime, "slot {}", t.slot);
        }
    }
}

#[test]
fn timeline_area_names_and_cif_areas_match_one_to_one() {
    for a in SLOTS.iter() {
        for b in SLOTS.iter() {
            assert_eq!(
                a.cif_area == b.cif_area,
                a.met_area_name == b.met_area_name,
                "slots {} and {}",
                a.slot,
                b.slot
            );
        }
    }
}

#[test]
fn timeline_identities_are_constant() {
    let first = &SLOTS[0];
    for t in SLOTS.iter() {
        assert_eq!(t.root_ids, first.root_ids, "root fields of slot {}", t.slot);
        assert_eq!(t.met_name, "Александра", "slot {}", t.slot);
        assert_eq!(
            (t.met_class, t.met_gender, t.met_race, t.met_background),
            (3, 2, 1, 5),
            "slot {}",
            t.slot
        );
        assert_eq!(t.hero_class_talents, &["Rogue"], "slot {}", t.slot);
        assert_eq!(t.dds, (512, 256, "DXT1", 65536), "slot {}", t.slot);
        assert_eq!(t.jpg, (256, 512), "slot {}", t.slot);
        assert_eq!(t.plot_count, 898, "slot {}", t.slot);
    }
}

// ----------------------------------------------------------------------------
// Real saves: format, through `save_das::inspect` (the port's own inspector) and raw bytes.
// ----------------------------------------------------------------------------

mod support {
    use std::path::PathBuf;

    /// The `Saves` folder of the sample saves, or `None` when it is not there.
    pub fn saves_dir() -> Option<PathBuf> {
        let dir = match std::env::var_os("DAO_SAVES") {
            Some(d) => PathBuf::from(d),
            None => PathBuf::from(std::env::var_os("HOME")?)
                .join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves"),
        };
        dir.is_dir().then_some(dir)
    }

    /// Return from a test with a message when there are no sample saves.
    macro_rules! saves_or_skip {
        () => {
            match $crate::support::saves_dir() {
                Some(dir) => dir,
                None => {
                    eprintln!("skipping: no sample saves (set DAO_SAVES to the Saves folder)");
                    return;
                }
            }
        };
    }
    pub(crate) use saves_or_skip;

    pub fn slot_bytes(dir: &std::path::Path, slot: u32, file: &str) -> Vec<u8> {
        let path = dir.join(format!("Slot_{slot}")).join(file);
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }
}

/// Big-endian tag text of the first four header bytes.
fn tag(bytes: &[u8], at: usize) -> String {
    String::from_utf8_lossy(&bytes[at..at + 4]).into_owned()
}

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn format_raw_headers_are_gff4_save_and_met() {
    use support::{saves_or_skip, slot_bytes};
    let dir = saves_or_skip!();
    for t in SLOTS.iter() {
        let das = slot_bytes(&dir, t.slot, "savegame.das");
        assert_eq!(tag(&das, 0), "GFF ", "slot {}", t.slot);
        assert_eq!(tag(&das, 4), "V4.0", "slot {}", t.slot);
        assert_eq!(tag(&das, 8), "PC  ", "slot {}", t.slot);
        assert_eq!(tag(&das, 12), "SAVE", "slot {}", t.slot);
        assert_eq!(tag(&das, 16), "V1.1", "slot {}", t.slot);
        assert_eq!(das.len() as u64, t.das_len, "slot {}", t.slot);

        let met = slot_bytes(&dir, t.slot, "savegame.das.met");
        assert_eq!(tag(&met, 0), "GFF ");
        assert_eq!(tag(&met, 4), "V4.0");
        assert_eq!(tag(&met, 8), "PC  ");
        assert_eq!(tag(&met, 12), "SVMT");
        assert_eq!(tag(&met, 16), "V1.1");
        assert_eq!(met.len() as u64, t.met_len, "slot {}", t.slot);
    }
}

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn format_root_fields_by_the_port_inspector() {
    use support::{saves_or_skip, slot_bytes};
    let dir = saves_or_skip!();
    for t in SLOTS.iter() {
        let das = slot_bytes(&dir, t.slot, "savegame.das");
        let info = dragonage::save_das::inspect(&das).expect("GFF4");
        assert_eq!(info.platform, "PC  ");
        assert_eq!(info.type_id, "SAVE");
        assert_eq!(info.type_version, "V1.1");
        let labels: Vec<u32> = info.top.iter().map(|f| f.label).collect();
        assert_eq!(labels, t.root_ids, "slot {}", t.slot);
        // Lists per aurora: SAVEGAME_AREALIST (16001, a generic keyed by index), SAVEGAME_ADDINSLIST
        // (16006) and SAVEGAME_WORLDDATABASE (16500). Every other root field is a single struct.
        let lists: Vec<u32> = info
            .top
            .iter()
            .filter(|f| f.is_list)
            .map(|f| f.label)
            .collect();
        assert_eq!(lists, vec![16001, 16006, 16500], "slot {}", t.slot);
    }
}

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn format_screenshots_are_dds_dxt1_and_jpeg() {
    use support::{saves_or_skip, slot_bytes};
    let dir = saves_or_skip!();
    for t in SLOTS.iter() {
        let dds = slot_bytes(&dir, t.slot, "screen.dds");
        assert_eq!(&dds[0..4], b"DDS ", "slot {}", t.slot);
        let u32_at = |at: usize| u32::from_le_bytes(dds[at..at + 4].try_into().unwrap());
        assert_eq!(u32_at(4), 124, "header size");
        assert_eq!(u32_at(12), t.dds.1, "height");
        assert_eq!(u32_at(16), t.dds.0, "width");
        assert_eq!(&dds[84..88], t.dds.2.as_bytes(), "fourcc");
        assert_eq!((dds.len() - 128) as u64, t.dds.3, "payload");

        // Hero.jpg (in the slot folder): the baseline SOF0 marker gives the size.
        let jpg = slot_bytes(&dir, t.slot, "Hero.jpg");
        let sof = (2..jpg.len() - 9)
            .find(|&i| jpg[i] == 0xFF && matches!(jpg[i + 1], 0xC0..=0xC2))
            .expect("SOF marker");
        let h = u16::from_be_bytes([jpg[sof + 5], jpg[sof + 6]]);
        let w = u16::from_be_bytes([jpg[sof + 7], jpg[sof + 8]]);
        assert_eq!((u32::from(w), u32::from(h)), t.jpg, "Hero.jpg size");
    }
}

// ----------------------------------------------------------------------------
// API tests against `dragonage::das` and `aurora::gff4_write`.
// ----------------------------------------------------------------------------

#[cfg(feature = "saves-api")]
mod api {
    use super::expected::{SlotTruth, VarValue, GLOBAL_VARS, MILESTONES, SLOTS};
    use super::support::saves_or_skip;
    use aurora::gff4_write::{Record, Value};
    use dragonage::das::{self, label, SlotFiles};
    use std::path::Path;

    /// The integer value of a field of any width, if it is one.
    fn int_opt(v: Option<&Value>) -> Option<i64> {
        Some(match v? {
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

    fn int(v: Option<&Value>) -> i64 {
        int_opt(v).unwrap_or_else(|| panic!("expected an integer, got {v:?}"))
    }

    fn text(v: Option<&Value>) -> &str {
        match v {
            Some(Value::String(s)) | Some(Value::TlkString(_, s)) => s,
            other => panic!("expected a string, got {other:?}"),
        }
    }

    fn rec(v: Option<&Value>) -> &Record {
        match v {
            // A generic is a record of its entries (the writer keeps generics as their own value)
            Some(Value::Struct(r) | Value::Generic(r)) => r,
            other => panic!("expected a struct, got {other:?}"),
        }
    }

    fn items(v: Option<&Value>) -> &[Value] {
        match v {
            Some(Value::List(_, items)) => items,
            None => &[],
            other => panic!("expected a list, got {other:?}"),
        }
    }

    fn float(v: Option<&Value>) -> f32 {
        match v {
            Some(Value::Float32(f)) => *f,
            other => panic!("expected a float, got {other:?}"),
        }
    }

    /// Float comparison for values that came through decimal text.
    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() <= 1e-4 * b.abs().max(1.0)
    }

    /// A creature's base value of stat `id` (its stat list is a generic keyed by index).
    fn stat_base(creature: &Record, id: u32) -> Option<f32> {
        let stats = rec(creature.get(label::SAVEGAME_CREATURE_STATS));
        for (_, entry) in rec(stats.get(label::SAVEGAME_STATLIST)).fields() {
            let Value::Struct(e) = entry else { continue };
            if int_opt(e.get(label::SAVEGAME_STATPROPERTY_INDEX)) == Some(i64::from(id)) {
                return Some(float(e.get(label::SAVEGAME_STATPROPERTY_BASE)));
            }
        }
        None
    }

    fn slots(dir: &Path) -> Vec<SlotFiles> {
        let slots = das::list_slots(dir).expect("the saves folder");
        assert_eq!(slots.len(), 21);
        slots
    }

    fn parse_slot(s: &SlotFiles) -> Record {
        das::parse(&std::fs::read(&s.das).expect("savegame.das")).expect("parses as SAVE V1.1")
    }

    fn truth(slot: u32) -> &'static SlotTruth {
        &SLOTS[slot as usize - 1]
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_lists_the_21_slots_in_order() {
        let dir = saves_or_skip!();
        for (i, s) in slots(&dir).iter().enumerate() {
            assert_eq!(s.number as usize, i + 1);
            assert_eq!(s.name, format!("Slot_{}", i + 1));
        }
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_parses_every_slot_with_the_table_root_fields() {
        let dir = saves_or_skip!();
        for s in slots(&dir) {
            let root = parse_slot(&s);
            let labels: Vec<u32> = root.fields().iter().map(|(l, _)| *l).collect();
            assert_eq!(labels, truth(s.number).root_ids, "slot {}", s.number);
        }
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_met_matches_the_table() {
        let dir = saves_or_skip!();
        for s in slots(&dir) {
            let t = truth(s.number);
            let met = das::parse_met(&std::fs::read(&s.met).unwrap()).expect("parses as SVMT V1.1");
            assert_eq!(
                int(met.get(16801)),
                i64::from(t.met_playtime),
                "slot {}",
                s.number
            );
            assert_eq!(text(met.get(16800)), t.met_area_name, "slot {}", s.number);
            assert_eq!(text(met.get(16808)), t.met_save_name, "slot {}", s.number);
            assert_eq!(
                int(met.get(16802)),
                i64::from(t.met_level),
                "slot {}",
                s.number
            );
            assert_eq!(
                int(met.get(16803)),
                i64::from(t.met_class),
                "slot {}",
                s.number
            );
            assert_eq!(
                int(met.get(16804)),
                i64::from(t.met_gender),
                "slot {}",
                s.number
            );
            assert_eq!(
                int(met.get(16805)),
                i64::from(t.met_race),
                "slot {}",
                s.number
            );
            assert_eq!(
                int(met.get(16806)),
                i64::from(t.met_background),
                "slot {}",
                s.number
            );
            assert_eq!(text(met.get(16807)), t.met_name, "slot {}", s.number);
        }
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_facts_match_the_table() {
        let dir = saves_or_skip!();
        for s in slots(&dir) {
            let t = truth(s.number);
            let root = parse_slot(&s);
            let f = das::facts(&root).expect("facts");
            assert_eq!(f.campaign, "single player", "slot {}", s.number);
            assert_eq!(f.hero_template, "default_player", "slot {}", s.number);
            assert_eq!(f.hero_level, t.hero_level, "slot {}", s.number);
            assert_eq!(f.hero_experience, t.hero_xp, "slot {}", s.number);
            assert_eq!(f.time_played, i64::from(t.playtime), "slot {}", s.number);
            assert_eq!(f.money, i64::from(t.money), "slot {}", s.number);
            assert_eq!(f.pool_members, t.party.len(), "slot {}", s.number);
            assert_eq!(
                f.backpack_items, t.backpack_stacks as usize,
                "slot {}",
                s.number
            );
            assert_eq!(f.areas, t.area_count as usize, "slot {}", s.number);
            for i in 0..3 {
                assert!(
                    close(f.hero_position[i], t.hero_position[i]),
                    "slot {} position {i}",
                    s.number
                );
            }
            for i in 0..4 {
                assert!(
                    close(f.hero_orientation[i], t.hero_orientation[i]),
                    "slot {} orientation {i}",
                    s.number
                );
            }
        }
    }

    /// The active party under the rule of `save_session` (statuses 1 and 7; gaps/saves.md section 21): at
    /// most three companions in every slot (the party holds the hero and three), and the named ones in the
    /// slots where the statuses show them. Bit 0 would give four in Slots 18 and 20 and eight in Slot 21.
    #[test]
    #[ignore = "needs DAO_SAVES (the real saves); feature saves-api"]
    fn api_active_party_rule_matches_the_statuses() {
        const PARTY_STATUS: u32 = 16203;
        let dir = saves_or_skip!();
        let named: &[(u32, &[&str])] = &[
            (2, &["gen00fl_alistair"]),
            (
                12,
                &["gen00fl_oghren", "gen00fl_morrigan", "gen00fl_leliana"],
            ),
            (
                17,
                &["gen00fl_alistair", "gen00fl_wynne", "gen00fl_morrigan"],
            ),
            (
                18,
                &["gen00fl_loghain", "gen00fl_morrigan", "gen00fl_zevran"],
            ),
            (
                20,
                &["gen00fl_loghain", "gen00fl_morrigan", "gen00fl_zevran"],
            ),
            (19, &[]),
            (21, &[]),
        ];
        for s in slots(&dir) {
            let root = parse_slot(&s);
            let party = rec(root.get(label::SAVEGAME_PARTYLIST));
            let mut active: Vec<&str> = Vec::new();
            for member in items(party.get(label::SAVEGAME_PARTYPOOLMEMBERS)) {
                let Value::Struct(m) = member else {
                    panic!("party member is not a struct")
                };
                let template = text(m.get(label::TEMPLATERESREF));
                let status = int_opt(m.get(PARTY_STATUS));
                if template.starts_with("gen00fl_") && matches!(status, Some(1) | Some(7)) {
                    active.push(template);
                }
            }
            assert!(
                active.len() <= 3,
                "slot {}: {} active companions {active:?}",
                s.number,
                active.len()
            );
            if let Some((_, want)) = named.iter().find(|(n, _)| *n == s.number) {
                let mut got = active.clone();
                got.sort_unstable();
                let mut want: Vec<&str> = want.to_vec();
                want.sort_unstable();
                assert_eq!(got, want, "slot {} active companions", s.number);
            }
        }
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_hero_and_party_match_the_table() {
        let dir = saves_or_skip!();
        for s in slots(&dir) {
            let t = truth(s.number);
            let root = parse_slot(&s);
            let hero =
                rec(rec(root.get(label::SAVEGAME_PLAYERCHAR)).get(label::SAVEGAME_PLAYERCHAR_CHAR));
            for (i, id) in [1u32, 2, 3, 4, 5, 6].iter().enumerate() {
                assert!(
                    close(stat_base(hero, *id).unwrap(), t.hero_attributes[i] as f32),
                    "slot {} attr {id}",
                    s.number
                );
            }
            assert_eq!(
                stat_base(hero, 15),
                Some(t.hero_level as f32),
                "slot {}",
                s.number
            );
            assert_eq!(
                stat_base(hero, 19),
                Some(t.hero_xp as f32),
                "slot {}",
                s.number
            );
            let hs = rec(hero.get(label::SAVEGAME_CREATURE_STATS));
            assert_eq!(
                items(hs.get(16306)).len(),
                t.hero_talent_count as usize,
                "slot {} talents",
                s.number
            );
            assert_eq!(
                items(hs.get(16307)).len(),
                t.hero_skill_count as usize,
                "slot {} skills",
                s.number
            );
            for (i, id) in [34u32, 35, 36, 38].iter().enumerate() {
                let v = stat_base(hero, *id).unwrap_or(0.0);
                assert_eq!(v as u32, t.hero_unspent[i], "slot {} pool {id}", s.number);
            }

            let party = rec(root.get(label::SAVEGAME_PARTYLIST));
            let pool = items(party.get(label::SAVEGAME_PARTYPOOLMEMBERS));
            assert_eq!(pool.len(), t.party.len(), "slot {} party size", s.number);
            for (member, want) in pool.iter().zip(t.party.iter()) {
                let Value::Struct(m) = member else {
                    panic!("party member is not a struct")
                };
                assert_eq!(
                    text(m.get(label::TEMPLATERESREF)),
                    want.template,
                    "slot {}",
                    s.number
                );
                assert_eq!(
                    stat_base(m, 15),
                    Some(want.level as f32),
                    "slot {} {}",
                    s.number,
                    want.template
                );
                assert_eq!(
                    stat_base(m, 19),
                    Some(want.xp as f32),
                    "slot {} {}",
                    s.number,
                    want.template
                );
                let ms = rec(m.get(label::SAVEGAME_CREATURE_STATS));
                assert_eq!(
                    items(ms.get(16306)).len(),
                    want.talents as usize,
                    "slot {} {}",
                    s.number,
                    want.template
                );
                assert_eq!(
                    items(ms.get(16307)).len(),
                    want.skills as usize,
                    "slot {} {}",
                    s.number,
                    want.template
                );
                for (i, id) in [34u32, 35, 36, 38].iter().enumerate() {
                    let v = stat_base(m, *id).unwrap_or(0.0);
                    assert_eq!(
                        v as u32, want.unspent[i],
                        "slot {} {} pool {id}",
                        s.number, want.template
                    );
                }
            }
            assert_eq!(
                int(party.get(label::SAVEGAME_MONEY)),
                i64::from(t.money),
                "slot {}",
                s.number
            );
        }
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_backpack_matches_the_table() {
        let dir = saves_or_skip!();
        for s in slots(&dir) {
            let t = truth(s.number);
            let root = parse_slot(&s);
            let bag = items(rec(root.get(label::SAVEGAME_PARTYLIST)).get(label::SAVEGAME_BACKPACK));
            assert_eq!(
                bag.len(),
                t.backpack_stacks as usize,
                "slot {} stacks",
                s.number
            );
            let mut quantity = 0i64;
            let mut distinct = std::collections::BTreeSet::new();
            let (mut health, mut mana, mut injury) = (0u32, 0u32, 0u32);
            for it in bag {
                let Value::Struct(it) = it else {
                    panic!("item is not a struct")
                };
                quantity += int_opt(it.get(1002)).unwrap_or(1);
                let resref = text(it.get(label::TEMPLATERESREF)).to_string();
                match resref.as_str() {
                    "gen_im_qck_health_101" => health += 1,
                    "gen_im_qck_mana_101" => mana += 1,
                    "gen_im_qck_injury_201" => injury += 1,
                    _ => {}
                }
                distinct.insert(resref);
            }
            assert_eq!(
                quantity,
                i64::from(t.backpack_quantity),
                "slot {} quantity",
                s.number
            );
            assert_eq!(
                distinct.len(),
                t.backpack_distinct as usize,
                "slot {} distinct",
                s.number
            );
            assert_eq!(
                (health, mana, injury),
                (
                    t.backpack_health_101_stacks,
                    t.backpack_mana_101_stacks,
                    t.backpack_injury_201_stacks
                ),
                "slot {} items",
                s.number
            );
        }
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_plots_match_the_table() {
        let dir = saves_or_skip!();
        let mut first_guids: Option<Vec<String>> = None;
        for s in slots(&dir) {
            let t = truth(s.number);
            let root = parse_slot(&s);
            let pm =
                rec(rec(root.get(label::SAVEGAME_PARTYLIST)).get(label::SAVEGAME_PLOT_MANAGER));
            let plots = items(pm.get(16401));
            assert_eq!(
                plots.len(),
                t.plot_count as usize,
                "slot {} plot count",
                s.number
            );
            let mut with_bits = 0u32;
            let mut bits = 0u32;
            let mut guids = Vec::new();
            for p in plots {
                let Value::Struct(p) = p else {
                    panic!("plot is not a struct")
                };
                guids.push(text(p.get(16402)).to_string());
                let n: u32 = [16403u32, 16404, 16405, 16406]
                    .iter()
                    .map(|l| (int(p.get(*l)) as u32).count_ones())
                    .sum();
                bits += n;
                if n > 0 {
                    with_bits += 1;
                }
            }
            assert_eq!(
                with_bits, t.plots_with_bits,
                "slot {} plots with bits",
                s.number
            );
            assert_eq!(bits, t.plot_set_bits, "slot {} set bits", s.number);
            match &first_guids {
                None => first_guids = Some(guids),
                Some(g) => assert_eq!(&guids, g, "slot {} plot GUIDs differ from slot 1", s.number),
            }
        }
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_script_variables_match_the_table() {
        let dir = saves_or_skip!();
        for s in slots(&dir) {
            let t = truth(s.number);
            let root = parse_slot(&s);
            let table = rec(rec(root.get(label::SAVEGAME_CAMPAIGN)).get(17000));
            let entries = table.fields();
            assert_eq!(
                entries.len(),
                t.script_var_count as usize,
                "slot {} count",
                s.number
            );
            let slot_index = s.number as usize - 1;
            for (name, values) in GLOBAL_VARS.iter() {
                let found = entries.iter().find_map(|(_, e)| match e {
                    Value::Struct(e) if matches!(e.get(17001), Some(Value::String(n)) if n.as_str() == *name) => {
                        e.get(17003)
                    }
                    _ => None,
                });
                match (values[slot_index], found) {
                    (None, None) => {}
                    (Some(VarValue::Int(i)), Some(v)) => {
                        assert_eq!(int(Some(v)), i, "slot {} {name}", s.number)
                    }
                    (Some(VarValue::Float(f)), Some(v)) => {
                        let got = match v {
                            Value::Float32(x) => f64::from(*x),
                            Value::Float64(x) => *x,
                            other => panic!("slot {} {name}: {other:?}", s.number),
                        };
                        assert!(
                            (got - f).abs() <= 1e-4 * f.abs().max(1.0),
                            "slot {} {name}",
                            s.number
                        );
                    }
                    (Some(VarValue::Str(x)), Some(v)) => {
                        assert_eq!(text(Some(v)), x, "slot {} {name}", s.number)
                    }
                    (want, got) => panic!("slot {} {name}: want {want:?}, got {got:?}", s.number),
                }
            }
        }
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_current_area_objects_match_the_table() {
        let dir = saves_or_skip!();
        for s in slots(&dir) {
            let t = truth(s.number);
            let root = parse_slot(&s);
            let campaign = rec(root.get(label::SAVEGAME_CAMPAIGN));
            let cif = text(campaign.get(17101));
            assert_eq!(cif, t.current_area, "slot {}", s.number);
            let areas = rec(root.get(label::SAVEGAME_AREALIST));
            let area = areas
                .fields()
                .iter()
                .find_map(|(_, a)| match a {
                    Value::Struct(a) if matches!(a.get(label::TAG), Some(Value::String(tag)) if tag.as_str() == cif) => {
                        Some(a)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("slot {}: no area {cif}", s.number));
            let pl = items(area.get(16010));
            assert_eq!(
                pl.len(),
                t.current_placeables.len(),
                "slot {} placeables",
                s.number
            );
            for (got, want) in pl.iter().zip(t.current_placeables.iter()) {
                let Value::Struct(p) = got else {
                    panic!("placeable is not a struct")
                };
                assert_eq!(
                    text(p.get(label::TEMPLATERESREF)),
                    want.template,
                    "slot {}",
                    s.number
                );
                assert_eq!(text(p.get(16222)), want.tag, "slot {}", s.number);
                assert_eq!(
                    int(p.get(16100)),
                    want.state,
                    "slot {} state of {}",
                    s.number,
                    want.tag
                );
                assert_eq!(
                    int(p.get(16102)),
                    want.useable,
                    "slot {} useable of {}",
                    s.number,
                    want.tag
                );
                assert_eq!(
                    int(p.get(16201)),
                    want.active,
                    "slot {} active of {}",
                    s.number,
                    want.tag
                );
                assert_eq!(
                    int(p.get(16251)),
                    want.health,
                    "slot {} health of {}",
                    s.number,
                    want.tag
                );
                assert_eq!(
                    int(p.get(16252)),
                    want.max_health,
                    "slot {} max health of {}",
                    s.number,
                    want.tag
                );
            }
            let cr = items(area.get(16011));
            assert_eq!(
                cr.len(),
                t.current_creatures.len(),
                "slot {} creatures",
                s.number
            );
            for (got, want) in cr.iter().zip(t.current_creatures.iter()) {
                let Value::Struct(c) = got else {
                    panic!("creature is not a struct")
                };
                assert_eq!(
                    text(c.get(label::TEMPLATERESREF)),
                    want.template,
                    "slot {}",
                    s.number
                );
                assert_eq!(int(c.get(16201)), want.active, "slot {} active", s.number);
                assert_eq!(int(c.get(16612)), want.rank, "slot {} rank", s.number);
                assert_eq!(int(c.get(16460)), want.race, "slot {} race", s.number);
            }
        }
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_milestone_plot_flags_switch_on_once_and_stay() {
        let dir = saves_or_skip!();
        for s in slots(&dir) {
            let t = truth(s.number);
            let root = parse_slot(&s);
            let pm =
                rec(rec(root.get(label::SAVEGAME_PARTYLIST)).get(label::SAVEGAME_PLOT_MANAGER));
            for m in MILESTONES.iter() {
                let plot = items(pm.get(16401))
                    .iter()
                    .find_map(|p| match p {
                        Value::Struct(p) if matches!(p.get(16402), Some(Value::String(g)) if g.as_str() == m.plot_guid) => Some(p),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("slot {}: no plot {} for {}", s.number, m.plot, m.flag));
                let word = 16403 + m.flag_id / 32;
                let bit = m.flag_id % 32;
                let set = (int(plot.get(word)) as u32 >> bit) & 1 == 1;
                assert_eq!(
                    set,
                    t.play_order >= m.first_play_order,
                    "slot {} (play order {}): {} should be {}",
                    s.number,
                    t.play_order,
                    m.flag,
                    t.play_order >= m.first_play_order
                );
            }
        }
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn api_round_trip_is_semantically_equal_for_every_slot() {
        let dir = saves_or_skip!();
        for s in slots(&dir) {
            let root = parse_slot(&s);
            let bytes = das::write(&root).expect("writes");
            let again = das::parse(&bytes).expect("the written bytes parse");
            assert_eq!(
                again, root,
                "slot {}: the tree changed in the round trip",
                s.number
            );
            assert_eq!(
                das::facts(&again).unwrap(),
                das::facts(&root).unwrap(),
                "slot {}",
                s.number
            );
        }
    }

    // Byte equality with the game's files (all but their stale padding) is tested in saves_writer.rs

    #[test]
    fn api_rejects_what_is_not_a_save() {
        assert!(das::parse(b"").is_err());
        assert!(das::parse(b"not a gff file at all").is_err());
        assert!(das::parse_met(b"not a gff file at all").is_err());
    }
}

// ----------------------------------------------------------------------------
// Session: a `.das` loaded into the play session. Not written yet.
// ----------------------------------------------------------------------------

#[cfg(feature = "saves-session")]
mod session {
    use dragonage::das::load_into_session;
    use dragonage::save_session::ScriptValue;

    use super::expected::{VarValue, GLOBAL_VARS, SLOTS};
    use super::support::saves_or_skip;

    /// Every slot is read into the session (`das::load_into_session`) and compared with the table:
    /// the area, the hero's level, position and orientation, the money, the party, the plot store,
    /// the backpack and the script variables. Each mismatch is a finding, listed per slot. The
    /// party is the open question (the active-party rule is a guess), so its findings are expected
    /// to stay until the rule is found.
    #[test]
    #[ignore = "needs DAO_SAVES (the real saves); feature saves-session"]
    fn session_load_matches_the_table() {
        let dir = saves_or_skip!();
        let mut findings: Vec<String> = Vec::new();
        for t in SLOTS.iter() {
            let bytes =
                std::fs::read(dir.join(format!("Slot_{}", t.slot)).join("savegame.das")).unwrap();
            let session = match load_into_session(&bytes) {
                Ok(s) => s,
                Err(e) => {
                    findings.push(format!("slot {}: does not load: {e}", t.slot));
                    continue;
                }
            };
            let s = session.summary();
            let r = &session.restore;
            if s.current_area != t.current_area {
                findings.push(format!(
                    "slot {}: area {} != {}",
                    t.slot, s.current_area, t.current_area
                ));
            }
            if s.hero_level != t.hero_level {
                findings.push(format!(
                    "slot {}: hero level {} != {}",
                    t.slot, s.hero_level, t.hero_level
                ));
            }
            if r.hero.position != t.hero_position {
                findings.push(format!(
                    "slot {}: hero position {:?} != {:?}",
                    t.slot, r.hero.position, t.hero_position
                ));
            }
            if r.hero.orientation != t.hero_orientation {
                findings.push(format!(
                    "slot {}: hero orientation {:?} != {:?}",
                    t.slot, r.hero.orientation, t.hero_orientation
                ));
            }
            if s.money != t.money {
                findings.push(format!("slot {}: money {} != {}", t.slot, s.money, t.money));
            }
            if s.plot_count != t.plot_count as usize {
                findings.push(format!(
                    "slot {}: plot records {} != {}",
                    t.slot, s.plot_count, t.plot_count
                ));
            }
            if s.plots_with_bits != t.plots_with_bits as usize {
                findings.push(format!(
                    "slot {}: plots with bits {} != {}",
                    t.slot, s.plots_with_bits, t.plots_with_bits
                ));
            }
            let set_bits: usize = r.plots.iter().map(|(_, bits)| bits.len()).sum();
            if set_bits != t.plot_set_bits as usize {
                findings.push(format!(
                    "slot {}: set plot bits {} != {}",
                    t.slot, set_bits, t.plot_set_bits
                ));
            }
            if r.backpack.len() != t.backpack_stacks as usize {
                findings.push(format!(
                    "slot {}: backpack items {} != stacks {}",
                    t.slot,
                    r.backpack.len(),
                    t.backpack_stacks
                ));
            }
            if s.script_variables != t.script_var_count as usize {
                findings.push(format!(
                    "slot {}: script variables {} != {}",
                    t.slot, s.script_variables, t.script_var_count
                ));
            }
            // The current area's objects: counts, then each placeable's tag, template, state, useable,
            // active flag and health, in the save's order
            if r.placeables.len() != t.current_placeables.len() {
                findings.push(format!(
                    "slot {}: placeables {} != {}",
                    t.slot,
                    r.placeables.len(),
                    t.current_placeables.len()
                ));
            }
            for (i, (got, want)) in r
                .placeables
                .iter()
                .zip(t.current_placeables.iter())
                .enumerate()
            {
                if got.tag != want.tag
                    || got.template != want.template
                    || got.state != want.state
                    || got.useable != want.useable
                    || got.active != want.active
                    || got.health != want.health
                {
                    findings.push(format!(
                        "slot {}: placeable {i} {got:?} != {want:?}",
                        t.slot
                    ));
                }
            }
            if r.creatures.len() != t.current_creatures.len() {
                findings.push(format!(
                    "slot {}: creatures {} != {}",
                    t.slot,
                    r.creatures.len(),
                    t.current_creatures.len()
                ));
            }
            // Party: every active companion must be a member of the table's party (the table lists
            // every pool member, with its level)
            for c in &r.companions {
                if !t.party.iter().any(|p| p.template == c.template) {
                    findings.push(format!(
                        "slot {}: companion {} is not in the party table",
                        t.slot, c.template
                    ));
                }
            }
            // Script variables, by name, against the table's value in this slot
            let index = (t.slot - 1) as usize;
            for (name, values) in GLOBAL_VARS.iter() {
                let want = values[index].as_ref();
                let got = r.variables.iter().find(|(n, _)| n == name).map(|(_, v)| v);
                let same = match (want, got) {
                    (None, None) => true,
                    // The table renders some 32-bit fields unsigned (4294967295 is -1 as the same bits):
                    // compare the bit patterns, as the ruling on dispute 1 asks
                    (Some(VarValue::Int(w)), Some(ScriptValue::Int(g))) => {
                        (*w as u32) == (*g as u32)
                    }
                    (Some(VarValue::Float(w)), Some(ScriptValue::Float(g))) => {
                        (f64::from(*g) - w).abs() < 1e-6
                    }
                    (Some(VarValue::Str(w)), Some(ScriptValue::Str(g))) => *w == g,
                    _ => false,
                };
                if !same {
                    findings.push(format!(
                        "slot {}: variable {name}: {got:?} != {want:?}",
                        t.slot
                    ));
                }
            }
        }
        assert!(
            findings.is_empty(),
            "{} findings:\n{}",
            findings.len(),
            findings.join("\n")
        );
    }
}
