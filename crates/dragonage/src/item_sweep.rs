//! The item sweep (pass 686): every item template of the base game (`designeritems.erf` of the core package; the DLC and
//! promo packages are other files), put through the engine's own paths on a party member in a test world, with the
//! result recorded per item kind and per item property. Install-backed and ignored, like the other `*_real` tests.
//!
//! What each item goes through:
//! - **requirements**: `screens_backend::inventory::can_use` (what the movie's red requirement lines and its equip gate
//!   read) for a wearer with every attribute at 99 and for one with every attribute at 0. The strong wearer must be
//!   allowed; the weak one must be refused exactly when the base item names an attribute requirement.
//! - **equip and unequip**: `World::equip_carried_item` into the first slot the base item fits (the path the inventory
//!   screen's equip command takes), then `unequip_item_of`.
//! - **properties**: each `PropertiesList` entry's `itemprps` row. A modify-property row (`Effect` 1012) must move the
//!   wearer's modifier of its property by `Float0 * power` while the item is worn, and give it back when it is taken
//!   off. Rows of other effect types are counted by id (the port applies them elsewhere, or not at all).
//! - **weapons**: a main-hand weapon swings at a hurlock (melee at arm's length, ranged from its `Range`) and the
//!   target's health must drop (a swing may miss, so the swing is repeated for twenty seconds).
//! - **usable items**: an item with an `AbilityID` is used on the wearer (a hostile-target ability at a foe) and must
//!   run with no VM error.
//!
//! Run: `DAO_PATH=... cargo test -p dragonage --release --lib item_sweep -- --ignored --nocapture`.
//! `ITEM_SWEEP_ONLY=a,b,c*` runs only those blueprints (a trailing `*` is a prefix).

use std::collections::BTreeMap;

use aurora::erf::Archive;
use aurora::gff3::Gff3;
use nwscript::ObjectId;

use crate::actions::{new_command, Body, CommandType};
use crate::ai_sweep::{game_dir, place, world};
use crate::rules::items::{slot, BaseItemDef, ALL_ATTRIBUTES};
use crate::rules::tables::{ATTRIBUTES, HEALTH};
use crate::screens_backend::inventory::{can_use, requirements};
use crate::world::{object_type, World};

/// One template of `designeritems.erf`.
struct Template {
    resref: String,
    base_item: i32,
    /// `AbilityID` (200000 and 0 are none).
    ability: i32,
}

fn templates() -> Vec<Template> {
    let path = game_dir().join("packages/core/data/designeritems.erf");
    let archive = Archive::open_path(&path).expect("designeritems.erf");
    let uti = aurora::filetype::from_extension("uti").expect("uti");
    let mut found = Vec::new();
    for entry in archive.resources().iter().filter(|e| e.type_id == uti) {
        let bytes = archive.read(entry.index).expect("read a template");
        let Ok(gff) = Gff3::parse_expecting(&bytes, u32::from_be_bytes(*b"UTI ")) else {
            continue;
        };
        let top = gff.top();
        found.push(Template {
            resref: entry.name.to_lowercase(),
            base_item: top.get_sint("BaseItem").ok().flatten().unwrap_or(0) as i32,
            ability: top.get_sint("AbilityID").ok().flatten().unwrap_or(0) as i32,
        });
    }
    found.sort_by(|a, b| a.resref.cmp(&b.resref));
    found
}

/// The kind of an item by its base item: the rows of the report.
fn kind_of(def: Option<&BaseItemDef>, ability: i32) -> &'static str {
    let Some(def) = def else {
        return "no base item";
    };
    let wears = |s: u32| def.fits(s);
    match def.item_type {
        2 => "melee weapon",
        5 => "staff",
        6 => "ranged weapon",
        7 => "ammunition",
        3 => "shield",
        4 if wears(slot::CHEST) => "chest armour",
        4 if wears(slot::HEAD) => "helmet",
        4 if wears(slot::GLOVES) => "gloves",
        4 if wears(slot::BOOTS) => "boots",
        _ if wears(slot::RING1) => "ring",
        _ if wears(slot::NECK) => "amulet",
        _ if wears(slot::BELT) => "belt",
        _ if wears(slot::CLOAK) => "cloak",
        _ if def.equippable_slots != 0 => "other worn",
        _ if ability > 0 && ability != 200_000 => "usable",
        _ => "other",
    }
}

