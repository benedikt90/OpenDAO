//! The audio sweep (pass 700): every base-game area, loaded in a test world and run through the port's own audio path
//! (an offline [`AppAudio`], no device: the commands the mixer would be asked for are counted), and what each area's
//! sound data names checked against the install.
//!
//! Per area of the Single Player campaign: the music preset and its main, combat and stinger cues resolve to FEV events and
//! tracks that exist; every `SoundList` entry resolves, an active one starts a voice and an entry whose event spawns at
//! intervals arms its clock; every tag is started as a sound object (`PlaySoundObject`); every material the area's
//! collision lets a walker stand on has a footstep for each footstep column of the creatures placed there; every blow
//! of a placed creature's unarmed row and of the four weapon styles lands on its armour column with a sound; and the
//! ambient animations of each placed creature (the idle ids `0x280..0x284` the engine's idle draws from, and the
//! actions of its `AMBIENT_ANIM_PATTERN` row in `ambient_anim_patterns`) resolve to clips of its animation tree.
//! The weapon-and-armour matrix of `sound_weapon_hits` is checked once, whole.
//!
//! Run: `DAO_PATH=... cargo test --release -p origins-engine audio_sweep -- --ignored --nocapture`.
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use aurora::filetype;
use aurora::gda::Table;
use aurora::gff3::Gff3;
use dragonage::anim_lookup::{tree_states, AnimLookup, HUMANOID_TREE};
use dragonage::area::load_area;
use dragonage::campaign::Campaign;
use dragonage::campaigns::Campaigns;
use dragonage::game_state::SoundRequest;
use dragonage::script::funcs_object::slot;
use dragonage::world::{object_type, World};
use media::mixer::Command;
use nwscript::ObjectId;

use super::*;
use crate::anim_events::{self, Sounds};

/// The kinds counted, the failures of each by name with the areas that hit them.
#[derive(Default)]
struct Tally {
    kinds: BTreeMap<&'static str, (usize, usize)>,
    fails: BTreeMap<(&'static str, String), BTreeSet<String>>,
    /// Table cells the data leaves empty (`****`): no sound is named, so none is missing (the staff's whole row).
    empties: BTreeMap<&'static str, usize>,
}

const EMPTY_CELL: &str = "an empty cell";

impl Tally {
    fn note(&mut self, kind: &'static str, name: String, area: &str, problem: Option<String>) {
        let entry = self.kinds.entry(kind).or_default();
        entry.0 += 1;
        match problem {
            None => entry.1 += 1,
            Some(why) if why == EMPTY_CELL => {
                entry.1 += 1;
                *self.empties.entry(kind).or_default() += 1;
            }
            Some(why) => {
                self.fails
                    .entry((kind, format!("{name}: {why}")))
                    .or_default()
                    .insert(area.to_owned());
            }
        }
    }

    fn failed(&self, kind: &str) -> usize {
        self.kinds.get(kind).map_or(0, |(n, ok)| n - ok)
    }

    /// The names that failed in `kind`, without the reason.
    fn failed_names(&self, kind: &str) -> BTreeSet<String> {
        self.fails
            .keys()
            .filter(|(k, _)| *k == kind)
            .map(|(_, name)| name.split(':').next().unwrap_or("").to_owned())
            .collect()
    }

