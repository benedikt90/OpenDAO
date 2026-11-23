//! The poultice sources census (pass 706): where the party can get a health or mana poultice (and the herbs that
//! craft one) on the playthrough route, per chapter. Install-backed and ignored, like the other `*_real` tests.
//!
//! Four sources, each read through the engine's own paths:
//! - **stores**: every `.utm` of the install, its stock lines (stack, `Infinite`) and mark-up. The port makes a store
//!   afresh from its blueprint each time it is opened (`World::open_store`), so a line the blueprint holds is always
//!   there; the original's restock is the merchant script's (`merchant_core`), not read here.
//! - **placed containers**: each container placeable of a route area is stocked and used by the hero (the same USE the
//!   world sweep gives it, so the treasure script runs), and what it holds is listed. A locked one is stocked, not used
//!   (its script treasure is behind the lock). One sample at the default seed: a treasure roll is random.
//! - **creatures**: each hostile creature of a route area is killed by the hero (DYING reaches `sys_treasure`) and its
//!   body bag listed. Also one sample.
//! - **static**: every script, blueprint and treasure table of the install that names a poultice or a herb (a byte
//!   search for the resref), which finds plot rewards and the treasure tables that can drop one.
//! - **recipes**: the `crafting_recipes` rows that make a poultice, with the ingredients' sources.
//!
//! Run: `DAO_PATH=... cargo test --release -p dragonage --lib poultice_sources -- --ignored --nocapture`, the lines
//! start with `POULT`. `POULT_ONLY=lot` runs only the areas whose resref starts with it; `POULT_STATIC_ONLY=1` skips the
//! area loop.
#![cfg(test)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use aurora::filetype;
use aurora::resman::ResMan;
use nwscript::ObjectId;

use crate::area::load_area;
use crate::campaigns::Campaigns;
use crate::events::{Event, EventType};
use crate::placeable::{Placeable, LOCKED_STATE};
use crate::store::read_store;
use crate::world::{object_type, World};

/// The route's chapters in play order, each with the resref prefixes of its areas, stores and scripts.
const CHAPTERS: [(&str, &[&str]); 10] = [
    ("Ostagar", &["pre"]),
    ("Lothering", &["lot"]),
    ("Camp", &["cam", "camp"]),
    ("Redcliffe", &["arl"]),
    ("Circle and Fade", &["cir"]),
    ("Orzammar", &["orz"]),
    ("Brecilian forest", &["ntb"]),
    ("Urn", &["urn"]),
    ("Denerim", &["den"]),
    ("Random encounters", &["ran"]),
];

/// The chapter a resource or area name belongs to ("Other" for a prefix the route does not use).
fn chapter_of(name: &str) -> &'static str {
    let name = name.trim_start_matches("zz_").trim_start_matches("store_");
    CHAPTERS
        .iter()
        .find(|(_, prefixes)| prefixes.iter().any(|p| name.starts_with(p)))
        .map_or("Other", |(chapter, _)| chapter)
}

/// A health or mana poultice (the `gen_im_qck_health_*` and `gen_im_qck_mana_*` blueprints, tiers 1 to 4).
fn is_poultice(resref: &str) -> bool {
    resref.starts_with("gen_im_qck_health_") || resref.starts_with("gen_im_qck_mana_")
}

/// The herbs and flasks the poultice recipes name, from the recipe table.
fn poultice_herbs(world: &World) -> Vec<String> {
    let mut herbs: Vec<String> = world
        .rules
        .tables()
        .recipes
        .iter()
        .filter(|r| is_poultice(&r.item_created))
        .flat_map(|r| r.ingredients.iter().map(|(i, _)| i.clone()))
        .collect();
    herbs.sort();
    herbs.dedup();
    herbs
}