/// What the sweep saw of one item.
#[derive(Default, Debug)]
struct Seen {
    kind: &'static str,
    /// Failures, by name.
    failures: Vec<String>,
    /// `itemprps` ids of the properties the item has, and which of them applied (modify-property rows moved the
    /// modifier) or are of another effect type.
    modifiers_ok: Vec<i32>,
    other_effects: Vec<(i32, i32)>,
}

/// The classes (bit n = class n, 1 warrior, 2 mage, 3 rogue) a class restriction row lets use the item
/// (`ip_restrict_*`: `itemprps` 6010 "Required: Mage", 6011 warrior, 6012 rogue, 6015 warrior or rogue, 6016 mage or rogue).
fn class_restriction(id: i32) -> Option<u32> {
    match id {
        6010 => Some(1 << 2),
        6011 => Some(1 << 1),
        6012 => Some(1 << 3),
        6015 => Some(1 << 1 | 1 << 3),
        6016 => Some(1 << 2 | 1 << 3),
        _ => None,
    }
}

/// The restriction rows that name a companion, a race, a specialisation or a skill: not decided by the class alone.
const NAMED_RESTRICTIONS: [i32; 20] = [
    6001, 6007, 6020, 6026, 6027, 6028, 6029, 6030, 6031, 6051, 6052, 6063, 6064, 10005, 10012,
    10013, 10014, 10015, 10018, 6060,
];

const WEAK: f32 = 0.0;
const STRONG: f32 = 99.0;

fn set_attributes(w: &mut World, who: ObjectId, value: f32) {
    for a in ATTRIBUTES {
        w.rules.set_base(who, a, value);
    }
}

/// The part of the modifier of `prop` the worn item's `itemstats` give (not its properties).
fn stat_part(w: &World, item: ObjectId, prop: i32) -> f32 {
    let t = w.rules.tables();
    let Some(record) = w.rules.items.get(&item) else {
        return 0.0;
    };
    t.item_stat_properties
        .iter()
        .filter(|&(_, &p)| p == prop)
        .map(|(&stat, _)| t.item_stat_value(record.base_item, record.material, stat))
        .sum()
}

/// Wear `item` in its first slot, check the properties, take it off, check they are gone.
fn wear_and_check(w: &mut World, who: ObjectId, item: ObjectId, seen: &mut Seen, resref: &str) {
    let Some(slot) = w.first_fitting_slot(item) else {
        seen.failures.push(format!("{resref}: no slot fits"));
        return;
    };
    // A companion arrives wearing gear: what sits in the slot comes off first, or its properties would be in the delta.
    if let Some(old) = w
        .inventory_of(who)
        .and_then(|i| i.equipped.get(&slot).copied())
    {
        w.unequip_item_of(who, old);
    }
    let props = w.rules.items[&item].properties.clone();
    let probes: Vec<i32> = {
        let mut p: Vec<i32> = props
            .iter()
            .filter(|p| p.property_modifier().is_some())
            .map(|p| p.int0)
            .collect();
        p.sort_unstable();
        p.dedup();
        p
    };
    let before: Vec<f32> = probes.iter().map(|&p| w.rules.modifier(who, p)).collect();
    if !w.equip_carried_item(who, item, slot) {
        seen.failures
            .push(format!("{resref}: equip refused in slot {slot}"));
        return;
    }
    if w.equipped_slot(who, item) != Some(slot) {
        seen.failures
            .push(format!("{resref}: not in slot {slot} after equip"));
    }
    for (&p, &b) in probes.iter().zip(&before) {
        // A Simple property (Threat_Decrease_Rate, 40) has no modifier to add to: its vtable (0xb21070) holds the empty function
        // 0x455850 at the two slots where the Attribute vtable (0xb1fa80) has the modifier writers 0x795a30 and 0x795a40, and
        // its total (0x79c6d0) reads only the link bonus and the stored value at +0x4c. So a worn item moves nothing on it.
        let simple = w
            .rules
            .tables()
            .property(p)
            .is_some_and(|def| def.kind == crate::rules::tables::PropertyKind::Simple);
        let expected: f32 = if simple {
            0.0
        } else {
            props
                .iter()
                .filter_map(|x| x.property_modifier())
                .filter(|&(q, _)| q == p)
                .map(|(_, a)| a)
                .sum::<f32>()
                + stat_part(w, item, p)
        };
        let got = w.rules.modifier(who, p) - b;
        if (got - expected).abs() > 1e-3 {
            seen.failures.push(format!(
                "{resref}: property {p} moved the modifier by {got}, expected {expected}"
            ));
        }
    }
    for x in &props {
        if x.property_modifier().is_some() {
            seen.modifiers_ok.push(x.property_id);
        } else {
            seen.other_effects.push((x.property_id, x.effect));
        }
    }
    if !w.unequip_item_of(who, item) {
        seen.failures.push(format!("{resref}: unequip refused"));
        return;
    }
    for (&p, &b) in probes.iter().zip(&before) {
        let now = w.rules.modifier(who, p);
        if (now - b).abs() > 1e-3 {
            seen.failures.push(format!(
                "{resref}: property {p} stays {} after unequip (was {b})",
                now
            ));
        }
    }
}

