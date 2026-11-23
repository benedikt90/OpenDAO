//! The hero's saved head, in each of the 21 real saves: the creature record holds a `MORP` head
//! morph (label `SAVEGAME_HEAD_MORPH`) that parses and names the parts of the head, hair included.
//! Ignored by default: it reads `$DAO_SAVES` (the `Saves` folder) or the cache default, and skips
//! with a message when that folder is not there.
//!
//! `cargo test --release -p dragonage --test save_head -- --ignored --nocapture`

use std::path::PathBuf;

use dragonage::{das, morph, save_session};

fn saves_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("DAO_SAVES") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME")?)
            .join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves"),
    };
    dir.is_dir().then_some(dir)
}

#[test]
#[ignore = "needs the sample saves (DAO_SAVES or the cache folder)"]
fn every_save_holds_a_head_morph_with_a_hair_part() {
    let Some(dir) = saves_dir() else {
        eprintln!("skipping: no sample saves (set DAO_SAVES to the Saves folder)");
        return;
    };
    for slot in 1..=21 {
        let path = dir.join(format!("Slot_{slot}")).join("savegame.das");
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let root = das::parse(&bytes).expect("a save parses");
        let restore = save_session::restore_from_tree(&root).expect("a save restores");
        let morph_bytes = &restore.hero.head_morph;
        assert!(
            morph_bytes.starts_with(b"GFF V4.0PC  MORP"),
            "slot {slot}: the hero's head morph is not a MORP ({} bytes)",
            morph_bytes.len()
        );
        // The worn set: each item has a slot and a template (the hero's armour, weapons and amulet)
        assert!(
            !restore.hero.equipped.is_empty(),
            "slot {slot}: no worn items"
        );
        eprintln!("slot {slot}: worn {:?}", restore.hero.equipped);
        let head = morph::HeadMorph::parse(morph_bytes)
            .unwrap_or_else(|e| panic!("slot {slot}: the head morph does not parse: {e}"));
        eprintln!(
            "slot {slot}: parts {:?}, tints {:?}",
            head.parts, head.tint_files
        );
        for node in head.nodes.iter().filter(|n| n.vertices.is_empty()) {
            let t = node.translation;
            if t.iter().any(|v| v.abs() > 1e-4) {
                eprintln!("slot {slot}: bone {} moves {:?}", node.name, t);
            }
        }
        for node in head.styled_nodes() {
            eprintln!(
                "slot {slot}: node {} textures {:?} colours {:?}",
                node.name,
                node.textures,
                node.parameter("mml_vTintMaskColours").map(|c| c.len())
            );
        }
        assert!(
            head.parts.get(2).is_some_and(|hair| !hair.is_empty()),
            "slot {slot}: no hair part in {:?}",
            head.parts
        );
    }
}