/// The poultices and herbs among `items` as "resref xN".
fn wanted(world: &World, items: &[ObjectId], herbs: &[String]) -> Vec<String> {
    let mut found: BTreeMap<String, i32> = BTreeMap::new();
    for &item in items {
        let Some(resref) = world.object(item).map(|o| o.resref.clone()) else {
            continue;
        };
        if is_poultice(&resref) || herbs.contains(&resref) {
            *found.entry(resref).or_default() += world.item_stack_of(item).unwrap_or(1);
        }
    }
    found
        .into_iter()
        .map(|(r, n)| format!("{r} x{n}"))
        .collect()
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

/// Stores: every `.utm`, the poultice and herb lines of its stock.
fn stores(rm: &ResMan, names: &[(String, u16)], herbs: &[String]) {
    let utm = filetype::from_extension("utm").unwrap();
    for (name, _) in names.iter().filter(|(_, t)| *t == utm) {
        let Ok(bytes) = rm.get(name, utm) else {
            continue;
        };
        let Ok(gff) = aurora::gff3::Gff3::parse_expecting(&bytes, u32::from_be_bytes(*b"UTM "))
        else {
            continue;
        };
        let def = read_store(&gff.top());
        let lines: Vec<String> = def
            .stock
            .iter()
            .filter(|l| is_poultice(&l.resref) || herbs.contains(&l.resref))
            .map(|l| {
                format!(
                    "{} x{}{}",
                    l.resref,
                    l.stack,
                    if l.infinite { " infinite" } else { "" }
                )
            })
            .collect();
        eprintln!(
            "POULT store | {} | {name} | markup {} | stock {} lines | {}",
            chapter_of(name),
            def.mark_up,
            def.stock.len(),
            if lines.is_empty() {
                "no poultice or herb".to_string()
            } else {
                lines.join(", ")
            }
        );
    }
}

/// Static: every script, blueprint and treasure table that names a poultice or a herb.
fn statics(
    rm: &ResMan,
    names: &[(String, u16)],
    herbs: &[String],
) -> BTreeMap<(String, String), usize> {
    let kinds: Vec<(&str, u16)> = ["ncs", "utp", "utc", "uti", "are", "gda"]
        .iter()
        .filter_map(|e| filetype::from_extension(e).map(|t| (*e, t)))
        .collect();
    let mut needles: Vec<String> = vec!["gen_im_qck_health_".into(), "gen_im_qck_mana_".into()];
    needles.extend(herbs.iter().cloned());
    let mut hits = BTreeMap::new();
    for (name, ty) in names {
        let Some((kind, _)) = kinds.iter().find(|(_, t)| t == ty) else {
            continue;
        };
        // The treasure tables only; the other tables name no loot.
        if *kind == "gda" && !name.starts_with("ts_") {
            continue;
        }
        // The poultices are items of the install themselves.
        if *kind == "uti" && (is_poultice(name) || herbs.contains(name)) {
            continue;
        }
        let Ok(bytes) = rm.get(name, *ty) else {
            continue;
        };
        for needle in &needles {
            let n = count(&bytes, needle.as_bytes());
            if n > 0 {
                *hits
                    .entry((format!("{kind} {name}"), needle.clone()))
                    .or_default() += n;
            }
        }
    }
    hits
}

/// One area: its containers and its hostile creatures, run through the engine.
fn area_sources(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    campaign: &crate::campaign::Campaign,
    area: &crate::area::Area,
    herbs: &[String],
) {
    let mut world = World::new(rm.clone());
    world.set_resource_names(names);
    world.set_perception(false);
    world.load_module(campaign).expect("module");
    let hero = world.create_fake_pc();
    world.enter_module(hero);
    if world.enter_area(area).is_err() {
        eprintln!("POULT area | {} | enter_area failed", area.resref);
        return;
    }
    world.take_requests();
    world.object_mut(hero).expect("hero").position = [-9000.0, -9000.0, -9000.0];
    world.tick(0.05);
    let chapter = chapter_of(&area.resref);
    let in_area: Vec<ObjectId> = world
        .objects_in_order()
        .into_iter()
        .filter(|&id| {
            world
                .object(id)
                .is_some_and(|o| o.area.is_some() && o.area == world.current_area)
        })
        .collect();
    let (mut containers, mut loaded) = (0, 0);
    for &id in &in_area {
        let Some((resref, tag, ty, state, at)) = world.object(id).map(|o| {
            (
                o.resref.clone(),
                o.tag.clone(),
                o.object_type,
                o.overrides.placeable_state,
                o.position,
            )
        }) else {
            continue;
        };
        if ty & object_type::PLACEABLE == 0 {
            continue;
        }
        let has_list = world
            .blueprint(&resref, "utp", b"UTP ")
            .and_then(|gff| Placeable::from_gff3(&gff.top(), None).ok())
            .is_some_and(|p| !p.item_list.is_empty());
        let locked = state == Some(LOCKED_STATE);
        world.stock_on_first_use(id);
        if !locked {
            world.begin_placeable_use(id);
            world.dispatch(Event::new(EventType::USE, hero, id));
        }
        let held: Vec<ObjectId> = world
            .inventory_of(id)
            .map(|i| i.all().collect())
            .unwrap_or_default();
        if has_list || !held.is_empty() {
            containers += 1;
        }
        let found = wanted(&world, &held, herbs);
        if !found.is_empty() {
            loaded += 1;
            eprintln!(
                "POULT container | {chapter} | {} | {tag} ({resref}) at {:.0},{:.0}{} | {}",
                area.resref,
                at[0],
                at[1],
                if locked { " LOCKED" } else { "" },
                found.join(", ")
            );
        }
    }
    world.tick(0.05);
    let mut killed = 0;
    for &id in &in_area {
        let creature = world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0);
        if !creature || id == hero || world.is_dead(id) || !world.is_hostile_to(hero, id) {
            continue;
        }
        let tag = world.object(id).map(|o| o.tag.clone()).unwrap_or_default();
        if !world.kill_creature(id, hero) {
            continue;
        }
        killed += 1;
        world.tick(0.1);
        world.tick(0.1);
        let held: Vec<ObjectId> = world
            .body_bag_of(id)
            .and_then(|bag| world.inventory_of(bag))
            .map(|i| i.all().collect())
            .unwrap_or_default();
        let found = wanted(&world, &held, herbs);
        if !found.is_empty() {
            eprintln!(
                "POULT creature | {chapter} | {} | {tag} | {}",
                area.resref,
                found.join(", ")
            );
        }
    }
    eprintln!(
        "POULT area | {chapter} | {} | {containers} containers ({loaded} with poultice or herb), {killed} hostiles killed",
        area.resref
    );
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn the_poultice_sources_of_the_route_by_chapter() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let probe = {
        let mut w = World::new(rm.clone());
        w.set_resource_names(&names);
        w
    };
    let herbs = poultice_herbs(&probe);
    eprintln!("POULT herbs the poultice recipes name: {herbs:?}");
    for r in probe
        .rules
        .tables()
        .recipes
        .iter()
        .filter(|r| is_poultice(&r.item_created))
    {
        eprintln!(
            "POULT recipe | {} | skill {} | {} <- {:?}",
            r.label, r.skill, r.item_created, r.ingredients
        );
    }
    // What each costs (the blueprint's `Cost`; a store charges `Cost * MarkUp / 100`).
    let mut priced: Vec<String> = names
        .iter()
        .filter(|(n, t)| *t == filetype::from_extension("uti").unwrap() && is_poultice(n))
        .map(|(n, _)| n.clone())
        .collect();
    priced.extend(herbs.iter().cloned());
    for resref in &priced {
        let cost = probe
            .blueprint(resref, "uti", b"UTI ")
            .and_then(|gff| gff.top().get_sint("Cost").ok().flatten());
        eprintln!("POULT cost | {resref} | {cost:?} copper");
    }
    stores(&rm, &names, &herbs);
    let hits = statics(&rm, &names, &herbs);
    for ((what, needle), n) in &hits {
        let name = what.split_once(' ').map_or(what.as_str(), |(_, n)| n);
        eprintln!(
            "POULT static | {} | {what} | {needle} x{n}",
            chapter_of(name)
        );
    }
    // The shop at the start of the route sells a poultice: Bodahn's, in Lothering.
    let lothering = rm.get(
        "store_lot100cr_dwarfmerch",
        filetype::from_extension("utm").unwrap(),
    );
    assert!(lothering.is_ok());
    if std::env::var("POULT_STATIC_ONLY").is_ok() {
        return;
    }
    let found = Campaigns::discover(&game);
    let campaign = found.campaign("Single Player").expect("single player");
    let only = std::env::var("POULT_ONLY").ok();
    for node in campaign.areas() {
        if chapter_of(&node.area) == "Other"
            || only
                .as_ref()
                .is_some_and(|o| !node.area.starts_with(o.as_str()))
        {
            continue;
        }
        let Ok(area) = load_area(&rm, &node.area, &node.environment) else {
            continue;
        };
        area_sources(&rm, &names, campaign, &area, &herbs);
    }
}
