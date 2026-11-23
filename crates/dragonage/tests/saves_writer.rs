//! The save writer against the real saves: a real `savegame.das` and `savegame.das.met` read into a tree and
//! written back must give the same bytes. Every difference is a writer bug (pass 375: the game finds a
//! field by a bisection over a template's field table sorted by label, reads a string's count with its
//! NUL, and expects the layout its own files have).
//!
//! The 4 bytes after each 3-vector in its 16-byte slot hold stale memory in the real files (a different
//! value in each save), so the comparison skips them.
//!
//! The tests read `$DAO_SAVES` (the `Saves` folder) or the cache default, and skip with a message when it
//! is absent. They are ignored by default: `cargo test -p dragonage --test saves_writer -- --ignored`.

use std::path::PathBuf;

use dragonage::das;

fn saves_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("DAO_SAVES") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME")?)
            .join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves"),
    };
    dir.is_dir().then_some(dir)
}

/// The first byte at which two files differ outside `padding`, with the lengths.
fn first_difference(original: &[u8], written: &[u8], padding: &[usize]) -> String {
    let skip: std::collections::HashSet<usize> = padding.iter().copied().collect();
    let at = original
        .iter()
        .zip(written)
        .enumerate()
        .position(|(i, (a, b))| a != b && !skip.contains(&i));
    let data_offset = u32::from_le_bytes(original[24..28].try_into().unwrap()) as usize;
    match at {
        Some(at) => format!(
            "original {} bytes, written {}; first difference at {at} ({} data offset {data_offset}): original {:02x?} written {:02x?}",
            original.len(),
            written.len(),
            if at < data_offset { "before" } else { "after" },
            &original[at.saturating_sub(4)..(at + 12).min(original.len())],
            &written[at.saturating_sub(4)..(at + 12).min(written.len())],
        ),
        None if original.len() == written.len() => String::new(),
        None => format!(
            "original {} bytes, written {}; one is a prefix of the other",
            original.len(),
            written.len()
        ),
    }
}

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn a_real_save_written_back_is_byte_identical() {
    let Some(dir) = saves_dir() else {
        eprintln!("skipping: no sample saves (set DAO_SAVES to the Saves folder)");
        return;
    };
    let mut failures = Vec::new();
    for slot in 1..=21 {
        let path = dir.join(format!("Slot_{slot}/savegame.das"));
        let Ok(original) = std::fs::read(&path) else {
            continue;
        };
        let root = das::parse(&original).expect("parses");
        match das::write_padded(&root) {
            Ok((written, padding)) => {
                // P375_OUT=<dir>: keep what was written, to look at it (Slot_<n>.das)
                if let Some(out) = std::env::var_os("P375_OUT") {
                    let _ = std::fs::write(
                        PathBuf::from(out).join(format!("Slot_{slot}.das")),
                        &written,
                    );
                }
                let diff = first_difference(&original, &written, &padding);
                if !diff.is_empty() {
                    failures.push(format!("slot {slot}: {diff}"));
                }
            }
            Err(e) => failures.push(format!("slot {slot}: write failed: {e}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The header, the template table and the field table of a written save are the game's, byte for byte, and the
/// bytes that differ in the data are only the stale padding after 3-vectors (pass 652). `gaps/saves.md` section 22
/// measured 1104 templates against the game's 78 before the writer took the file's schema (pass 375); now the
/// counts and the data offset agree in every slot, and Slot_2 has 8,907 padding groups of 4 bytes (8,902 of them differ: the game's stale memory is 0xFFFFFFFF in five).
#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn a_written_save_has_the_games_tables_and_differs_only_in_padding() {
    let Some(dir) = saves_dir() else {
        eprintln!("skipping: no sample saves (set DAO_SAVES to the Saves folder)");
        return;
    };
    let mut checked = 0;
    for slot in 1..=21 {
        let Ok(original) = std::fs::read(dir.join(format!("Slot_{slot}/savegame.das"))) else {
            continue;
        };
        let (written, padding) = das::write_padded(&das::parse(&original).unwrap()).unwrap();
        let word = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let (structs, data_offset) = (word(&original, 20), word(&original, 24) as usize);
        assert_eq!(structs, word(&written, 20), "slot {slot}: template count");
        assert_eq!(
            data_offset,
            word(&written, 24) as usize,
            "slot {slot}: data offset"
        );
        assert_eq!(
            original[..data_offset],
            written[..data_offset],
            "slot {slot}: header, templates and fields"
        );
        let skip: std::collections::HashSet<usize> = padding.iter().copied().collect();
        let stray = (data_offset..original.len())
            .filter(|i| original[*i] != written[*i] && !skip.contains(i))
            .count();
        assert_eq!(stray, 0, "slot {slot}: bytes differing outside the padding");
        if slot == 2 {
            assert_eq!(structs, 78, "Slot_2 has 78 templates");
            let groups = padding.len() / 4;
            assert_eq!(groups, 8907, "Slot_2: the padding groups");
        }
        checked += 1;
    }
    assert!(checked > 0, "no saves were read");
}

#[test]
#[ignore = "reads the real saves; set DAO_SAVES"]
fn a_real_met_written_back_is_byte_identical() {
    let Some(dir) = saves_dir() else {
        eprintln!("skipping: no sample saves (set DAO_SAVES to the Saves folder)");
        return;
    };
    let mut failures = Vec::new();
    for slot in 1..=21 {
        let path = dir.join(format!("Slot_{slot}/savegame.das.met"));
        let Ok(original) = std::fs::read(&path) else {
            continue;
        };
        let root = das::parse_met(&original).expect("parses");
        match das::write_met(&root) {
            Ok(written) if written == original => {}
            Ok(written) => failures.push(format!(
                "slot {slot}: {}",
                first_difference(&original, &written, &[])
            )),
            Err(e) => failures.push(format!("slot {slot}: write failed: {e}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
