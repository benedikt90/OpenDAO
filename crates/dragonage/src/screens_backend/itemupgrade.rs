//! The item upgrade screen (`itemupgrade.gfx`, OpenItemUpgradeGUI): what it reads from the game, and what it asks of it.
//!
//! What the movie reads (verified in its ActionScript, `tools gfx-as itemupgrade`): the item list walks the party
//! (`Party.Members.<i>.{Name,ID}`, or `Party.PoolMembers` while `Party.InCamp` is not 0) and each member's worn items
//! `Party.Members.<i>.Equipment.<k>` (`k` counts from 0, GetNumMembers; not the equipment slot), then the backpack
//! `Party.Backpack.<n>`; an item is listed when `<token>.RuneSlots` has members. The inactive weapon set is
//! `GUIItemUpgrade.InactiveWeaponSetItems.<n>` with the owner in `GUIItemUpgrade.InactiveWeaponSetOwners.<n>.ID`.
//! A slot is `<token>.RuneSlots.<k>` (its `.ID` is 0 when empty; filled: `.Name`, `.Icon`, `.Description`). The rune
//! list is the backpack items whose `.RuneSlotMask` meets the selected item's `.EquippableSlots`.
//!
//! What it sends: `<item token>.AttachRuneToItem` with the rune's id and the slot, `<item token>.DetachRuneFromItem`
//! with the slot. The exe has them as AttachRuneToItemMessage and DetachRuneFromItemMessage handled by CCItem (strings
//! at 0xb02b90, registered in 0x60ab50 and 0x613b40). The attach handler is `0x759b00` (pass 663, read through the RTTI
//! of `MemberFunctionMessageHandler<CCItem, AttachRuneToItemMessage>`, vtable `0xb1c2d0`, built in `0x759e50`): the
//! slot must be inside the item's slot vector and empty (-1), and the rune must be taken from the party's items
//! (`0x762100(.., rune, -1)`); it checks no mask, so the fit test is the movie's own (`rune_fits`).

use flash::avm::HostValue;
use nwscript::ObjectId;

use super::charrecord;
use super::inventory::{item_fields, text};
use crate::world::World;

/// The movie of the screen.
pub const MOVIE: &str = "itemupgrade";
/// The suffixes of the two messages, after the item's token.
pub const ATTACH: &str = ".AttachRuneToItem";
pub const DETACH: &str = ".DetachRuneFromItem";

/// What the screen asked the game to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Set the backpack rune `rune` in the item at `token`.
    Attach {
        token: String,
        rune: ObjectId,
        slot: usize,
    },
    /// Take the rune in slot `slot` out of the item at `token`.
    Detach { token: String, slot: usize },
}

/// The items the screen lists with the token of each, in the order the movie walks them: the party's worn items,
/// then the inactive weapon sets, then the whole backpack (the movie skips the ones without slots itself, so the
/// backpack keeps its own indexes).
pub fn tokens(world: &World) -> Vec<(String, ObjectId)> {
    let mut out = Vec::new();
    let mut inactive = Vec::new();
    for (i, &member) in world.party_members().iter().enumerate() {
        for (k, (_, item)) in world.equipped_of(member).into_iter().enumerate() {
            out.push((format!("Party.Members.{i}.Equipment.{k}"), item));
        }
        for (_, item) in world.other_set_of(member) {
            inactive.push((member, item));
        }
    }
    for (n, (_, item)) in inactive.iter().enumerate() {
        out.push((format!("GUIItemUpgrade.InactiveWeaponSetItems.{n}"), *item));
    }
    for (n, item) in world.party_pool().into_iter().enumerate() {
        out.push((format!("Party.Backpack.{n}"), item));
    }
    out
}