    fn print(&self) {
        eprintln!("AUDIO SWEEP: kind, checked, ok, failed");
        for (kind, (n, ok)) in &self.kinds {
            eprintln!("  {kind:<28} {n:>6} {ok:>6} {:>6}", n - ok);
        }
        eprintln!(
            "  of those, cells the data leaves empty: {:?}",
            self.empties
        );
        let mut fails: Vec<_> = self.fails.iter().collect();
        fails.sort_by_key(|(key, areas)| (std::cmp::Reverse(areas.len()), (*key).clone()));
        // The ambient animations are many: the first 200 only, the rest are in the kind's count
        let mut shown_animations = 0;
        eprintln!("AUDIO SWEEP failures by areas hit ({}):", fails.len());
        for ((kind, name), areas) in &fails {
            if *kind == "ambient animation" {
                shown_animations += 1;
                if shown_animations > 200 {
                    continue;
                }
            }
            let first: Vec<&str> = areas.iter().take(3).map(String::as_str).collect();
            eprintln!("  [{kind}] {name} ({} areas, e.g. {first:?})", areas.len());
        }
    }
}

fn table(rm: &ResMan, name: &str) -> Option<Table> {
    let data = rm.get(name, filetype::from_extension("gda")?).ok()?;
    Table::from_gda(&data).ok()
}

/// A tree name of an `apr_base` cell ("" for none), without the `.anb`.
fn tree_name(cell: &str) -> String {
    if cell.is_empty() || cell == "****" {
        String::new()
    } else {
        cell.trim_end_matches(".anb").to_ascii_lowercase()
    }
}

/// The anim ids an ambient pattern row plays: the whole part of its `Action<n>` cells (the fraction is the loop count).
fn pattern_ids(patterns: &Table, pattern: i32) -> Vec<i32> {
    let Some(row) = patterns.find_row("ID", &pattern.to_string()) else {
        return Vec::new();
    };
    (0..row.int("ActionTotal").max(0))
        .map(|n| (row.float(format!("Action{n}").as_str()) + 0.001).floor() as i32)
        .filter(|&id| id > 0)
        .collect()
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn every_area_of_the_base_game_sounds_by_its_data() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let (rm, names) = (Arc::new(rm), Arc::new(names));
    let found = Campaigns::discover(&game);
    let registered = found.campaign("Single Player").expect("single player");
    let campaign = Campaign::read(&registered.cif_path, None, "").expect("base campaign CIF");
    let only = std::env::var("SWEEP_ONLY").ok();
    let (mut audio, rx) = AppAudio::offline(rm.clone(), names.clone(), BusGains::default());
    audio.ensure_index();
    let sounds = Sounds::new(&rm);
    let mut tally = Tally::default();
    let source = ObjectId(7);
    let resolves = |audio: &mut AppAudio, request: Option<SoundRequest>| match request {
        None => Some(EMPTY_CELL.to_owned()),
        Some(SoundRequest::Play { sound, .. }) => audio
            .index()
            .resolve(&sound)
            .is_none()
            .then(|| format!("{sound} does not resolve")),
        Some(_) => Some("not a Play request".to_owned()),
    };

    // The weapon and armour matrix, whole: each row label of `sound_weapon_hits` against each column header.
    if let Some(hits) = table(&rm, "sound_weapon_hits") {
        let columns: Vec<String> = hits.headers().iter().skip(2).cloned().collect();
        for r in 0..hits.row_count() {
            let Some(row) = hits.row(r) else { continue };
            let weapon = row.string("Label").to_owned();
            for column in &columns {
                if row.string(column.as_str()).is_empty() || row.string(column.as_str()) == "****" {
                    continue;
                }
                let request = sounds.hit(&weapon, column, source);
                let problem = resolves(&mut audio, request);
                tally.note(
                    "impact (weapon x armour)",
                    format!("{weapon} on {column}"),
                    "(table)",
                    problem,
                );
            }
        }
    }

    let patterns = table(&rm, "ambient_anim_patterns").expect("ambient_anim_patterns");
    let apr = table(&rm, "apr_base").expect("apr_base");
    let mut lookup = AnimLookup::default();
    let mut trees: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    // Every ANB tree of the install, by the states it holds, to say where a state a creature lacks lives
    let anb = filetype::from_extension("anb").expect("anb");
    let mut owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (tree, _) in names.iter().filter(|(_, ty)| *ty == anb) {
        let tree = tree.to_ascii_lowercase();
        for state in tree_states(&rm, &tree).into_keys() {
            owners.entry(state).or_default().push(tree.clone());
        }
    }
    let started = std::time::Instant::now();
    let mut areas = 0;
    let mut play_commands = 0;
    for node in campaign.areas() {
        if only
            .as_ref()
            .is_some_and(|o| !node.area.contains(o.as_str()))
        {
            continue;
        }
        let area = match load_area(&rm, &node.area, &node.environment) {
            Ok(area) => area,
            Err(error) => {
                tally.note(
                    "area load",
                    node.area.clone(),
                    &node.area,
                    Some(error.to_string()),
                );
                continue;
            }
        };
        let name = area.resref.clone();
        areas += 1;
        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.set_perception(false);
        world.load_module(&campaign).expect("module");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let loaded = world.enter_area(&area);
        tally.note(
            "area load",
            name.clone(),
            &name,
            loaded.err().map(|e| format!("{e:#}")),
        );

        // Music: the preset's main, combat and death tracks and its three stingers
        let preset = rm
            .get(&name, filetype::from_extension("are").unwrap())
            .ok()
            .and_then(|data| Gff3::parse(&data).ok())
            .and_then(|gff| gff.top().get_string("MusicPreset").ok().flatten())
            .unwrap_or_default();
        if preset.is_empty() {
            tally.note("music preset", "(none)".into(), &name, None);
        } else {
            let music = audio.music_index.as_ref().expect("music index");
            let main = music.track(&preset).is_some();
            let combat = music.combat_track(&preset).is_some();
            let death = music.death_event(&preset);
            let stingers: Vec<(&str, Option<String>)> = ["from_main", "to_main", "to_death"]
                .into_iter()
                .map(|k| (k, music.stinger_event(&preset, k)))
                .collect();
            tally.note(
                "music main track",
                preset.clone(),
                &name,
                (!main).then(|| "no track".into()),
            );
            tally.note(
                "music combat track",
                preset.clone(),
                &name,
                (!combat).then(|| "no track".into()),
            );
            let bad_death = match death {
                Some(event) => audio
                    .index()
                    .event(&event)
                    .is_none()
                    .then(|| format!("{event} has no sample")),
                None => Some("no death event".into()),
            };
            tally.note("music death cue", preset.clone(), &name, bad_death);
            for (kind, event) in stingers {
                let problem = match event {
                    Some(event) => audio
                        .index()
                        .event(&event)
                        .is_none()
                        .then(|| format!("{event} has no sample")),
                    None => Some("no such stinger".into()),
                };
                tally.note("music stinger", format!("{preset} {kind}"), &name, problem);
            }
        }

        // Ambience and sound objects, through the audio's own area entry
        while rx.try_recv().is_ok() {}
        audio.enter_area(&name);
        let tags: BTreeSet<String> = audio.ambient.iter().map(|e| e.tag.clone()).collect();
        for i in 0..audio.ambient.len() {
            let (sound, active, held, voice, spawn) = {
                let e = &audio.ambient[i];
                (
                    e.sound.clone(),
                    e.active,
                    e.held,
                    e.voice.is_some(),
                    e.spawn.is_some(),
                )
            };
            let range = audio.index().spawn_range(&sound);
            let eligible = active && !held;
            let problem = if audio.index().resolve(&sound).is_none() {
                Some("does not resolve".to_owned())
            } else if held && (voice || spawn) {
                Some("a held trigger entry started before entry".to_owned())
            } else if eligible && !voice && audio.index().multi_event(&sound).is_some() {
                // an event with several waves may pick the silent one (`DefPlay::choose`): no voice by design
                tally.note("ambient silent pick", sound.clone(), &name, None);
                None
            } else if eligible && !voice {
                Some("an active entry started no voice".to_owned())
            } else {
                None
            };
            tally.note("ambient entry", sound.clone(), &name, problem);
            if eligible {
                let rule = (range.is_some() != spawn)
                    .then(|| format!("spawn range {range:?} but clock {spawn}"));
                tally.note("spawn rule", sound.clone(), &name, rule);
            }
        }
        for tag in tags.iter().filter(|t| !t.is_empty()) {
            audio.play_sound_object(tag);
            let silent: Vec<String> = audio
                .ambient
                .iter()
                .filter(|e| e.tag == *tag && e.voice.is_none())
                // an event with several waves may pick the silent one (`DefPlay::choose`)
                .filter(|e| {
                    audio
                        .index
                        .as_ref()
                        .is_some_and(|i| i.multi_event(&e.sound).is_none())
                })
                .map(|e| e.sound.clone())
                .collect();
            tally.note(
                "sound object (by tag)",
                tag.clone(),
                &name,
                (!silent.is_empty()).then(|| format!("no voice for {silent:?}")),
            );
        }
        while let Ok(command) = rx.try_recv() {
            if matches!(command, Command::Play { .. }) {
                play_commands += 1;
            }
        }
        audio.stop_ambient();

        // The creatures placed here: their footstep columns, blow rows, armour columns and ambient animations
        let mut columns: BTreeSet<String> = BTreeSet::new();
        let mut blows: BTreeSet<(String, String, bool)> = BTreeSet::new();
        let ids: Vec<ObjectId> = world
            .area_instances()
            .into_iter()
            .filter(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.object_type & object_type::CREATURE != 0 && id != hero)
            })
            .collect();
        for &id in &ids {
            let appearance = world.appearance_type(id);
            let label = format!("appearance {appearance}");
            match world.creature_sounds(id) {
                Some(s) => {
                    columns.insert(if s.footstep.is_empty() {
                        anim_events::HUMANOID_STEPS.to_owned()
                    } else {
                        s.footstep.clone()
                    });
                    blows.insert((s.unarmed.clone(), s.armor.clone(), s.weapon_sounds_disabled));
                }
                None => tally.note(
                    "creature sound row",
                    label.clone(),
                    &name,
                    Some("no apr_base sound row".into()),
                ),
            }
            let Some(o) = world.object(id) else { continue };
            // Ambient animations: the idle ids and the creature's pattern, in its appearance's trees
            let pattern = o
                .vars
                .get_in(slot::INT, "AMBIENT_ANIM_PATTERN")
                .and_then(|v| v.as_int().ok())
                .unwrap_or(0);
            let mut anims: Vec<i32> = (0x280..0x285).collect();
            anims.extend(pattern_ids(&patterns, pattern));
            let row = apr.find_row("ID", &appearance.to_string());
            let mut tree_names = vec![HUMANOID_TREE.to_owned()];
            if let Some(row) = &row {
                for column in [
                    "AmbientOverride",
                    "ModelTree",
                    "MovementTree",
                    "OverlayTree",
                    "OverrideTree",
                ] {
                    let t = tree_name(row.string(column));
                    if !t.is_empty() {
                        tree_names.push(t);
                    }
                }
            }
            let humanoid = row
                .as_ref()
                .is_none_or(|r| r.int("PlayHumanoidAnimations") != 0);
            // The special poses' trees (`anim_lookup::POSE_TREES`) are the humanoid's fallback in play (pass 746)
            if humanoid {
                tree_names.extend(
                    dragonage::anim_lookup::POSE_TREES
                        .iter()
                        .map(|t| (*t).to_owned()),
                );
            }
            for anim in anims {
                let entry = lookup.entry(&rm, anim);
                let problem = match entry {
                    None => Some(format!("anim {anim} is not in anim_base")),
                    Some(entry) => {
                        let state = entry.state.to_ascii_lowercase();
                        let ani = tree_names
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| *i > 0 || humanoid)
                            .find_map(|(_, tree)| {
                                let states = trees.entry(tree.clone()).or_insert_with(|| {
                                    tree_states(&rm, tree).into_iter().collect()
                                });
                                dragonage::anim_lookup::state_ani(
                                    |s| states.get(s).cloned(),
                                    &state,
                                )
                            });
                        match ani {
                            None => Some(format!(
                                "state {state} is in no tree of {tree_names:?}; the install has it in {:?}",
                                owners.get(&state).map(|o| o
                                    .iter()
                                    .filter(|t| !t.starts_with("c_"))
                                    .take(6)
                                    .collect::<Vec<_>>())
                            )),
                            Some(ani) => viewer::assets::load_anim(&rm, &ani)
                                .is_err()
                                .then(|| format!("clip {ani} does not load")),
                        }
                    }
                };
                tally.note(
                    "ambient animation",
                    format!("{label} anim {anim}"),
                    &name,
                    problem,
                );
            }
        }

        // Footsteps: each walkable material against each column; blows: each style against each armour column
        let materials = world
            .area_collision()
            .map(|c| c.floor_materials())
            .unwrap_or_default();
        for column in &columns {
            for &material in &materials {
                let request = sounds.footstep(source, column, material);
                let problem = resolves(&mut audio, request);
                tally.note(
                    "footstep (column x material)",
                    format!("{column} on material {material}"),
                    &name,
                    problem,
                );
            }
        }
        for (unarmed, armor, disabled) in &blows {
            for weapon in ["Sword", "Dagger", "Arrow", "Staff", "BareHands"] {
                let row = anim_events::blow_row(weapon, unarmed, *disabled);
                let request = sounds.hit(row, armor, source);
                let problem = resolves(&mut audio, request);
                tally.note(
                    "impact (creature)",
                    format!("{row} on {armor}"),
                    &name,
                    problem,
                );
            }
        }
        eprintln!(
            "AUDIO SWEEP {name} ({:.0}s)",
            started.elapsed().as_secs_f64()
        );
    }
    eprintln!("{areas} areas, {play_commands} Play commands the mixer was asked for");
    tally.print();
    assert!(areas > 0);
    assert_eq!(
        tally.failed("area load"),
        0,
        "{:?}",
        tally.failed_names("area load")
    );
    if only.is_some() {
        return;
    }
    assert_eq!(areas, 238, "base Origins area count");
    // The ratchet (pass 700): what the install's data makes whole stays whole.
    for kind in [
        "ambient entry",
        "spawn rule",
        "sound object (by tag)",
        "footstep (column x material)",
        "impact (creature)",
    ] {
        assert_eq!(
            tally.failed(kind),
            0,
            "{kind}: {:?}",
            tally.failed_names(kind)
        );
    }
    // The Axe hit on Stone_Golem uses the weapon fallback. An absent music cue is authored data
    // and the music manager keeps the active theme when the requested theme is absent.
    let holes = |kind: &str| tally.failed_names(kind).len();
    assert_eq!(tally.failed("impact (weapon x armour)"), 0);
    assert_eq!(
        tally.failed_names("music main track"),
        BTreeSet::from(["music\\pre_camp".to_owned()])
    );
    assert_eq!(
        (
            holes("music combat track"),
            holes("music death cue"),
            holes("music stinger")
        ),
        (5, 5, 15)
    );
    // Every ambient animation the creatures' trees lack is a state of another creature's tree (the sweep prints them);
    // the nearest base state stands in for a twitch variant (pass 737: 3,177 before, 331 after) and the pose trees
    // cover the guard, library, cheer and conjure states (pass 746: 331 to 171 of 42,920); what is left is data holes
    // (anim ids 151, 1002 and 1029 are not in `anim_base`, `dgshrug_v2` and `kd_loop` are in no tree) and human poses
    // asked of rats, ogres and golems, whose own trees lack them
    assert!(
        tally.failed("ambient animation") < 200,
        "{}",
        tally.failed("ambient animation")
    );
}