fn selected(only: &str, resref: &str) -> bool {
    only.is_empty()
        || only.split(',').any(|o| match o.strip_suffix('*') {
            Some(prefix) => resref.starts_with(prefix),
            None => o == resref,
        })
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn every_base_item_goes_through_the_engines_paths() {
    let list = templates();
    assert!(list.len() > 900, "only {} templates", list.len());
    let only = std::env::var("ITEM_SWEEP_ONLY").unwrap_or_default();
    let mut w = world();
    // One wearer of each class (creature property 27: 1 warrior, 2 mage, 3 rogue), all in the party: the restriction
    // scripts ask `GetFollowerState` and only restrict a follower.
    let wearers: Vec<(i32, ObjectId)> = [
        (1, "gen00fl_alistair"),
        (2, "gen00fl_morrigan"),
        (3, "gen00fl_leliana"),
    ]
    .into_iter()
    .map(|(class, blueprint)| {
        let id = w
            .spawn(object_type::CREATURE, blueprint, "", place(0.0))
            .expect("a wearer");
        w.join_party(id);
        (class, id)
    })
    .collect();
    let mut per_kind: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut per_property: BTreeMap<i32, (String, usize, usize)> = BTreeMap::new();
    let mut other: BTreeMap<(i32, i32), usize> = BTreeMap::new();
    let mut failures = Vec::new();
    // A foe that stands still and cannot hurt: the swing target
    let foe = w
        .spawn(object_type::CREATURE, "hurlock_axe", "", place(1.0))
        .expect("a foe");
    w.debug_set_object_active(foe, false);
    let (mine, theirs) = (w.debug_group_of(wearers[0].1), w.debug_group_of(foe));
    w.debug_set_group_hostility(mine, theirs, true);
    w.debug_set_group_hostility(theirs, mine, true);
    let mut swings = (0usize, 0usize);
    let mut used = 0usize;
    for t in list.iter().filter(|t| selected(&only, &t.resref)) {
        let def = w.rules.tables().base_item(t.base_item).cloned();
        let mut seen = Seen {
            kind: kind_of(def.as_ref(), t.ability),
            ..Seen::default()
        };
        let who0 = wearers[0].1;
        let Some(item) = w.create_item(who0, &t.resref, "", 1) else {
            seen.failures.push(format!("{}: no item made", t.resref));
            failures.append(&mut seen.failures);
            continue;
        };
        let item_props = w.rules.items[&item].properties.clone();
        // The classes the item's class restriction names (if it has one), and whether a companion restriction is on it.
        let props: Vec<i32> = w.rules.items[&item]
            .properties
            .iter()
            .map(|p| p.property_id)
            .collect();
        let allowed_classes = props
            .iter()
            .filter_map(|id| class_restriction(*id))
            .reduce(|a, b| a & b);
        let named = props.iter().any(|id| NAMED_RESTRICTIONS.contains(id));
        // The class restriction: each wearer is allowed exactly when its class is in the set.
        let mut by_class = [false; 3];
        for &(class, who) in &wearers {
            set_attributes(&mut w, who, STRONG);
            let ok = can_use(&mut w, item, who);
            by_class[class as usize - 1] = ok;
            if let (Some(set), false) = (allowed_classes, named) {
                if ok != (set >> class & 1 == 1) {
                    seen.failures.push(format!(
                        "{}: class {class} {} but the class restriction allows {set:03b}",
                        t.resref,
                        if ok { "allowed" } else { "refused" }
                    ));
                }
            }
        }
        // Pick a wearer the item is allowed to; an item nobody may use is a failure unless a companion restriction names
        // somebody else.
        let Some(&(_, who)) = wearers.iter().find(|(c, _)| by_class[*c as usize - 1]) else {
            if !named {
                seen.failures
                    .push(format!("{}: no wearer may use it", t.resref));
            }
            failures.append(&mut seen.failures);
            continue;
        };
        // Requirements: the strong wearer is allowed; the weak one is refused when the base item names a requirement.
        set_attributes(&mut w, who, WEAK);
        let needs = !requirements(&w, item, who).is_empty();
        if can_use(&mut w, item, who) == needs {
            seen.failures.push(format!(
                "{}: weak wearer {} but requirements {needs}",
                t.resref,
                if needs { "allowed" } else { "refused" }
            ));
        }
        set_attributes(&mut w, who, STRONG);
        if def.as_ref().is_some_and(|d| d.equippable_slots != 0) {
            w.move_item_to(item, who);
            wear_and_check(&mut w, who, item, &mut seen, &t.resref);
        }
        if matches!(seen.kind, "melee weapon" | "ranged weapon" | "staff") {
            swing(&mut w, who, foe, item, &mut seen, &t.resref, &mut swings);
        }
        if t.ability > 0 && t.ability != 200_000 && !seen.kind.contains("weapon") {
            let errors = w.stats().errors.len();
            w.move_item_to(item, who);
            w.rules.set_current(who, HEALTH, 40.0);
            // A thrown item goes at the current enemy: an attack order, as the party's fight gives
            let attack = new_command(CommandType::Attack, Body::Attack { target: foe });
            w.add_command(who, &attack, false, false, None);
            w.debug_set_object_active(foe, true);
            w.rules.set_current(foe, HEALTH, 10_000.0);
            // An earlier item's blast (the rng decides) may have killed the foe: a dead foe is no current enemy
            w.script.state.mark_dead(foe, false);
            // Scripts can change groups during the sweep. Establish hostility
            // for this user and the current target before asking auto-targeting.
            let group = w.debug_group_of(who);
            let other = w.debug_group_of(foe);
            w.debug_set_group_hostility(group, other, true);
            let used_on = w.use_item(who, item);
            w.debug_set_object_active(foe, false);
            match used_on {
                Ok(_) => {
                    for _ in 0..20 {
                        w.tick(0.1);
                    }
                    used += 1;
                }
                Err(e) => seen
                    .failures
                    .push(format!("{}: use refused ({e})", t.resref)),
            }
            if w.stats().errors.len() > errors {
                seen.failures.push(format!(
                    "{}: VM errors {:?}",
                    t.resref,
                    &w.stats().errors[errors..]
                ));
            }
        }
        let entry = per_kind.entry(seen.kind).or_default();
        entry.0 += 1;
        if seen.failures.is_empty() {
            entry.1 += 1;
        }
        for p in item_props {
            let label = w
                .rules
                .tables()
                .item_property(p.property_id)
                .map(|d| d.label.clone())
                .unwrap_or_default();
            let e = per_property.entry(p.property_id).or_insert((label, 0, 0));
            e.1 += 1;
            if !seen
                .failures
                .iter()
                .any(|f| f.contains(&format!("property {}", p.int0)))
            {
                e.2 += 1;
            }
        }
        for k in seen.other_effects.drain(..) {
            *other.entry(k).or_default() += 1;
        }
        failures.append(&mut seen.failures);
    }
    eprintln!(
        "weapons swung: {} landed damage of {}; usable items used: {used}",
        swings.1, swings.0
    );
    eprintln!("items by kind (n, clean):");
    for (kind, (n, ok)) in &per_kind {
        eprintln!("  {kind:14} {n:4} {ok:4}");
    }
    eprintln!("properties by id (uses, clean):");
    for (id, (label, n, ok)) in &per_property {
        eprintln!("  {id:6} {n:4} {ok:4}  {label}");
    }
    eprintln!("properties of another effect type (id, effect): {other:?}");
    eprintln!("{} failures:", failures.len());
    for f in &failures {
        eprintln!("  {f}");
    }
    let _ = ALL_ATTRIBUTES;
    assert!(failures.is_empty(), "{} failures", failures.len());
}

/// Swing the weapon `item` (worn by `who`) at `foe` for twenty seconds: the foe's health must drop. A bow or staff
/// attacks from its `Range`, so the foe stands 8 m away for those.
fn swing(
    w: &mut World,
    who: ObjectId,
    foe: ObjectId,
    item: ObjectId,
    seen: &mut Seen,
    resref: &str,
    swings: &mut (usize, usize),
) {
    let Some(slot) = w.first_fitting_slot(item) else {
        return;
    };
    w.move_item_to(item, who);
    if let Some(old) = w
        .inventory_of(who)
        .and_then(|i| i.equipped.get(&slot).copied())
    {
        w.unequip_item_of(who, old);
    }
    if !w.equip_carried_item(who, item, slot) {
        return;
    }
    let ranged = w.ranged_reach(who).is_some();
    if let Some(o) = w.object_mut(foe) {
        o.position[0] = if ranged { 8.0 } else { 1.0 };
    }
    w.rules.set_current(foe, HEALTH, 10_000.0);
    swings.0 += 1;
    let errors = w.stats().errors.len();
    w.start_attack(who, foe);
    for _ in 0..200 {
        w.tick(0.1);
    }
    let hurt = w.rules.current(foe, HEALTH) < 10_000.0;
    if hurt {
        swings.1 += 1;
    } else {
        seen.failures.push(format!(
            "{resref}: twenty seconds of swings did no damage (ranged {ranged})"
        ));
    }
    if w.stats().errors.len() > errors {
        seen.failures.push(format!(
            "{resref}: VM errors {:?}",
            &w.stats().errors[errors..]
        ));
    }
    w.unequip_item_of(who, item);
}

/// The restriction scripts of the item properties decide who may use an item (exe `0x6ae8b0`: ITEM_ON_TEST_USABLE to the
/// `ConditionScript` of each `IPType` 3 row): Morrigan's amulet (10013 "Restrict" row of her script) and a mage-only item
/// are refused to the warrior and allowed to the mage, and the creature's standing can-use-item flag is left as it was.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn restriction_scripts_decide_who_may_use_an_item() {
    let mut w = world();
    let mut member = |blueprint: &str| {
        let id = w
            .spawn(object_type::CREATURE, blueprint, "", place(0.0))
            .expect("a party member");
        w.join_party(id);
        id
    };
    let (warrior, mage) = (member("gen00fl_alistair"), member("gen00fl_morrigan"));
    for resref in ["gen_im_acc_amu_mor", "gen_im_wep_mag_sta_aco"] {
        let item = w.create_item(warrior, resref, "", 1).expect("item");
        let props: Vec<i32> = w.rules.items[&item]
            .properties
            .iter()
            .map(|p| p.property_id)
            .collect();
        eprintln!("{resref}: properties {props:?}");
        set_attributes(&mut w, warrior, STRONG);
        set_attributes(&mut w, mage, STRONG);
        assert!(
            !can_use(&mut w, item, warrior),
            "{resref} must be refused to the warrior"
        );
        assert!(
            can_use(&mut w, item, mage),
            "{resref} must be allowed to the mage"
        );
    }
    // Each restriction test leaves the result of its own script on the tested creature.
    w.ai.set_can_use_item(warrior, true);
    let item = w
        .create_item(warrior, "gen_im_acc_amu_mor", "", 1)
        .expect("item");
    assert!(!can_use(&mut w, item, warrior));
    assert!(!w.ai.can_use_item(warrior));
    assert!(w.ai.can_use_item(mage));
}