/// The values the screen reads. `world` is mutable only to resolve text from the string tables.
pub fn values(world: &mut World) -> Vec<(String, HostValue)> {
    let mut out = vec![("Party.InCamp".into(), HostValue::Boolean(world.in_camp()))];
    out.extend(charrecord::pool_values(world));
    // The item list regenerates when `GUI.SelectedChar` changes (an observer, ITEMUPGRADE_ITEMLIST), the rune list when
    // `Party.Backpack` does (ITEMUPGRADE_RUNELIST): the movie lists nothing until they are told. The backpack list's own
    // token carries its members, so it changes with them (as `inventory::list` does).
    if let Some(selected) = world.party_leader().or_else(|| world.hero()) {
        let name = world.object_name_text(selected);
        out.push(("GUI.SelectedChar".into(), number(selected.0.into())));
        out.push(("GUI.SelectedChar.ID".into(), number(selected.0.into())));
        out.push(("GUI.SelectedChar.Name".into(), text(&name)));
    }
    let pool: Vec<String> = world.party_pool().iter().map(|i| i.0.to_string()).collect();
    out.push((
        "Party.Backpack".into(),
        HostValue::String(pool.join(",").into()),
    ));
    let members = world.party_members();
    for (i, &member) in members.iter().enumerate() {
        let name = world.object_name_text(member);
        out.push((format!("Party.Members.{i}"), number(member.0.into())));
        out.push((format!("Party.Members.{i}.ID"), number(member.0.into())));
        out.push((format!("Party.Members.{i}.Name"), text(&name)));
    }
    // The inactive weapon set's owners, in the order `tokens` lists its items
    let mut inactive = 0;
    for &member in &members {
        for _ in world.other_set_of(member) {
            out.push((
                format!("GUIItemUpgrade.InactiveWeaponSetOwners.{inactive}.ID"),
                number(member.0.into()),
            ));
            inactive += 1;
        }
    }
    for (token, item) in tokens(world) {
        out.push((token.clone(), number(item.0.into())));
        item_fields(world, &token, item, &mut out);
    }
    out
}

/// The command a message of the screen asks for: an attach (rune id, slot) or a detach (slot) on one of the listed
/// items. None for a message that is not the screen's or has an argument that is not a whole number.
pub fn command(world: &World, name: &str, args: &[String]) -> Option<Command> {
    let whole = |text: &String| -> Option<u32> {
        let n = text.trim().parse::<f64>().ok()?;
        (n >= 0.0 && n.fract() == 0.0).then_some(n as u32)
    };
    if let Some(token) = name.strip_suffix(ATTACH) {
        tokens(world).iter().find(|(t, _)| t == token)?;
        let rune = ObjectId(whole(args.first()?)?);
        let slot = whole(args.get(1)?)? as usize;
        return Some(Command::Attach {
            token: token.to_string(),
            rune,
            slot,
        });
    }
    let token = name.strip_suffix(DETACH)?;
    tokens(world).iter().find(|(t, _)| t == token)?;
    Some(Command::Detach {
        token: token.to_string(),
        slot: whole(args.first()?)? as usize,
    })
}

/// Carry out `command`. Returns a line for the log.
pub fn apply(world: &mut World, command: Command) -> String {
    let find = |world: &World, token: &str| {
        tokens(world)
            .into_iter()
            .find(|(t, _)| t == token)
            .map(|(_, item)| item)
    };
    match command {
        Command::Attach { token, rune, slot } => {
            let Some(item) = find(world, &token) else {
                return format!("attach: no item at {token}");
            };
            // The exe's handler (`0x759b00`, pass 663) takes the slot of the message (+8): it must be inside the item's
            // slot vector and hold -1 (empty), else nothing happens. The rune sits in that slot (`Item::rune_slots`).
            if slot >= world.rune_slot_count(item) || world.rune_in_slot(item, slot).is_some() {
                return format!(
                    "attach {}: slot {slot} of {} is not free ({token})",
                    rune.0, item.0
                );
            }
            if world.attach_rune_item(item, rune, slot) {
                format!("rune {} set in {} ({token})", rune.0, item.0)
            } else {
                format!("attach {}: it does not go in {} ({token})", rune.0, item.0)
            }
        }
        Command::Detach { token, slot } => {
            let Some(item) = find(world, &token) else {
                return format!("detach: no item at {token}");
            };
            if world.detach_rune_item(item, slot) {
                format!(
                    "rune {slot} of {} ({token}) is back in the backpack",
                    item.0
                )
            } else {
                format!("detach {slot}: no rune there in {} ({token})", item.0)
            }
        }
    }
}