#[test]
#[ignore = "needs DAO_PATH with the registered Origins add-ins"]
fn every_registered_origins_extension_area_loads_in_its_campaign_mount() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let found = Campaigns::discover(&game);
    let campaign = found.campaign("Single Player").expect("single player");
    let base = Campaign::read(&campaign.cif_path, None, "").expect("base campaign CIF");
    let base_areas: BTreeSet<_> = base
        .areas()
        .iter()
        .map(|node| node.area.to_ascii_lowercase())
        .collect();
    let (rm, _) = found
        .mount(&game, campaign)
        .expect("registered campaign mount");
    let are = filetype::from_extension("are").unwrap();
    let arl = filetype::from_extension("arl").unwrap();
    let mut checked = 0;
    let mut failures = Vec::new();
    for extension in &found.addins {
        if !extension.extends_uid.eq_ignore_ascii_case(&campaign.uid) {
            continue;
        }
        for node in extension.areas() {
            if base_areas.contains(&node.area.to_ascii_lowercase()) {
                continue;
            }
            checked += 1;
            let label = format!("{} {}", extension.uid, node.area);
            if let Err(error) = load_area(&rm, &node.area, &node.environment) {
                failures.push(format!("{label}: {error}"));
                for (name, ty) in [(&node.area, are), (&node.environment, arl)] {
                    if let Err(error) = rm.get(name, ty) {
                        failures.push(format!("{label}: {error}"));
                    }
                }
            } else {
                eprintln!("{label} ({}) loaded", node.environment);
            }
        }
    }
    eprintln!("{checked} registered extension area nodes checked");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