/// Equipping a ranged weapon makes its ammunition in slot 2 (exe `0x797d10`): an arrow for each bow, a bolt for the
/// crossbow, a staff projectile for a staff, once (a second equip finds the item), and nothing for a sword.
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn equipping_a_ranged_weapon_makes_its_ammunition() {
    let mut w = world();
    let who = w
        .spawn(object_type::CREATURE, "gen00fl_alistair", "", place(0.0))
        .expect("a wearer");
    w.join_party(who);
    set_attributes(&mut w, who, STRONG);
    let list = templates();
    let mut seen = BTreeMap::new();
    let mut melee = 0;
    for t in &list {
        let Some(def) = w.rules.tables().base_item(t.base_item).cloned() else {
            continue;
        };
        if def.ammo == 0 && !(def.item_type == 2 && melee < 3) {
            continue;
        }
        if def.ammo != 0 && seen.contains_key(&def.ammo) {
            continue;
        }
        let Some(item) = w.create_item(who, &t.resref, "", 1) else {
            continue;
        };
        if let Some(old) = w
            .inventory_of(who)
            .and_then(|i| i.equipped.get(&slot::RANGED_AMMO).copied())
        {
            w.unequip_item_of(who, old);
        }
        if !w.equip_carried_item(who, item, slot::MAIN_HAND) {
            continue;
        }
        w.make_ammunition(who, item);
        let in_slot = w
            .inventory_of(who)
            .and_then(|i| i.equipped.get(&slot::RANGED_AMMO).copied());
        let base = in_slot
            .and_then(|id| w.rules.items.get(&id))
            .map(|r| r.base_item);
        eprintln!(
            "{}: ammo {} -> slot 2 holds base {base:?}",
            t.resref, def.ammo
        );
        if def.ammo == 0 {
            melee += 1;
            assert_eq!(in_slot, None, "{} is no ranged weapon", t.resref);
            continue;
        }
        assert_eq!(base, Some(def.ammo), "{}", t.resref);
        // A second equip of the same kind finds the item and makes no other
        let again = w.create_item(who, &t.resref, "", 1).expect("item");
        w.equip_carried_item(who, again, slot::MAIN_HAND);
        w.make_ammunition(who, again);
        assert_eq!(
            w.inventory_of(who)
                .and_then(|i| i.equipped.get(&slot::RANGED_AMMO).copied()),
            in_slot,
            "{}",
            t.resref
        );
        seen.insert(def.ammo, t.resref.clone());
    }
    assert!(seen.contains_key(&27) && seen.contains_key(&35), "{seen:?}");
    // Replacing the other set's bow with a crossbow must replace its free quiver.
    // Real ammunition displaced by the same change goes back to the owner's inventory.
    let set = 1 - w.active_weapon_set_of(who);
    let bow = w.create_item(who, &seen[&27], "", 1).unwrap();
    let crossbow = w.create_item(who, &seen[&35], "", 1).unwrap();
    assert!(w.equip_carried_item_in_set(who, bow, slot::MAIN_HAND, set));
    w.make_ammunition(who, bow);
    let old = w.inventory_of(who).unwrap().other_set[&slot::RANGED_AMMO];
    assert!(w.is_default_ammunition(old));
    assert!(w.equip_carried_item_in_set(who, crossbow, slot::MAIN_HAND, set));
    w.make_ammunition(who, crossbow);
    let bolts = w.inventory_of(who).unwrap().other_set[&slot::RANGED_AMMO];
    assert_eq!(w.rules.items[&bolts].base_item, 35);
    assert!(!w.contains(old));
    let paid = w.create_item(who, "gen_im_bolt", "", 5).unwrap();
    assert!(w.equip_carried_item_in_set(who, paid, slot::RANGED_AMMO, set));
    assert!(!w.contains(bolts));
    assert!(w.equip_carried_item_in_set(who, bow, slot::MAIN_HAND, set));
    w.make_ammunition(who, bow);
    assert!(w.inventory_of(who).unwrap().carried.contains(&paid));
    assert_eq!(w.item_stack_of(paid), Some(5));
}