fn number(n: f64) -> HostValue {
    HostValue::Number(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::items::{slot, BaseItemDef};
    use crate::world::{object_type, test_world, Object};

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// A hero wearing a sword (a melee base item: `RuneCount` 0, fits the main hand) with a weapon rune and a plain
    /// carried item in the backpack. The rune is base item 102 with the weapon mask 3.
    fn hero_with_sword_and_rune() -> (World, ObjectId, ObjectId, ObjectId) {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let sword = world.create_item(hero, "sword", "sword_tag", 1).unwrap();
        let rune = world.create_item(hero, "rune", "rune_tag", 1).unwrap();
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                item_type: 2,
                equippable_slots: (1 << slot::MAIN_HAND) | (1 << slot::OFF_HAND),
                ..Default::default()
            },
        );
        world.rules.tables.base_items.insert(
            102,
            BaseItemDef {
                id: 102,
                item_type: 8,
                rune_slot_mask: 3,
                rune_count: -100,
                ..Default::default()
            },
        );
        world.rules.items.get_mut(&rune).unwrap().base_item = 102;
        // The sword is rune-enabled and Dragonbone (materialtypes row 46 -> grade 7, materialrules RuneCount 3), as the
        // install's Veshialle is: base item 0 adds 0, the grade 3.
        world.rules.items.get_mut(&sword).unwrap().material = 46;
        world.rules.tables.material_types.insert(46, 7);
        world
            .rules
            .tables
            .material_rules
            .insert(7, [("runecount".to_string(), 3.0)].into_iter().collect());
        world
            .object_mut(sword)
            .unwrap()
            .set_var("ITEM_RUNE_ENABLED", nwscript::Variable::Int(1));
        world.put_in_backpack(rune);
        assert!(world.equip_carried_item(hero, sword, slot::MAIN_HAND));
        (world, hero, sword, rune)
    }

    /// The movie's item list: the worn sword is `Party.Members.0.Equipment.0` (k counts from 0, not the slot) with
    /// three empty slots, and the rune is in the backpack with the weapon mask the rune list tests.
    #[test]
    fn the_movie_lists_the_worn_sword_with_empty_slots_and_the_rune_with_its_mask() {
        let (mut world, hero, sword, rune) = hero_with_sword_and_rune();
        let values = values(&mut world);
        let get = |key: &str| {
            values
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("Party.Members.0.ID"), Some(number(hero.0.into())));
        assert_eq!(
            get("Party.Members.0.Equipment.0"),
            Some(number(sword.0.into()))
        );
        assert_eq!(get("Party.Members.0.Equipment.1"), None);
        for k in 0..3 {
            let slot = format!("Party.Members.0.Equipment.0.RuneSlots.{k}.ID");
            assert_eq!(get(&slot), Some(number(0.0)), "{slot}");
        }
        assert_eq!(get("Party.Members.0.Equipment.0.RuneSlots.3"), None);
        assert_eq!(get("Party.Backpack.0.RuneSlotMask"), Some(number(3.0)));
        assert_eq!(get("Party.Backpack.0"), Some(number(rune.0.into())));
        // The rune has no slots of its own, so the movie does not list it as an item to upgrade
        assert_eq!(get("Party.Backpack.0.RuneSlots.0"), None);
        assert_eq!(get("Party.InCamp"), Some(HostValue::Boolean(false)));
    }

    /// The messages name an item by its token and carry the rune and slot as numbers.
    #[test]
    fn a_message_names_the_item_by_its_token() {
        let (world, _, _, rune) = hero_with_sword_and_rune();
        let id = rune.0.to_string();
        assert_eq!(
            command(
                &world,
                "Party.Members.0.Equipment.0.AttachRuneToItem",
                &args(&[&id, "0"])
            ),
            Some(Command::Attach {
                token: "Party.Members.0.Equipment.0".into(),
                rune,
                slot: 0
            })
        );
        assert_eq!(
            command(
                &world,
                "Party.Members.0.Equipment.0.DetachRuneFromItem",
                &args(&["2"])
            ),
            Some(Command::Detach {
                token: "Party.Members.0.Equipment.0".into(),
                slot: 2
            })
        );
        // An item that is not listed, a half argument and a message of another screen name nothing
        for (name, words) in [
            (
                "Party.Members.0.Equipment.5.AttachRuneToItem",
                vec![id.as_str(), "0"],
            ),
            (
                "Party.Members.0.Equipment.0.AttachRuneToItem",
                vec![id.as_str()],
            ),
            ("Party.Members.0.Equipment.0.DetachRuneFromItem", vec!["-1"]),
            ("GUI.SelectedChar.EquipItem", vec!["1"]),
        ] {
            assert_eq!(command(&world, name, &args(&words)), None, "{name}");
        }
    }

    /// A weapon rune fits the sword (mask 3 meets the main hand) and an armour rune (mask 18, which also meets a
    /// one-handed weapon's off hand bit) does not; an item with no rune mask is no rune. A rune-enabled dragonbone weapon has
    /// 3 slots, a rune none.
    #[test]
    fn a_rune_fits_by_its_mask_and_melee_weapons_have_slots() {
        let (mut world, hero, sword, rune) = hero_with_sword_and_rune();
        assert!(world.rune_fits(rune, sword));
        assert!(!world.rune_fits(sword, rune));
        assert_eq!(world.rune_slot_count(sword), 3);
        assert_eq!(world.rune_slot_count(rune), 0);
        // Not rune-enabled: none (exe 0x753d90 tests the variable first).
        world
            .object_mut(sword)
            .unwrap()
            .set_var("ITEM_RUNE_ENABLED", nwscript::Variable::Int(0));
        assert_eq!(world.rune_slot_count(sword), 0);
        let armour_rune = world.create_item(hero, "armour_rune", "", 1).unwrap();
        world.rules.tables.base_items.insert(
            103,
            BaseItemDef {
                id: 103,
                item_type: 8,
                rune_slot_mask: 18,
                ..Default::default()
            },
        );
        world.rules.items.get_mut(&armour_rune).unwrap().base_item = 103;
        assert!(!world.rune_fits(armour_rune, sword));
    }

    /// An attach the world refuses (no blueprint for the rune in this world) leaves the rune in the backpack.
    #[test]
    fn a_refused_attach_keeps_the_rune() {
        let (mut world, _, sword, rune) = hero_with_sword_and_rune();
        let line = apply(
            &mut world,
            Command::Attach {
                token: "Party.Members.0.Equipment.0".into(),
                rune,
                slot: 0,
            },
        );
        assert!(line.starts_with("attach"), "{line}");
        assert!(world.party_pool().contains(&rune));
        assert!(world.item_runes(sword).is_empty());
        assert_eq!(
            apply(
                &mut world,
                Command::Detach {
                    token: "Party.Members.0.Equipment.0".into(),
                    slot: 0
                }
            ),
            format!(
                "detach 0: no rune there in {} (Party.Members.0.Equipment.0)",
                sword.0
            )
        );
    }

    /// A rune dropped on the third slot sits in the third slot (the exe's handler takes the slot of the message and
    /// needs it empty; before, the packed list moved it to the first), the feed names the slots that hold one, and the
    /// rune comes out of the slot it sits in.
    #[test]
    fn a_rune_sits_in_the_slot_it_was_dropped_on() {
        let (mut world, _, sword, _) = hero_with_sword_and_rune();
        {
            let record = world.rules.items.get_mut(&sword).unwrap();
            record.runes = vec!["rune_a".into(), "rune_b".into()];
            record.rune_slots = vec![2, 0];
        }
        assert_eq!(world.rune_in_slot(sword, 2), Some(0));
        assert_eq!(world.rune_in_slot(sword, 0), Some(1));
        assert_eq!(world.rune_in_slot(sword, 1), None);
        let values = values(&mut world);
        let id = |k: usize| {
            let key = format!("Party.Members.0.Equipment.0.RuneSlots.{k}.ID");
            values
                .iter()
                .rev()
                .find(|(n, _)| *n == key)
                .map(|(_, v)| v.clone())
        };
        assert_ne!(id(0), Some(number(0.0)));
        assert_eq!(id(1), Some(number(0.0)));
        assert_ne!(id(2), Some(number(0.0)));
        // A slot that holds a rune is not free, whatever the list's length; the empty middle slot is
        let attach = |slot| Command::Attach {
            token: "Party.Members.0.Equipment.0".into(),
            rune: ObjectId(0),
            slot,
        };
        assert!(apply(&mut world, attach(2)).contains("is not free"));
        assert!(apply(&mut world, attach(0)).contains("is not free"));
        assert!(!apply(&mut world, attach(1)).contains("is not free"));
        // Taking out the rune at list position 0 (slot 2) leaves slot 0's rune in its slot
        assert_eq!(world.remove_rune(sword, 0).as_deref(), Some("rune_a"));
        assert_eq!(world.rune_in_slot(sword, 0), Some(0));
        assert_eq!(world.rune_in_slot(sword, 2), None);
    }

    /// Real data: the install's Veshialle-class axe takes a Grandmaster Frost crystal from the backpack and gives it
    /// back, the screen's tokens follow (the slot is filled with the rune's name and icon, then empty), and an armour
    /// rune does not go in the axe.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_axe_takes_a_crystal_and_gives_it_back() {
        use std::sync::Arc;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        let pc = world.create_fake_pc();
        world.set_hero_for_tests(pc);
        world.join_party(pc);
        let axe = world
            .wear_hero_item("gen_im_wep_mel_axe_ves")
            .expect("the axe");
        let crystal = world
            .give_hero_item("gen_im_upg_cry_gdm_frs")
            .expect("the crystal");
        let armour = world.give_hero_item("armor_rune").expect("the armour rune");
        assert!(world.rune_fits(crystal, axe));
        assert!(!world.rune_fits(armour, axe));
        // The exe's slot rule (0x753d90) against the three saved items that hold runes (Slot_1 and others): the
        // Veshialle and the revenant sword (Dragonbone) hold 3, the mage's battle axe (Silverite) 2; a plain longsword
        // and a rune-disabled armour have none.
        assert_eq!(world.rune_slot_count(axe), 3);
        for (resref, slots) in [
            ("gen_im_wep_mel_lsw_rev", 3),
            ("gen_im_wep_mel_bax_mgc", 2),
            ("gen_im_arm_cht_hvy_drb", 0),
        ] {
            let item = world.give_hero_item(resref).expect(resref);
            assert_eq!(world.rune_slot_count(item), slots, "{resref}");
        }
        let token = "Party.Members.0.Equipment.0".to_string();
        let attach = |rune| Command::Attach {
            token: token.clone(),
            rune,
            slot: 0,
        };
        assert!(apply(&mut world, attach(armour)).starts_with("attach"));
        // The exe's handler (0x759b00) refuses a slot past the item's slots
        let past = Command::Attach {
            token: token.clone(),
            rune: crystal,
            slot: 3,
        };
        assert!(apply(&mut world, past).contains("is not free"));
        assert!(apply(&mut world, attach(crystal)).starts_with("rune"));
        assert_eq!(world.item_runes(axe), vec!["gen_im_upg_cry_gdm_frs"]);
        assert!(
            !world.party_pool().contains(&crystal),
            "the crystal is used up"
        );
        // and a slot that holds a rune
        let second = world
            .give_hero_item("gen_im_upg_cry_gdm_frs")
            .expect("a second crystal");
        let filled = Command::Attach {
            token: token.clone(),
            rune: second,
            slot: 0,
        };
        assert!(apply(&mut world, filled).contains("is not free"));
        assert!(
            world.party_pool().contains(&second),
            "the refused rune stays"
        );
        let fed = values(&mut world);
        let get = |key: &str| {
            fed.iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        assert_ne!(get(&format!("{token}.RuneSlots.0.ID")), Some(number(0.0)));
        assert_eq!(get(&format!("{token}.RuneSlots.1.ID")), Some(number(0.0)));
        match get(&format!("{token}.RuneSlots.0.Name")) {
            Some(HostValue::String(name)) => assert!(!name.is_empty(), "the rune has a name"),
            other => panic!("rune name: {other:?}"),
        }
        let detach = Command::Detach {
            token: token.clone(),
            slot: 0,
        };
        assert!(apply(&mut world, detach).contains("back in the backpack"));
        assert!(world.item_runes(axe).is_empty());
        assert!(world.party_pool().len() >= 2, "the crystal is back");
    }
}
