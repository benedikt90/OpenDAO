//! Object creation and destruction, and item routines: CreateObject, DestroyObject, the body bags,
//! the item routines (creating, equipping, stacks, counting and the item's values), RemoveItem,
//! MoveItem, the name and appearance setters, and SetPlaceableHealth and SetCreatureIsGhost. They
//! run over [`crate::spawn`], [`crate::inventory`] and the rules layer.
//!
//! Each routine says what it does and what is not checked. The engine facts used are in
//! `spawn.rs` and NOTES.md. Notably: DestroyObject's delay is in milliseconds (call sites in
//! creature_core.nss), and MoveItem's third argument is an item (its handler checks the type,
//! DAOrigins.exe `FUN_00665ef0`), while the direction of the first two is from the declaration
//! order and unverified. The item tables are `bitm_base` (slots, stacks), `itemstats` (attack) and
//! `itemprps` (properties); see `rules::items`.

use aurora::gff3::Gff3;
use nwscript::{new_array, Engine, Error, FunctionContext, ObjectId, Variable};

use super::funcs_object::{object_array, object_param};
use super::host::{DaHost, WorldRoutineFn};
use crate::actions::location_of as action_location;
use crate::facing;
use crate::rules::items::{slot, ItemProperty};
use crate::script::funcs_query::Location as QueryLocation;
use crate::spawn::Placement;
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("CreateObject", create_object),
    ("DestroyObject", destroy_object),
    ("SpawnBodyBag", spawn_body_bag),
    ("GetCreatureBodyBag", get_creature_body_bag),
    ("SetBodybagDecayDelay", set_bodybag_decay_delay),
    ("GetItemValue", get_item_value),
    ("GetItemProperties", get_item_properties),
    ("RemoveItem", remove_item),
    ("MoveItem", move_item),
    ("SetLocName", set_loc_name),
    ("GetNameStrref", get_name_strref),
    ("SetAppearanceType", set_appearance_type),
    ("SetPlaceableHealth", set_placeable_health),
    ("SetCreatureIsGhost", set_creature_is_ghost),
    ("CreateItemOnObject", create_item_on_object),
    ("GetItemsInInventory", get_items_in_inventory),
    ("CountItemsByTag", count_items_by_tag),
    ("RemoveItemsByTag", remove_items_by_tag),
    ("EquipItem", equip_item),
    ("UnequipItem", unequip_item),
    ("GetItemInEquipSlot", get_item_in_equip_slot),
    ("GetItemEquipSlot", get_item_equip_slot),
    ("GetItemPossessedBy", get_item_possessed_by),
    ("GetBaseItemType", get_base_item_type),
    ("GetItemStackSize", get_item_stack_size),
    ("SetItemStackSize", set_item_stack_size),
    ("GetMaxItemStackSize", get_max_item_stack_size),
    ("GetItemAttackRating", get_item_attack_rating),
    ("LoadItemsFromTemplate", load_items_from_template),
];

/// Register every routine in this module with `host`, by name.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

/// The placement a location value gives: its area (if it exists), position and facing. Both
/// location types in the port are accepted: the action one (facing in degrees) and the query one
/// (a direction vector). None for a null or other value.
fn placement_of(world: &World, value: &Variable) -> Option<Placement> {
    let (area, position, orientation) = match action_location(value) {
        Some(loc) => (
            loc.area,
            loc.position,
            facing::orientation_of_script_angle(loc.facing, true),
        ),
        None => match value {
            Variable::EngineType(Some(engine)) => {
                let loc = engine.downcast_ref::<QueryLocation>()?;
                // The location's vector is the engine's orientation vector: the object faces along it.
                (
                    loc.area,
                    loc.position,
                    facing::orientation_of_direction(loc.orientation),
                )
            }
            _ => return None,
        },
    };
    Some(Placement {
        area: world.contains(area).then_some(area),
        position,
        orientation,
    })
}

/// The placement `CreateObject` uses: the location's position and facing, in the current area (0x669550 asks the
/// game for its current area, 0x5d6b30, and hands the location only the position and facing). With no current area
/// (a unit-test world) the location's own area stays.
fn create_placement(world: &World, value: &Variable) -> Option<Placement> {
    let mut at = placement_of(world, value)?;
    if let Some(current) = world.current_area() {
        at.area = Some(current);
    }
    Some(at)
}

/// `CreateObject(type, template, location, tag, useAppearance, _)` (0x669550). Makes a creature (32) or placeable
/// (512) from its blueprint at the location's position and facing, in the current area. An empty tag keeps the
/// blueprint's (the handler sets the tag only when the string is not empty). Returns the object, or an invalid object
/// for any other type or a template that cannot be read. The use-appearance-animation flag goes to the new object's
/// vtable +0x140 (visual) and the sixth argument is stored at the creature's +0xbd8 (its readers were not
/// traced; the shipped scripts pass 0).
fn create_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let kind = ctx.params[0].as_int()? as u32;
    let template = ctx.params[1].as_str()?.to_string();
    let tag = ctx.params[3].as_str()?.to_string();
    // 0x669550 -> 0x6861f0 builds a creature (type 32) or a placeable (512) only; every other type gives no object
    let buildable =
        kind == crate::world::object_type::CREATURE || kind == crate::world::object_type::PLACEABLE;
    let id = match create_placement(world, &ctx.params[2]).filter(|_| buildable) {
        Some(at) => match world.spawn(kind, &template, &tag, at) {
            Ok(id) => id,
            Err(message) => {
                world.note_warning();
                world
                    .script
                    .log
                    .push(format!("WARNING: CreateObject: {message}"));
                ObjectId::INVALID
            }
        },
        None => ObjectId::INVALID,
    };
    // A creature a party member's ability makes during its cast is the caster's summon (talent_pet, spell_modal): it
    // joins the party as a follower with no cap, where the script placed it (see `World::join_summon`). A hostile
    // caster's summon stays with its own side.
    if let (true, Some(cast)) = (
        kind == crate::world::object_type::CREATURE && id != ObjectId::INVALID,
        world.casting,
    ) {
        if world.party_members().contains(&cast.caster) {
            world.join_summon(id, cast.caster);
        }
    }
    if std::env::var_os("DAO_PLOT_LOG").is_some() {
        let at = world.object(id).map(|o| o.position);
        eprintln!("[spawn] CreateObject kind {kind} {template} tag {tag:?} -> {id:?} at {at:?}");
    }
    ctx.ret = Variable::Object(id);
    Ok(())
}

/// `DestroyObject(object, delayMs)`. Destroys the object now, or after the delay in milliseconds
/// of game time. A creature takes its carried items with it. Does nothing for a missing object.
fn destroy_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ms = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        // DAO_DESTROY_LOG=1 echoes each destroy the scripts make (the object, its resref, the delay).
        if std::env::var_os("DAO_DESTROY_LOG").is_some() {
            let resref = world
                .object(id)
                .map(|o| o.resref.clone())
                .unwrap_or_default();
            eprintln!("[destroy] script {id:?} {resref} delay {ms}");
        }
        world.destroy_after(id, ms);
    }
    Ok(())
}

/// `SpawnBodyBag(creature, force)` (handler 0x65e3a0): the creature's body bag; `force` makes one with nothing to loot.
fn spawn_body_bag(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let force = ctx.params[1].as_int()? != 0;
    if let Some(id) = object_param(world, ctx, 0) {
        world.spawn_body_bag(id, force);
    }
    Ok(())
}

/// `GetCreatureBodyBag(creature)`: the body bag SpawnBodyBag made, or an invalid object.
fn get_creature_body_bag(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let bag = object_param(world, ctx, 0).and_then(|id| world.body_bag_of(id));
    ctx.ret = Variable::Object(bag.unwrap_or(ObjectId::INVALID));
    Ok(())
}

/// `SetBodybagDecayDelay(bag, ms)`: store the decay delay, and the bag decays (is removed) that long
/// after (GUESSED: the exe's decay was not read; `creature_core.nss` sets 3000 on a summon's bag and
/// then calls `DestroyObject(bag, 20000)`, so the engine's own decay is what ends the bag first).
fn set_bodybag_decay_delay(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ms = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        world.creation.bag_decay_ms.insert(id, ms);
        if ms > 0 {
            world.destroy_after(id, ms);
        }
    }
    Ok(())
}

/// `GetItemValue(item)`: the item's value ([`World::item_cost`]: `Cost` times the material's multiplier plus the
/// properties' worth), or 0 for an item the port did not make.
fn get_item_value(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = object_param(world, ctx, 0).map_or(0, |id| world.item_cost(id));
    ctx.ret = Variable::Int(value);
    Ok(())
}

/// `GetItemProperties(item, _)`: the item's properties as engine values, in blueprint order. Each
/// is decoded from its `itemprps` row (see `rules::items`). The second argument (a filter) is not
/// used (unverified).
fn get_item_properties(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let properties: Vec<ItemProperty> = object_param(world, ctx, 0)
        .and_then(|id| world.rules.items.get(&id))
        .map(|record| record.properties.clone())
        .unwrap_or_default();
    let array = new_array();
    array.borrow_mut().extend(
        properties
            .into_iter()
            .map(|p| Variable::EngineType(Some(Engine::new(p)))),
    );
    ctx.ret = Variable::Array(array);
    Ok(())
}

/// `RemoveItem(item, count)`: take `count` items off the stack, or the whole item when `count` is
/// zero or less or covers the stack. The shipped ability_core impact removes one consumable.
fn remove_item(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let count = ctx.params[1].as_int()?;
    let Some(item) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let stack = world.creation.items.get(&item).map_or(1, |i| i.stack);
    if count > 0 && count < stack {
        if let Some(info) = world.creation.items.get_mut(&item) {
            info.stack = stack - count;
        }
    } else {
        world.destroy(item);
    }
    Ok(())
}

/// `MoveItem(from, to, item)` (0x665ef0): all three must exist (the holders through 0x5d5c20, the item through
/// 0x5d5870), then the item goes to the second holder (0x7633f0 is called on it) from wherever it is, keeping its
/// id. The first holder only has to exist: it is not asked whether it carries the item. The engine ORs 0x10 into
/// a global flag word (0xc371b4) around the call and restores it.
fn move_item(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let (Some(_from), Some(to), Some(item)) = (
        object_param(world, ctx, 0),
        object_param(world, ctx, 1),
        object_param(world, ctx, 2),
    ) else {
        return Ok(());
    };
    if world
        .object(item)
        .is_some_and(|o| o.object_type & crate::world::object_type::ITEM != 0)
    {
        world.ensure_creature(to);
        // The old holder gets INVENTORY_REMOVED and the new one INVENTORY_ADDED, as the holders' add and remove
        // send them (0x6313a0, 0x631470; the 0x10 bit is not the suppress bit, 2). Not read: whether 0x7633f0's
        // move (through 0x6b2320) reaches those two. An item in the backpack is the hero's.
        let from = world
            .owner_of(item)
            .or_else(|| world.in_backpack(item).then(|| world.hero()).flatten());
        if world.move_item_to(item, to) {
            if let Some(from) = from.filter(|&from| from != to) {
                world.fire_inventory_removed(item, from);
            }
            world.fire_inventory_added(item, to);
        }
    }
    Ok(())
}

// Inventories. A creature's, placeable's or store's inventory is in `crate::inventory`.

/// `CreateItemOnObject(resref, owner, stack, tag, ...)`: create the item from its blueprint and
/// give it to the owner, which may be a creature, placeable or store. The tag defaults to the
/// resref. Returns the item, or an invalid object when the owner is missing. The stack size is
/// kept as given (see `GetMaxItemStackSize` for the table's limit).
fn create_item_on_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let resref = ctx.params[0].as_str()?.to_string();
    let stack = ctx.params[2].as_int()?;
    let tag = ctx.params[3].as_str()?.to_string();
    // Handler 0x673630 pops six arguments; the sixth (default 1) is stored as the item's droppable flag
    // (item+0x4b0, the byte IsItemDroppable reads). The fifth (default 0) picks a creation-flag word that is not
    // modelled.
    let droppable = ctx.params[5].as_int()? != 0;
    let owner = object_param(world, ctx, 1);
    let item = match owner {
        Some(owner) => {
            // The exe fills a placeable from its UTP `ItemList` when it loads the object (`0x750370` calls `0x761ec0`),
            // before any script runs: a script that makes the first item on a container (a treasure script on SPAWN)
            // finds the stock already there. The port stocks on first use, so stock now (pass 685: 15 base containers
            // lost their `ItemList` to a treasure script that ran first).
            world.stock_on_first_use(owner);
            world.create_item(owner, &resref, &tag, stack)
        }
        None => None,
    };
    if let Some(item) = item {
        world
            .game
            .set_int(item, "ItemDroppable", i32::from(droppable));
        // A party member that the script gives an item gets INVENTORY_ADDED (its `player_core` turns a flagged item
        // into the module's item-acquired event). ponytail: other owners get nothing; whether the exe's create sets
        // the suppress bit for them (0xc371b4 & 2) is not read, and spawn loot would run every chest's script.
        if let Some(owner) = owner.filter(|&o| world.party_members().contains(&o)) {
            // Copper made on a party member is gold, as a pickup is (the exe's one inventory add `0x740950` turns a
            // base item 17 into money for the player's character). Pass 662: not traced from `0x673630` (it reaches
            // the add through `0x7634b0`, a vtable call); the 16 script sites that make copper (sweep test below) are
            // containers and bodies except these, and the script's own gold is `AddCreatureMoney`. A guess from the
            // one add: a copper pile on the hero's carried list buys nothing, so the other reading is worse.
            if world
                .rules
                .items
                .get(&item)
                .is_some_and(|record| record.base_item == World::CURRENCY_BASE_ITEM)
            {
                let stack = world.item_stack_of(item).unwrap_or(1);
                world.give_party_gold(stack);
                world.destroy(item);
                ctx.ret = Variable::Object(ObjectId::INVALID);
                return Ok(());
            }
            // Native party admission learns and consumes a recipe scroll (0x740a58).
            // Creation has no previous inventory owner to notify.
            if world
                .rules
                .items
                .get(&item)
                .is_some_and(|record| record.base_item == World::RECIPE_BASE_ITEM)
            {
                world.remove_from_holder(item);
                world.take_into_backpack(item, owner);
                ctx.ret = Variable::Object(ObjectId::INVALID);
                return Ok(());
            }
            // The original puts newly granted items in the shared backpack. In every timed
            // F5 control the add-on rewards are in party field 16210, not on the recipient.
            world.put_in_backpack(item);
            world.mark_new_item(item);
            world.fire_inventory_added(item, owner);
        }
    }
    ctx.ret = Variable::Object(item.unwrap_or(ObjectId::INVALID));
    Ok(())
}

/// `GetItemsInInventory(owner, equipped = 1, base item = 0, tag = "", list = 0)` (0x672410): for a creature,
/// a first argument above 0 lists the equipped items first and 2 lists only those, otherwise the carried
/// items follow; a container (placeable or store) lists its items whatever the first argument says. A base
/// item type other than 0 and a non-empty tag keep only matching items. On the shared backpack
/// selector zero includes quest stacks, while nonzero selectors return the ordinary stacks.
fn get_items_in_inventory(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let mode = ctx.params[1].as_int()?;
    let base = ctx.params[2].as_int()?;
    let tag = ctx.params[3].as_str()?.to_string();
    let list = ctx.params[4].as_int()?;
    let owner = object_param(world, ctx, 0);
    let creature = owner.is_some_and(|id| {
        world
            .object(id)
            .is_some_and(|o| o.object_type & crate::world::object_type::CREATURE != 0)
    });
    let mut items: Vec<ObjectId> = Vec::new();
    if let Some(owner) = owner {
        if let Some(inventory) = world.inventory_of(owner) {
            if !creature || mode > 0 {
                items.extend(inventory.equipped.values().copied());
                items.extend(inventory.other_set.values().copied());
            }
            if !creature || mode != 2 {
                if creature && world.party_members().contains(&owner) {
                    items.extend(
                        world.party_pool().into_iter().filter(|&item| {
                            list == 0 || !super::funcs_query::is_plot_of(world, item)
                        }),
                    );
                } else {
                    items.extend(inventory.carried.iter().copied());
                }
            }
        }
    }
    items.retain(|item| {
        let record = world.rules.items.get(item);
        (base == 0 || record.is_some_and(|i| i.base_item == base))
            && (tag.is_empty() || record.is_some_and(|i| i.tag == tag))
    });
    ctx.ret = object_array(items);
    Ok(())
}

/// The items of `owner` with this tag, carried or equipped. A party member's lookup also takes in the party backpack
/// (the items no creature holds): the party shares one inventory, so a key the hero looted counts. The exe's
/// CountItemsByTag (0x666210) and GetItemPossessedBy (0x65cba0) read the creature's two containers (0x6a2ea0, 0x6a2e60),
/// and whether those containers are the party's shared list is not decided (NOTES.md, "Item lookups"). A creature
/// outside the party sees only its own items.
fn items_with_tag(world: &World, owner: ObjectId, tag: &str) -> Vec<ObjectId> {
    let mut items: Vec<ObjectId> = world
        .inventory_of(owner)
        .map(|inventory| inventory.all().collect())
        .unwrap_or_default();
    if world.party_members().contains(&owner) {
        items.extend(world.backpack().all());
    }
    items
        .into_iter()
        .filter(|item| world.rules.items.get(item).is_some_and(|i| i.tag == tag))
        .collect()
}

/// `CountItemsByTag(owner, tag)`: how many items with the tag the object has, in stack units (0x7615f0 adds the stack
/// size of a stackable item and 1 for any other).
fn count_items_by_tag(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let tag = ctx.params[1].as_str()?.to_string();
    let count: i64 = match object_param(world, ctx, 0) {
        Some(id) => items_with_tag(world, id, &tag)
            .into_iter()
            .map(|item| i64::from(stack_units(world, item)))
            .sum(),
        None => 0,
    };
    ctx.ret = Variable::Int(count.min(i64::from(i32::MAX)) as i32);
    Ok(())
}

/// The stack units one item holds, as 0x7619e0 takes them: the stack size of an item that stacks, 1 for one that
/// does not (the same reading as `GetItemStackSize`).
fn stack_units(world: &World, item: ObjectId) -> i32 {
    match max_stack_of(world, item) {
        Some(Some(max)) if max <= 1 => 1,
        _ => world.creation.items.get(&item).map_or(1, |info| info.stack),
    }
}

/// `RemoveItemsByTag(owner, tag, count)` (0x6660c0 -> the holder's vtable +8, 0x6b3410). `count` is in stack
/// units (default -1 = all), not items: 0x761b30 walks a container in list order and, for each item with the tag,
/// asks 0x7619e0 to take `min(remaining, stack)` units, which removes the whole item or splits the stack. The
/// holder tries the carried list (creature+0xbf0) first and the worn list (+0xbe0) only when the first gave fewer
/// units than a count asked for; the test `taken < count` is false for the default -1, so removing all takes the
/// carried items only and leaves the worn ones. A count of 0 or below -1 takes nothing (the loop runs while
/// `taken < count`). The port adds the party backpack to a party member's carried list (pass 185); a stack that is
/// only reduced is not an item loss. The removed items are deleted from the world.
fn remove_items_by_tag(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let tag = ctx.params[1].as_str()?.to_string();
    let count = ctx.params[2].as_int()?;
    let Some(owner) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let Some(inventory) = world.inventory_of(owner) else {
        return Ok(());
    };
    let party = world.party_members();
    let mut carried: Vec<ObjectId> = inventory.carried.clone();
    if party.contains(&owner) {
        carried.extend(world.backpack().all());
    }
    let worn: Vec<ObjectId> = inventory
        .equipped
        .values()
        .chain(inventory.other_set.values())
        .copied()
        .collect();
    let all = count == -1;
    let mut remaining = if all { i32::MAX } else { count.max(0) };
    for list in [carried, worn] {
        if remaining <= 0 {
            break;
        }
        for item in list {
            if remaining <= 0 {
                break;
            }
            if !world.rules.items.get(&item).is_some_and(|i| i.tag == tag) {
                continue;
            }
            let stack = stack_units(world, item);
            if stack > remaining {
                if let Some(info) = world.creation.items.get_mut(&item) {
                    info.stack = stack - remaining;
                }
                remaining = 0;
                break;
            }
            remaining -= stack;
            if party.contains(&owner) {
                world.fire_inventory_removed(item, owner);
            }
            world.remove_from_holder(item);
            world.remove(item);
        }
        if all {
            // the second container is asked only when the units taken are below a positive count
            break;
        }
    }
    Ok(())
}

/// `EquipItem(owner, item, slot, ...)`: equip a carried item in `slot`. Returns 1 on success. The
/// item must fit the slot: its base item's `EquippableSlots` (bitm_base) must have the bit, when
/// the table has the base item (unverified: the engine's refusal is a guess).
fn equip_item(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let item = ctx.params[1].as_object()?;
    let slot = ctx.params[2].as_int()?;
    // The table default for the slot is 255, "no slot given" (handler 0x65cda0 takes it from the stack as an int
    // and passes it on). Any value outside the 32 slots picks the first slot the item fits.
    let slot = match u32::try_from(slot) {
        Ok(slot) if slot < 32 => Some(slot),
        _ => world.first_fitting_slot(item).or(u32::try_from(slot).ok()),
    };
    // The fourth argument is the weapon set (-1, the default, is the one in use)
    let set = ctx.params.get(3).map_or(Ok(-1), |p| p.as_int())?;
    let equipped = match (object_param(world, ctx, 0), slot) {
        // The equipment destination asks the creature's item-eligibility check
        // before removing anything from either inventory (0x6af6d3).
        (Some(owner), Some(_))
            if !crate::screens_backend::inventory::can_use(world, item, owner) =>
        {
            false
        }
        (Some(owner), Some(slot)) => {
            let party_owner = world.party_members().contains(&owner);
            let from_backpack = world.in_backpack(item);
            if from_backpack
                && (!party_owner
                    || !world.fits_slot(item, slot)
                    || !world.move_item_to(item, owner))
            {
                ctx.ret = Variable::Int(0);
                return Ok(());
            }
            // 0x6bc7f0 returns displaced gear to the wearer's carried container. For a party
            // member that container is the shared backpack (the +0xbf0 reference at 0x6bca70).
            let displaced =
                world
                    .inventory_of(owner)
                    .filter(|_| party_owner)
                    .and_then(|inventory| {
                        let other_set = set == 1 - world.active_weapon_set_of(owner);
                        let equipment = if other_set && slot::WEAPON_SET.contains(&slot) {
                            &inventory.other_set
                        } else {
                            &inventory.equipped
                        };
                        equipment.get(&slot).copied()
                    });
            let equipped = world.equip_carried_item_in_set(owner, item, slot, set);
            if equipped {
                if let Some(previous) = displaced.filter(|&previous| previous != item) {
                    world.put_in_backpack(previous);
                }
            } else if from_backpack {
                world.put_in_backpack(item);
            }
            equipped
        }
        _ => false,
    };
    if equipped && slot == Some(slot::MAIN_HAND) {
        if let Some(owner) = world.owner_of(item) {
            world.make_ammunition(owner, item);
        }
    }
    ctx.ret = Variable::Int(equipped as i32);
    Ok(())
}

/// `UnequipItem(owner, item)`: move the equipped item back to the carried list. Returns 1 if it
/// was equipped.
fn unequip_item(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let item = ctx.params[1].as_object()?;
    let done = match object_param(world, ctx, 0) {
        Some(owner) => world.unequip_item_of(owner, item),
        None => false,
    };
    ctx.ret = Variable::Int(done as i32);
    Ok(())
}

/// `GetItemInEquipSlot(slot, owner, set)`: the item in the slot, or an invalid object. Slot 0 (the main hand) first
/// looks for the item in the natural weapon slot 13 and only then in slot 0 (verified: handler 0x669c70 builds the
/// key `(0xd, variant)` for slot 0 and the key `(slot, variant)` when that finds nothing), so a rat's bite is what
/// the scripts see in its "main hand". The variant is the weapon set (default -1, the set in use): the other set's
/// weapon slots read the items it holds (pass 693: the port ignored it, so the follower round's weapon-set kinds,
/// `rules_core` 0x24874, saw the weapon in hand in both sets and never queued the switch).
fn get_item_in_equip_slot(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let wanted = ctx.params[0].as_int()?.max(0) as u32;
    let set = ctx.params.get(2).map_or(Ok(-1), |p| p.as_int())?;
    let item = object_param(world, ctx, 1).and_then(|owner| {
        let other = set >= 0 && set != world.active_weapon_set_of(owner);
        let inventory = world.inventory_of(owner)?;
        if other && slot::WEAPON_SET.contains(&wanted) {
            return inventory.other_set.get(&wanted).copied();
        }
        let natural = (wanted == slot::MAIN_HAND)
            .then(|| inventory.equipped.get(&slot::BITE))
            .flatten();
        natural.or_else(|| inventory.equipped.get(&wanted)).copied()
    });
    ctx.ret = Variable::Object(item.unwrap_or(ObjectId::INVALID));
    Ok(())
}

/// `GetItemEquipSlot(item)` (0x665410): the slot the item is equipped in on its owner, or 255 if it is not
/// equipped.
fn get_item_equip_slot(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let slot = object_param(world, ctx, 0)
        .and_then(|item| {
            let owner = world.owner_of(item)?;
            world.equipped_slot(owner, item)
        })
        .map_or(255, |slot| slot as i32);
    ctx.ret = Variable::Int(slot);
    Ok(())
}

/// `GetItemPossessedBy(owner, tag)`: the first item with the tag the owner has, or invalid.
fn get_item_possessed_by(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let tag = ctx.params[1].as_str()?.to_string();
    let item = match object_param(world, ctx, 0) {
        Some(owner) => items_with_tag(world, owner, &tag).first().copied(),
        None => None,
    };
    ctx.ret = Variable::Object(item.unwrap_or(ObjectId::INVALID));
    Ok(())
}

/// `GetBaseItemType(item)`: the base item id of an item, or 0 for an item without a readable
/// blueprint.
fn get_base_item_type(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let base = match object_param(world, ctx, 0) {
        Some(id) => world.rules.items.get(&id).map_or(0, |i| i.base_item),
        None => 0,
    };
    ctx.ret = Variable::Int(base);
    Ok(())
}

// Stacks and item values.

/// The most the item's base item stacks to (`StackSize` of `bitm_base`, hash 0x39974122), or None for an object
/// that is not an item; Some(None) for an item whose base item has no row (no tables loaded).
fn max_stack_of(world: &World, item: ObjectId) -> Option<Option<i32>> {
    let record = world.rules.items.get(&item)?;
    Some(
        world
            .rules
            .tables
            .base_item(record.base_item)
            .map(|def| def.max_stack.max(1)),
    )
}

/// `GetItemStackSize(item)` (0x66a810): 0 for an object that is not an item; 1 for an item that cannot stack
/// (maximum 1, or it holds sub-items); otherwise the stack size (item+0x5f0).
fn get_item_stack_size(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let size = object_param(world, ctx, 0).map_or(0, |item| match max_stack_of(world, item) {
        None => 0,
        Some(Some(max)) if max <= 1 => 1,
        Some(_) => world.creation.items.get(&item).map_or(1, |info| info.stack),
    });
    ctx.ret = Variable::Int(size);
    Ok(())
}

/// `SetItemStackSize(item, size)` (0x66a8a0): only for an item that can stack. The size is clamped to
/// 0..=maximum; a changed size is stored, and a size of 0 or less destroys the item (virtual +0x198).
fn set_item_stack_size(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let size = ctx.params[1].as_int()?;
    let Some(item) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let Some(limit) = max_stack_of(world, item).filter(|max| max.is_none_or(|m| m > 1)) else {
        return Ok(());
    };
    let size = size.min(limit.unwrap_or(i32::MAX)).max(0);
    let current = world.creation.items.get(&item).map_or(1, |info| info.stack);
    if size != current {
        if let Some(info) = world.creation.items.get_mut(&item) {
            info.stack = size;
        }
        if size <= 0 {
            world.destroy_after(item, 0);
        }
    }
    Ok(())
}

/// `GetMaxItemStackSize(item)` (0x66a810 with id 299): 0 for an object that is not an item, 1 for an item
/// that cannot stack, otherwise the `StackSize` of its base item in `bitm_base`.
fn get_max_item_stack_size(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let max = object_param(world, ctx, 0).map_or(0, |item| {
        max_stack_of(world, item).map_or(0, |max| max.unwrap_or(1))
    });
    ctx.ret = Variable::Int(max);
    Ok(())
}

/// `GetItemAttackRating(item)` (0x65e230): the `CombatRating` column (hash 0xa2ce7725) of the item's base item
/// (item+0x464) in the base items sheet (M2DA 6); 0.0 for an object that is not an item or a base item with no row.
fn get_item_attack_rating(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let base = object_param(world, ctx, 0)
        .and_then(|item| world.rules.items.get(&item))
        .map(|record| record.base_item);
    let rating = base
        .and_then(|base| super::funcs_m2da::item_combat_rating(world, base))
        .unwrap_or(0.0);
    ctx.ret = Variable::Float(rating);
    Ok(())
}

/// Read the two inventory lists from a creature blueprint. The caller validates the UTC before
/// changing inventory, so a missing, malformed, or wrong-kind resource is distinguishable from an
/// empty list.
pub(crate) fn template_inventory(
    world: &World,
    template: &str,
) -> Option<Vec<crate::rules::stats::BlueprintItem>> {
    let ty = aurora::filetype::from_extension("utc")?;
    let data = world.resources.get(template_resref(template), ty).ok()?;
    let gff = Gff3::parse_expecting(&data, u32::from_be_bytes(*b"UTC ")).ok()?;
    crate::rules::stats::blueprint_gear(&gff).ok()
}

/// `LoadItemsFromTemplate(creature, template, flag)`: replace equipped gear. With a nonzero flag,
/// replace carried items from `ItemList`. The player uses the shared inventory, including its
/// normal coin and recipe admission, while other creatures use their own carried items.
fn load_items_from_template(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let template = ctx.params[1].as_str()?.to_string();
    let replace_carried = ctx.params[2].as_int()? != 0;
    let Some(owner) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    if !world
        .object(owner)
        .is_some_and(|o| o.object_type & crate::world::object_type::CREATURE != 0)
    {
        return Ok(());
    }
    let Some(gear) = template_inventory(world, &template) else {
        return Ok(());
    };
    // Load lazy blueprint gear before taking the removal snapshot. Otherwise the first new
    // item would initialize the old gear after it was meant to have been destroyed.
    if !world.ensure_creature(owner) {
        return Ok(());
    }
    let Some(at) = world.object(owner).map(|o| Placement {
        area: o.area,
        position: o.position,
        orientation: o.orientation,
    }) else {
        return Ok(());
    };
    let player = world.hero() == Some(owner);
    let mut old = world
        .inventory_of(owner)
        .map(|inventory| {
            inventory
                .equipped
                .values()
                .chain(inventory.other_set.values())
                .copied()
                .chain(
                    replace_carried
                        .then(|| inventory.carried.iter().copied())
                        .into_iter()
                        .flatten(),
                )
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if player && replace_carried {
        old.extend(
            world
                .backpack()
                .carried
                .iter()
                .copied()
                .filter(|&item| !super::funcs_query::is_plot_of(world, item)),
        );
    }
    for item in old {
        world.destroy_object(item);
    }
    let (equipped, items): (Vec<_>, Vec<_>) =
        gear.into_iter().partition(|entry| entry.slot.is_some());
    world.give_blueprint_gear(owner, equipped);
    if replace_carried {
        for entry in items {
            let item = world.new_item(&entry.resref, "", entry.stack, at);
            if player {
                world.take_into_backpack(item, owner);
            } else {
                world.give_item(owner, item);
            }
        }
    }
    Ok(())
}

/// The resref of a template name. The scripts pass the blueprint's file name (`default_player.utc`,
/// from sys_chargen's `CONST string`), and a resource is looked up by resref and type, so the
/// extension is dropped. Before this the lookup failed and the template gave nothing.
fn template_resref(template: &str) -> &str {
    [".utc", ".utp"]
        .iter()
        .find_map(|ext| {
            template
                .len()
                .checked_sub(ext.len())
                .filter(|&at| {
                    template.is_char_boundary(at) && template[at..].eq_ignore_ascii_case(ext)
                })
                .map(|at| &template[..at])
        })
        .unwrap_or(template)
}

/// `SetLocName(object, strref)`: set the object's localized name to a string reference.
fn set_loc_name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let strref = ctx.params[1].as_int()? as u32;
    if let Some(object) = object_param(world, ctx, 0).and_then(|id| world.object_mut(id)) {
        object.loc_name.str_ref = strref;
    }
    Ok(())
}

/// `GetNameStrref(object)`: the object's localized name string reference, -1 when it has none
/// or the object is missing.
fn get_name_strref(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let strref = object_param(world, ctx, 0)
        .and_then(|id| world.object(id))
        .map_or(0, |o| o.loc_name.str_ref as i32);
    ctx.ret = Variable::Int(strref);
    Ok(())
}

/// `SetAppearanceType(creature, appearance, preload)` (handler 0x674c80, read in round 97). The engine acts only for a
/// creature and an appearance of -1 or above 0 (anything else changes nothing and the call still succeeds). A row
/// above 0 with a non-zero third argument first loads the row's resources (0x747b40). When the row differs from the
/// word at +0x58 of the creature's appearance component (+0x7b0), the model is built again with the new row
/// (0x748a40); -1 builds it again with the row the component saved (+0x5a), the creature's own appearance. The port
/// records the row (GetAppearanceType reads it back, -1 forgets it), and the play view builds the creature's model
/// again from [`World::appearance_override`] (`Play::rebuild_party`).
fn set_appearance_type(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let appearance = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        if world
            .object(id)
            .is_some_and(|o| o.object_type & crate::world::object_type::CREATURE != 0)
        {
            match appearance {
                -1 => {
                    world.creation.appearance.remove(&id);
                }
                row if row > 0 => {
                    world.creation.appearance.insert(id, row);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// `SetPlaceableHealth(placeable, health)` (0x65a250): virtual +0x124 of the object's data component with the
/// health sign-extended from 16 bits and 1. The port records it; GetHealth reads it back for a placeable.
fn set_placeable_health(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let health = ctx.params[1].as_int()? as i16 as i32;
    if let Some(id) = object_param(world, ctx, 0) {
        world.creation.placeable_health.insert(id, health);
    }
    Ok(())
}

/// `SetCreatureIsGhost(creature, flag)`: record whether the creature is a ghost. Nothing reads
/// it yet.
fn set_creature_is_ghost(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ghost = ctx.params[1].as_int()? != 0;
    if let Some(id) = object_param(world, ctx, 0) {
        if ghost {
            world.creation.ghosts.insert(id);
        } else {
            world.creation.ghosts.remove(&id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod real_data {
    use std::path::PathBuf;
    use std::sync::Arc;

    use aurora::dao::index_dao_with_names;
    use nwscript::{ObjectId, Variable};

    use crate::rules::items::slot;
    use crate::script::host::testing::invoke;
    use crate::script::host::DaHost;
    use crate::spawn::Placement;
    use crate::world::{object_type, World};

    /// The creature property Regeneration_Stamina_Combat (`properties` row 30).
    const STAMINA_REGEN: i32 = 30;

    fn call(world: &mut World, name: &str, args: Vec<Variable>) -> Variable {
        let mut h = DaHost::dao(world);
        invoke(&mut h, name, args)
    }

    /// Pass 704, real data: the Alienage gate (`cli600ip_closed_gate`, UTP `Health` 150) answers GetHealth 150 before any
    /// SetPlaceableHealth (the attackers' AI reads it, and -1 read as "gate down"), a blow lowers it, and enough blows
    /// bring it to 0 with a DEATH event. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_alienage_gate_has_its_blueprint_health_and_falls_to_blows() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        let gate = world
            .spawn(
                object_type::PLACEABLE,
                "cli600ip_closed_gate",
                "",
                Placement::default(),
            )
            .expect("gate blueprint");
        let attacker = world.create_fake_pc();
        let gate_v = Variable::Object(gate);
        assert_eq!(
            call(&mut world, "GetHealth", vec![gate_v.clone()]),
            Variable::Int(150)
        );
        assert!(!world.damage_placeable(gate, 100.0, attacker));
        assert_eq!(
            call(&mut world, "GetHealth", vec![gate_v.clone()]),
            Variable::Int(50)
        );
        assert!(
            world.damage_placeable(gate, 60.0, attacker),
            "the last blow brings it down"
        );
        assert_eq!(
            call(&mut world, "GetHealth", vec![gate_v]),
            Variable::Int(0)
        );
    }

    /// Pass 734, real data: the night's fire target (UTP `Health` 1, `Plot` 0) is a scripted target, not a thing to break:
    /// a blow does nothing, unlike the gate's 150. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_fire_target_of_the_siege_night_takes_no_blow() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        let target = world
            .spawn(
                object_type::PLACEABLE,
                "arl101ip_fire_target",
                "",
                Placement::default(),
            )
            .expect("fire target blueprint");
        let attacker = world.create_fake_pc();
        assert_eq!(world.placeable_health(target), Some(1));
        assert!(!world.damage_placeable(target, 50.0, attacker));
        assert_eq!(world.placeable_health(target), Some(1));
    }

    /// Real data: equip/unequip and creature-template replacement through the routines. A chest's
    /// stock is initialized through first use, not the creature-only template routine. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn install_items_are_made_equipped_and_loaded_from_templates() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));

        let creature = world
            .spawn(
                object_type::CREATURE,
                "gen00fl_alistair",
                "",
                Placement::default(),
            )
            .expect("creature blueprint");
        let before = world.creature_property(creature, STAMINA_REGEN, 0);
        let original_equipment = world.equipment_of(creature);

        // A longsword, medium armour (BaseItem 10, chest, with a stamina regeneration property
        // of 0.25 a power at power 10) and a ring.
        let sword = world
            .create_item(creature, "gen_im_wep_mel_lsw_war", "", 1)
            .expect("sword");
        let armour = world
            .create_item(creature, "bdc140im_everd_armor", "", 1)
            .expect("armour");
        let ring = world
            .create_item(creature, "gen_im_acc_rng_ali", "", 1)
            .expect("ring");
        for item in [sword, armour, ring] {
            let base = world.rules.items[&item].base_item;
            assert!(
                world.rules.tables.base_item(base).is_some(),
                "base item {base} is in bitm_base"
            );
        }

        let me = Variable::Object(creature);
        let with = |item: ObjectId, s: u32| {
            vec![me.clone(), Variable::Object(item), Variable::Int(s as i32)]
        };
        assert_eq!(
            call(&mut world, "EquipItem", with(sword, slot::CHEST)),
            Variable::Int(0),
            "a longsword does not fit the chest"
        );
        assert_eq!(
            call(&mut world, "EquipItem", with(sword, slot::MAIN_HAND)),
            Variable::Int(1)
        );
        assert_eq!(
            call(&mut world, "EquipItem", with(armour, slot::CHEST)),
            Variable::Int(1)
        );
        assert_eq!(
            call(&mut world, "EquipItem", with(ring, slot::RING1)),
            Variable::Int(1)
        );

        let resrefs: Vec<String> = world
            .equipment_of(creature)
            .into_iter()
            .map(|e| e.template_resref)
            .collect();
        // Alistair's blueprint wears a shield, boots and gloves from the start (slots 1, 6, 7); the
        // sword, armour and ring replace the items in slots 0, 4 and 9.
        assert_eq!(
            resrefs,
            vec![
                "gen_im_wep_mel_lsw_war",
                "gen_im_arm_shd_kit_tmp",
                "bdc140im_everd_armor",
                "gen_im_arm_bot_med_spl",
                "gen_im_arm_glv_med_spl",
                "gen_im_acc_rng_ali"
            ],
            "the equip list, in slot order, for creature_model"
        );

        let worn = world.creature_property(creature, STAMINA_REGEN, 0);
        assert!(
            (worn - before - 2.5).abs() < 1e-3,
            "the armour adds 0.25 x power 10 (decoded from PropertyID 6074): {before} -> {worn}"
        );
        assert_eq!(
            call(
                &mut world,
                "UnequipItem",
                vec![me.clone(), Variable::Object(armour)]
            ),
            Variable::Int(1)
        );
        assert!((world.creature_property(creature, STAMINA_REGEN, 0) - before).abs() < 1e-3);

        call(
            &mut world,
            "LoadItemsFromTemplate",
            vec![
                me.clone(),
                Variable::String("gen00fl_alistair.utc".into()),
                Variable::Int(0),
            ],
        );
        assert_eq!(world.equipment_of(creature), original_equipment);
        assert!(!world.contains(sword));
        assert!(!world.contains(ring));
        assert!(
            world.contains(armour),
            "zero flag preserves unequipped carried armour"
        );

        // A chest whose template lists four items, the first a stack of 269 copper.
        let chest = world
            .spawn(
                object_type::PLACEABLE,
                "arl130ip_chest_iron",
                "",
                Placement::default(),
            )
            .expect("chest blueprint");
        let chest_before = world.inventory_of(chest).cloned();
        call(
            &mut world,
            "LoadItemsFromTemplate",
            vec![
                Variable::Object(chest),
                Variable::String("arl130ip_chest_iron".into()),
                Variable::Int(0),
            ],
        );
        assert_eq!(world.inventory_of(chest).cloned(), chest_before);
        world.open_container(chest);
        let contents = world
            .inventory_of(chest)
            .expect("chest contents")
            .carried
            .clone();
        assert_eq!(contents.len(), 4, "the template's ItemList");
        let copper = contents[0];
        assert_eq!(
            call(
                &mut world,
                "GetItemStackSize",
                vec![Variable::Object(copper)]
            ),
            Variable::Int(269)
        );
        let max = call(
            &mut world,
            "GetMaxItemStackSize",
            vec![Variable::Object(copper)],
        );
        assert!(
            matches!(max, Variable::Int(n) if n >= 269),
            "copper stacks past 269: {max:?}"
        );
        eprintln!(
            "stamina regen {before} -> {worn} -> {}; equipped {:?}; chest holds {} items, copper max {max:?}",
            world.creature_property(creature, STAMINA_REGEN, 0),
            resrefs,
            contents.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use aurora::gff3::Gff3Writer;
    use aurora::hash::HashAlgo;
    use aurora::resman::{ArchiveEntry, ArchiveSource, ResMan};

    use super::*;
    use crate::rules::items::{slot, BaseItemDef};
    use crate::script::host::testing::invoke;
    use crate::world::{object_type, Object};

    /// Pass 662 sweep of the install's scripts: the literal `Event(n)` numbers (routine 106), the literal resrefs of
    /// `CreateItemOnObject` (212) that name copper, and every script that holds an ammunition or copper resref as a
    /// string constant. Findings (pass 662, 1872 scripts): see gaps/features.md rows "Locks and keys", "Money" and
    /// "Ranged weapons and ammunition".
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_scripts_event_numbers_copper_and_ammunition() {
        use nwscript::{decode, Constant, Ncs, Opcode, Operands, ENTRY_OFFSET};
        use std::collections::BTreeMap;
        let mut events = BTreeMap::<i32, Vec<String>>::new();
        let mut copper_creates = Vec::<String>::new();
        let mut ammo_strings = BTreeMap::<String, Vec<String>>::new();
        // The scripts that call these routines: money (406 AddCreatureMoney, 408 GetCreatureMoney, 409
        // SetCreatureMoney), the trap difficulties (411, 413) and SetTrapDetected (416).
        let mut callers = BTreeMap::<u16, std::collections::BTreeSet<String>>::new();
        let Some(count) = crate::plot::install::each_resource("ncs", |name, data| {
            let Ok(ncs) = data
                .map_err(|_| ())
                .and_then(|d| Ncs::parse(&d).map_err(|_| ()))
            else {
                return;
            };
            let code = ncs.code();
            let mut pc = ENTRY_OFFSET;
            let mut last_int = None;
            let mut last_str: Option<String> = None;
            while pc < code.len() {
                let Ok(ins) = decode(code, pc) else { break };
                pc += ins.len;
                match (&ins.opcode, &ins.operands) {
                    (Opcode::Const, Operands::Constant(Constant::Int(v))) => last_int = Some(*v),
                    (Opcode::Const, Operands::Constant(Constant::String(text))) => {
                        let lower = text.to_ascii_lowercase();
                        if lower.contains("copper")
                            || lower.contains("arrow")
                            || lower.contains("_amm_")
                            || lower.contains("staff_proj")
                            || lower.contains("bolt")
                        {
                            ammo_strings
                                .entry(lower.clone())
                                .or_default()
                                .push(name.to_string());
                        }
                        last_str = Some(lower);
                    }
                    (
                        Opcode::Action,
                        Operands::Action {
                            routine: r @ (406 | 408 | 409 | 411 | 413 | 416),
                            ..
                        },
                    ) => {
                        callers.entry(*r).or_default().insert(name.to_string());
                    }
                    (Opcode::Action, Operands::Action { routine: 106, .. }) => {
                        if let Some(v) = last_int {
                            events.entry(v).or_default().push(name.to_string());
                        }
                    }
                    (Opcode::Action, Operands::Action { routine: 212, .. })
                        if last_str.as_deref().is_some_and(|s| s.contains("copper")) =>
                    {
                        copper_creates.push(name.to_string());
                    }
                    _ => {}
                }
            }
        }) else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        println!("{count} scripts");
        for n in [13, 22, 23] {
            println!("Event({n}) literal in: {:?}", events.get(&n));
        }
        println!(
            "event numbers seen: {:?}",
            events.keys().collect::<Vec<_>>()
        );
        println!("CreateItemOnObject of a copper literal: {copper_creates:?}");
        for (routine, scripts) in &callers {
            println!("routine {routine} called by {scripts:?}");
        }
        for (text, scripts) in &ammo_strings {
            println!(
                "string {text:?}: {} scripts {:?}",
                scripts.len(),
                &scripts[..scripts.len().min(5)]
            );
        }
    }

    struct Memory(Vec<(String, u16, Vec<u8>)>);

    impl ArchiveSource for Memory {
        fn entries(&self) -> Vec<ArchiveEntry> {
            self.0
                .iter()
                .enumerate()
                .map(|(index, (name, ty, _))| ArchiveEntry {
                    name: Some(name.clone()),
                    type_id: *ty,
                    hash: None,
                    index,
                })
                .collect()
        }
        fn read(&self, index: usize) -> aurora::Result<Vec<u8>> {
            Ok(self.0[index].2.clone())
        }
    }

    fn utc(item: &str, worn: &str) -> Vec<u8> {
        let mut writer =
            Gff3Writer::new(u32::from_be_bytes(*b"UTC "), u32::from_be_bytes(*b"V3.2"));
        let top = writer.top();
        let items = top.add_list("ItemList");
        let entry = items.add_struct(0);
        entry.add_exostring("TemplateResRef", item);
        entry.add_sint32("StackSize", 4);
        let equipped = top.add_list("Equip_ItemList");
        let entry = equipped.add_struct(slot::MAIN_HAND);
        entry.add_exostring("TemplateResRef", worn);
        entry.add_sint32("StackSize", 1);
        writer.to_bytes()
    }

    fn inventory_world(blueprint: (&str, &str, Vec<u8>)) -> World {
        let mut resources = ResMan::new(HashAlgo::Fnv64);
        let (name, ext, data) = blueprint;
        resources.add_archive(
            Arc::new(Memory(vec![(
                name.to_string(),
                aurora::filetype::from_extension(ext).unwrap(),
                data,
            )])),
            1,
        );
        World::new(Arc::new(resources))
    }

    fn load_template(world: &mut World, owner: ObjectId, template: &str, flag: i32) {
        let mut host = DaHost::dao(world);
        invoke(
            &mut host,
            "LoadItemsFromTemplate",
            vec![
                Variable::Object(owner),
                Variable::String(template.into()),
                Variable::Int(flag),
            ],
        );
    }

    fn remove_by_tag(world: &mut World, owner: ObjectId, tag: &str, count: i32) {
        let mut host = DaHost::dao(world);
        invoke(
            &mut host,
            "RemoveItemsByTag",
            vec![
                Variable::Object(owner),
                Variable::String(tag.into()),
                Variable::Int(count),
            ],
        );
    }

    #[test]
    fn a_bodybag_decays_after_its_delay() {
        let mut world = inventory_world(("none", "uti", Vec::new()));
        let bag = world.insert(Object::new(object_type::PLACEABLE, "bag"));
        let mut host = DaHost::dao(&mut world);
        invoke(
            &mut host,
            "SetBodybagDecayDelay",
            vec![Variable::Object(bag), Variable::Int(3000)],
        );
        world.tick(2.0);
        assert!(world.contains(bag), "not yet at 2 s");
        world.tick(1.5);
        assert!(!world.contains(bag), "gone after 3 s");
    }

    fn tagged_stack(world: &mut World, owner: ObjectId, tag: &str, stack: i32) -> ObjectId {
        let item = world.create_item(owner, "thing", tag, stack).unwrap();
        world.creation.items.get_mut(&item).unwrap().stack = stack;
        item
    }

    /// 0x6660c0 -> holder +8 (0x6b3410): with the default count (-1, all) only the carried list (creature+0xbf0)
    /// is emptied; the second container (the equipped list, +0xbe0) is asked only for what the first could not
    /// give of a positive count. A worn item with the tag stays.
    #[test]
    fn removing_by_tag_with_the_default_count_leaves_the_worn_items() {
        let mut world = inventory_world(("none", "utc", vec![0]));
        let owner = world.create_fake_pc();
        let carried = tagged_stack(&mut world, owner, "key", 1);
        let worn = tagged_stack(&mut world, owner, "key", 1);
        world.equip_carried_item(owner, worn, slot::MAIN_HAND);
        remove_by_tag(&mut world, owner, "key", -1);
        assert!(!world.contains(carried));
        assert!(world.contains(worn));
    }

    /// Pass 662: a script's `CreateItemOnObject` of copper on a party member is party gold (the add `0x740950` of a
    /// base item 17); on a container it stays an item.
    #[test]
    fn copper_created_on_a_party_member_is_gold_and_on_a_chest_an_item() {
        let uti = {
            let mut writer =
                Gff3Writer::new(u32::from_be_bytes(*b"UTI "), u32::from_be_bytes(*b"V3.2"));
            writer
                .top()
                .add_sint32("BaseItem", World::CURRENCY_BASE_ITEM);
            writer.to_bytes()
        };
        let mut world = inventory_world(("gen_im_copper", "uti", uti));
        let hero = world.create_fake_pc();
        world.join_party(hero);
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let create = |world: &mut World, owner: ObjectId| {
            let mut host = DaHost::dao(world);
            invoke(
                &mut host,
                "CreateItemOnObject",
                vec![
                    Variable::String("gen_im_copper".into()),
                    Variable::Object(owner),
                    Variable::Int(300),
                    Variable::String(String::new()),
                    Variable::Int(0),
                    Variable::Int(1),
                ],
            )
        };
        let pile = create(&mut world, chest);
        assert!(
            matches!(pile, Variable::Object(id) if world.contains(id)),
            "a chest keeps the pile"
        );
        assert_eq!(world.party_gold(), 0);
        create(&mut world, hero);
        assert_eq!(world.party_gold(), 300);
        assert_eq!(world.inventory_of(hero).map_or(0, |i| i.all().count()), 0);
    }

    /// Pass 685: a script that makes the first item on a container finds its `ItemList` already in it (the exe loads the
    /// list with the object, `0x750370`), so the stock is not lost to the script's item.
    #[test]
    fn an_item_a_script_makes_first_on_a_chest_does_not_cost_it_its_item_list() {
        let utp = {
            let mut writer =
                Gff3Writer::new(u32::from_be_bytes(*b"UTP "), u32::from_be_bytes(*b"V3.2"));
            let top = writer.top();
            top.add_exostring("Tag", "chest_tag");
            let stock = top.add_list("ItemList").add_struct(0);
            stock.add_exostring("TemplateResRef", "gen_im_stock");
            stock.add_sint32("StackSize", 1);
            writer.to_bytes()
        };
        let mut world = inventory_world(("chest", "utp", utp));
        let chest = world
            .spawn(
                object_type::PLACEABLE,
                "chest",
                "",
                crate::spawn::Placement::default(),
            )
            .expect("chest");
        let made = {
            let mut host = DaHost::dao(&mut world);
            invoke(
                &mut host,
                "CreateItemOnObject",
                vec![
                    Variable::String("gen_im_scripted".into()),
                    Variable::Object(chest),
                    Variable::Int(1),
                    Variable::String(String::new()),
                    Variable::Int(0),
                    Variable::Int(1),
                ],
            )
        };
        assert!(matches!(made, Variable::Object(id) if world.contains(id)));
        world.open_container(chest);
        let held: Vec<String> = world
            .inventory_of(chest)
            .expect("the chest's contents")
            .all()
            .filter_map(|i| world.object(i).map(|o| o.resref.clone()))
            .collect();
        assert_eq!(held.len(), 2, "the stock and the script's item: {held:?}");
        assert!(held.contains(&"gen_im_stock".to_string()), "{held:?}");
    }

    /// 0x7615f0 (CountItemsByTag) adds the stack size of a stackable item, not 1.
    #[test]
    fn counting_by_tag_counts_stack_units() {
        let mut world = inventory_world(("none", "utc", vec![0]));
        let owner = world.create_fake_pc();
        tagged_stack(&mut world, owner, "arrow", 5);
        tagged_stack(&mut world, owner, "arrow", 3);
        tagged_stack(&mut world, owner, "other", 9);
        let mut host = DaHost::dao(&mut world);
        let count = invoke(
            &mut host,
            "CountItemsByTag",
            vec![Variable::Object(owner), Variable::String("arrow".into())],
        );
        assert_eq!(count, Variable::Int(8));
    }

    /// The count is in stack units (0x761b30 adds the units each removal took): a stack of 5 asked for 2 loses 2
    /// units and stays, one asked for all of them goes.
    #[test]
    fn removing_by_tag_counts_stack_units_and_splits_a_stack() {
        let mut world = inventory_world(("none", "utc", vec![0]));
        let owner = world.create_fake_pc();
        let stack = tagged_stack(&mut world, owner, "arrow", 5);
        remove_by_tag(&mut world, owner, "arrow", 2);
        assert!(world.contains(stack));
        assert_eq!(world.creation.items[&stack].stack, 3);
        remove_by_tag(&mut world, owner, "arrow", 3);
        assert!(!world.contains(stack));
    }

    /// The units run through the stacks in list order: 5 units take the first stack of 3 and 2 of the next 4.
    #[test]
    fn removing_by_tag_runs_over_several_stacks_in_order() {
        let mut world = inventory_world(("none", "utc", vec![0]));
        let owner = world.create_fake_pc();
        let first = tagged_stack(&mut world, owner, "arrow", 3);
        let second = tagged_stack(&mut world, owner, "arrow", 4);
        remove_by_tag(&mut world, owner, "arrow", 5);
        assert!(!world.contains(first));
        assert_eq!(world.creation.items[&second].stack, 2);
    }

    /// A positive count the carried list could not fill goes on to the equipped list (the `iStack_a8 < count` test
    /// in 0x6b3410).
    #[test]
    fn removing_by_tag_goes_on_to_the_worn_items_for_the_rest_of_a_count() {
        let mut world = inventory_world(("none", "utc", vec![0]));
        let owner = world.create_fake_pc();
        let carried = tagged_stack(&mut world, owner, "key", 1);
        let worn = tagged_stack(&mut world, owner, "key", 1);
        world.equip_carried_item(owner, worn, slot::MAIN_HAND);
        remove_by_tag(&mut world, owner, "key", 1);
        assert!(!world.contains(carried));
        assert!(world.contains(worn));
        remove_by_tag(&mut world, owner, "key", 1);
        assert!(!world.contains(worn));
    }

    /// 0x761b30 loops while `removed < count` (or the count is -1): a count of 0 or below -1 takes nothing.
    #[test]
    fn removing_by_tag_with_a_count_of_zero_takes_nothing() {
        let mut world = inventory_world(("none", "utc", vec![0]));
        let owner = world.create_fake_pc();
        let carried = tagged_stack(&mut world, owner, "key", 1);
        remove_by_tag(&mut world, owner, "key", 0);
        remove_by_tag(&mut world, owner, "key", -2);
        assert!(world.contains(carried));
    }

    #[test]
    fn a_loaded_template_puts_two_main_hand_weapons_in_their_authored_sets() {
        let mut utc = Gff3Writer::new(u32::from_be_bytes(*b"UTC "), u32::from_be_bytes(*b"V3.2"));
        let gear = utc.top().add_list("Equip_ItemList");
        for (name, set) in [("bow", 1), ("sword", 0)] {
            let entry = gear.add_struct(slot::MAIN_HAND);
            entry.add_exostring("TemplateResRef", name);
            entry.add_sint32("SetNumber", set);
        }
        let mut world = inventory_world(("gear", "utc", utc.to_bytes()));
        let owner = world.create_fake_pc();
        load_template(&mut world, owner, "gear", 1);
        let inv = world.inventory_of(owner).unwrap();
        assert_eq!(
            world.object(inv.equipped[&slot::MAIN_HAND]).unwrap().resref,
            "sword"
        );
        assert_eq!(
            world
                .object(inv.other_set[&slot::MAIN_HAND])
                .unwrap()
                .resref,
            "bow"
        );
        assert!(inv.carried.is_empty());
    }

    #[test]
    fn load_items_true_replaces_equipped_carried_and_other_set_items() {
        let mut world = inventory_world(("gear", "utc", utc("potion", "template_sword")));
        let owner = world.create_fake_pc();
        let worn = world.create_item(owner, "old_worn", "", 1).unwrap();
        world.equip_carried_item(owner, worn, slot::MAIN_HAND);
        let carried = world.create_item(owner, "old_carried", "", 1).unwrap();
        let stowed = world.create_item(owner, "old_stowed", "", 1).unwrap();
        assert!(world.stow_in_other_set(owner, stowed, slot::MAIN_HAND));
        load_template(&mut world, owner, "gear.utc", 1);
        for old in [worn, carried, stowed] {
            assert!(!world.contains(old));
        }
        let inventory = &world.rules.creatures[&owner].inventory;
        let new_worn = inventory.equipped[&slot::MAIN_HAND];
        assert_eq!(world.object(new_worn).unwrap().resref, "template_sword");
        assert_eq!(inventory.carried.len(), 1);
        let potion = inventory.carried[0];
        assert_eq!(world.object(potion).unwrap().resref, "potion");
        assert_eq!(world.creation.items[&potion].stack, 4);
    }

    #[test]
    fn load_items_false_replaces_worn_but_preserves_carried_and_skips_item_list() {
        let mut world = inventory_world(("gear", "utc", utc("potion", "template_sword")));
        let owner = world.create_fake_pc();
        let worn = world.create_item(owner, "old_worn", "", 1).unwrap();
        world.equip_carried_item(owner, worn, slot::MAIN_HAND);
        let carried = world.create_item(owner, "old_carried", "", 1).unwrap();
        load_template(&mut world, owner, "gear", 0);
        assert!(!world.contains(worn));
        let inventory = &world.rules.creatures[&owner].inventory;
        assert_eq!(inventory.carried, vec![carried]);
        assert_eq!(
            world
                .object(inventory.equipped[&slot::MAIN_HAND])
                .unwrap()
                .resref,
            "template_sword"
        );
    }

    #[test]
    fn invalid_or_noncreature_template_leaves_inventory_untouched_and_backpack_is_shared() {
        let mut world = inventory_world(("placeable", "utp", vec![0]));
        let owner = world.create_fake_pc();
        let held = world.create_item(owner, "held", "", 1).unwrap();
        let shared = world.create_item(owner, "shared", "", 1).unwrap();
        world.put_in_backpack(shared);
        load_template(&mut world, owner, "missing", 1);
        load_template(&mut world, owner, "placeable", 1);
        assert!(world.contains(held));
        assert!(world.contains(shared));
        assert!(world.in_backpack(shared));
        let placeable = object(&mut world, object_type::PLACEABLE, "box");
        load_template(&mut world, placeable, "placeable", 1);
        assert!(world.contains(held));
        assert!(world.contains(shared));
    }

    #[test]
    fn valid_template_preserves_shared_backpack_and_ignores_a_noncreature_owner() {
        let mut world = inventory_world(("gear", "utc", utc("potion", "template_sword")));
        let owner = world.create_fake_pc();
        let held = world.create_item(owner, "old_carried", "", 1).unwrap();
        let shared = world.create_item(owner, "shared", "", 1).unwrap();
        assert!(world.put_in_backpack(shared));
        let placeable = object(&mut world, object_type::PLACEABLE, "box");
        let chest_item = world.create_item(placeable, "chest_item", "", 1).unwrap();
        load_template(&mut world, placeable, "gear", 1);
        assert_eq!(
            world.inventory_of(placeable).unwrap().carried,
            vec![chest_item]
        );
        assert!(world.contains(chest_item));
        load_template(&mut world, owner, "gear", 1);
        assert!(!world.contains(held));
        assert!(world.contains(shared));
        assert!(world.in_backpack(shared));
        assert!(world.contains(chest_item));
    }

    #[test]
    fn lazy_creature_gear_is_initialized_before_replacing_the_template() {
        let mut world = inventory_world(("gear", "utc", utc("potion", "template_sword")));
        let owner = object(&mut world, object_type::CREATURE, "lazy_owner");
        world.object_mut(owner).unwrap().resref = "gear".into();
        assert!(!world.rules.creatures.contains_key(&owner));
        load_template(&mut world, owner, "gear", 1);
        let inventory = world.inventory_of(owner).unwrap();
        assert_eq!(inventory.equipped.len(), 1);
        assert_eq!(inventory.carried.len(), 1);
        assert_eq!(world.creation.items[&inventory.carried[0]].stack, 4);
    }

    fn object(world: &mut World, ty: u32, tag: &str) -> ObjectId {
        world.insert(Object::new(ty, tag))
    }

    /// SetAppearanceType acts for a creature and a row of -1 or above 0 (0x674c80): a row is recorded, -1 forgets the
    /// recorded one (the creature's own appearance is built again), 0 and a placeable change nothing.
    #[test]
    fn set_appearance_type_records_a_creatures_row_and_minus_one_forgets_it() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let chest = object(&mut world, object_type::PLACEABLE, "chest");
        assert_eq!(world.appearance_override(pc), None);
        let set = |world: &mut World, who: ObjectId, row: i32| {
            let mut h = DaHost::dao(world);
            invoke(
                &mut h,
                "SetAppearanceType",
                vec![Variable::Object(who), Variable::Int(row), Variable::Int(0)],
            );
        };
        set(&mut world, pc, 37);
        assert_eq!(world.appearance_override(pc), Some(37));
        set(&mut world, pc, 0);
        assert_eq!(world.appearance_override(pc), Some(37));
        set(&mut world, pc, 15);
        assert_eq!(world.appearance_override(pc), Some(15));
        set(&mut world, pc, -1);
        assert_eq!(world.appearance_override(pc), None);
        set(&mut world, chest, 12);
        assert_eq!(world.appearance_override(chest), None);
    }

    #[test]
    fn placeable_health_is_stored_as_a_short_and_read_back_by_get_health() {
        let mut world = crate::world::test_world();
        let chest = object(&mut world, object_type::PLACEABLE, "chest");
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetHealth", vec![Variable::Object(chest)]),
            Variable::Int(-1)
        );
        for (set, read) in [(25, 25), (70_000, 4_464), (-3, -3)] {
            invoke(
                &mut h,
                "SetPlaceableHealth",
                vec![Variable::Object(chest), Variable::Int(set)],
            );
            assert_eq!(
                invoke(&mut h, "GetHealth", vec![Variable::Object(chest)]),
                Variable::Int(read)
            );
        }
    }

    #[test]
    fn equip_and_unequip_go_through_the_base_item_slots() {
        let mut world = crate::world::test_world();
        let creature = object(&mut world, object_type::CREATURE, "c");
        let sword = world
            .create_item(creature, "sword", "sword_tag", 1)
            .unwrap();
        // A one-handed weapon: the main hand only.
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::MAIN_HAND,
                ..Default::default()
            },
        );
        let mut h = DaHost::dao(&mut world);
        let equip = |h: &mut DaHost<'_>, s: u32| {
            invoke(
                h,
                "EquipItem",
                vec![
                    Variable::Object(creature),
                    Variable::Object(sword),
                    Variable::Int(s as i32),
                ],
            )
        };
        assert_eq!(
            equip(&mut h, slot::CHEST),
            Variable::Int(0),
            "not in the chest"
        );
        assert_eq!(equip(&mut h, slot::MAIN_HAND), Variable::Int(1));
        assert_eq!(
            invoke(&mut h, "GetItemEquipSlot", vec![Variable::Object(sword)]),
            Variable::Int(slot::MAIN_HAND as i32)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetItemInEquipSlot",
                vec![
                    Variable::Int(slot::MAIN_HAND as i32),
                    Variable::Object(creature)
                ]
            ),
            Variable::Object(sword)
        );
        let unequip = |h: &mut DaHost<'_>| {
            invoke(
                h,
                "UnequipItem",
                vec![Variable::Object(creature), Variable::Object(sword)],
            )
        };
        assert_eq!(unequip(&mut h), Variable::Int(1));
        assert_eq!(unequip(&mut h), Variable::Int(0), "already carried");
        assert_eq!(
            invoke(&mut h, "GetItemEquipSlot", vec![Variable::Object(sword)]),
            Variable::Int(255)
        );
    }

    #[test]
    fn equipping_from_the_backpack_returns_displaced_party_gear_to_the_backpack() {
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let previous = world.create_item(hero, "previous", "", 1).unwrap();
        let replacement = world.create_item(hero, "replacement", "", 1).unwrap();
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::MAIN_HAND,
                ..Default::default()
            },
        );
        assert!(world.equip_carried_item(hero, previous, slot::MAIN_HAND));
        assert!(world.put_in_backpack(replacement));

        let result = invoke(
            &mut DaHost::dao(&mut world),
            "EquipItem",
            vec![
                Variable::Object(hero),
                Variable::Object(replacement),
                Variable::Int(255),
            ],
        );

        assert_eq!(result, Variable::Int(1));
        assert_eq!(
            world.equipped_of(hero),
            vec![(slot::MAIN_HAND, replacement)]
        );
        assert_eq!(world.backpack().carried, vec![previous]);
        assert!(world.inventory_of(hero).unwrap().carried.is_empty());
    }

    /// The third argument of `GetItemInEquipSlot` is the weapon set: the other set's main hand is the item stowed there.
    #[test]
    fn the_equip_slot_query_reads_the_other_weapon_set() {
        let mut world = crate::world::test_world();
        let creature = object(&mut world, object_type::CREATURE, "c");
        let sword = world.create_item(creature, "sword", "sword", 1).unwrap();
        let bow = world.create_item(creature, "bow", "bow", 1).unwrap();
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::MAIN_HAND,
                ..Default::default()
            },
        );
        assert!(world.equip_carried_item(creature, sword, slot::MAIN_HAND));
        assert!(world.equip_carried_item_in_set(creature, bow, slot::MAIN_HAND, 1));
        let mut h = DaHost::dao(&mut world);
        let mut main_hand = |set: i32| {
            invoke(
                &mut h,
                "GetItemInEquipSlot",
                vec![
                    Variable::Int(slot::MAIN_HAND as i32),
                    Variable::Object(creature),
                    Variable::Int(set),
                ],
            )
        };
        assert_eq!(main_hand(-1), Variable::Object(sword), "the set in use");
        assert_eq!(main_hand(0), Variable::Object(sword));
        assert_eq!(main_hand(1), Variable::Object(bow));
    }

    #[test]
    fn the_main_hand_slot_reads_the_natural_weapon_first() {
        let mut world = crate::world::test_world();
        let creature = object(&mut world, object_type::CREATURE, "c");
        let bite = world.create_item(creature, "bite", "bite_tag", 1).unwrap();
        let sword = world
            .create_item(creature, "sword", "sword_tag", 1)
            .unwrap();
        // The creature weapon rows allow the natural weapon slot only (EquippableSlots 8192).
        world.rules.items.get_mut(&bite).unwrap().base_item = 56;
        world.rules.tables.base_items.insert(
            56,
            BaseItemDef {
                id: 56,
                equippable_slots: 1 << slot::BITE,
                ..Default::default()
            },
        );
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::MAIN_HAND,
                ..Default::default()
            },
        );
        let equip = |world: &mut World, item: ObjectId, s: u32| {
            let mut h = DaHost::dao(world);
            invoke(
                &mut h,
                "EquipItem",
                vec![
                    Variable::Object(creature),
                    Variable::Object(item),
                    Variable::Int(s as i32),
                ],
            )
        };
        let in_slot = |world: &mut World, s: u32| {
            let mut h = DaHost::dao(world);
            invoke(
                &mut h,
                "GetItemInEquipSlot",
                vec![Variable::Int(s as i32), Variable::Object(creature)],
            )
        };
        assert_eq!(equip(&mut world, bite, slot::BITE), Variable::Int(1));
        assert_eq!(
            equip(&mut world, bite, slot::MAIN_HAND),
            Variable::Int(0),
            "the bite does not fit the main hand"
        );
        assert_eq!(in_slot(&mut world, slot::MAIN_HAND), Variable::Object(bite));
        assert_eq!(equip(&mut world, sword, slot::MAIN_HAND), Variable::Int(1));
        // Slot 0 still answers with the bite: the natural weapon key is looked up first.
        assert_eq!(in_slot(&mut world, slot::MAIN_HAND), Variable::Object(bite));
        assert_eq!(in_slot(&mut world, slot::BITE), Variable::Object(bite));
        assert_eq!(world.rules.weapon_item(creature, 1), Some(bite));
        assert_eq!(world.rules.weapon_item(creature, 0), None);
    }

    #[test]
    fn equip_item_without_a_slot_uses_the_first_slot_the_item_fits() {
        let mut world = crate::world::test_world();
        let creature = object(&mut world, object_type::CREATURE, "c");
        let boots = world
            .create_item(creature, "boots", "boots_tag", 1)
            .unwrap();
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::BOOTS,
                ..Default::default()
            },
        );
        let mut h = DaHost::dao(&mut world);
        // The table default for the slot is 255.
        assert_eq!(
            invoke(
                &mut h,
                "EquipItem",
                vec![
                    Variable::Object(creature),
                    Variable::Object(boots),
                    Variable::Int(255),
                ],
            ),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut h, "GetItemEquipSlot", vec![Variable::Object(boots)]),
            Variable::Int(slot::BOOTS as i32)
        );
    }

    #[test]
    fn stack_sizes_are_per_item_and_the_maximum_comes_from_the_table() {
        let mut world = crate::world::test_world();
        let potion = world.new_item("potion", "", 5, Placement::default());
        {
            let mut h = DaHost::dao(&mut world);
            assert_eq!(
                invoke(&mut h, "GetItemStackSize", vec![Variable::Object(potion)]),
                Variable::Int(5)
            );
            invoke(
                &mut h,
                "SetItemStackSize",
                vec![Variable::Object(potion), Variable::Int(7)],
            );
            assert_eq!(
                invoke(&mut h, "GetItemStackSize", vec![Variable::Object(potion)]),
                Variable::Int(7)
            );
            assert_eq!(
                invoke(
                    &mut h,
                    "GetMaxItemStackSize",
                    vec![Variable::Object(potion)]
                ),
                Variable::Int(1),
                "no base item row"
            );
        }
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                max_stack: 99,
                ..Default::default()
            },
        );
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(
                &mut h,
                "GetMaxItemStackSize",
                vec![Variable::Object(potion)]
            ),
            Variable::Int(99)
        );
    }

    #[test]
    fn attack_rating_is_zero_without_an_item_or_a_base_item_row() {
        let mut world = crate::world::test_world();
        let sword = world.new_item("sword", "", 1, Placement::default());
        let rock = object(&mut world, object_type::PLACEABLE, "rock");
        let mut h = DaHost::dao(&mut world);
        for o in [sword, rock, ObjectId::INVALID] {
            assert_eq!(
                invoke(&mut h, "GetItemAttackRating", vec![Variable::Object(o)]),
                Variable::Float(0.0)
            );
        }
    }

    #[test]
    fn destroy_now_removes_the_object_and_its_tag_entry() {
        let mut world = crate::world::test_world();
        let chest = object(&mut world, object_type::PLACEABLE, "chest");
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "DestroyObject",
                vec![Variable::Object(chest), Variable::Int(0)],
            );
        }
        assert!(!world.contains(chest));
        assert!(world.objects_with_tag("chest").is_empty());
    }

    #[test]
    fn destroy_with_a_delay_waits_for_the_milliseconds() {
        let mut world = crate::world::test_world();
        let chest = object(&mut world, object_type::PLACEABLE, "chest");
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "DestroyObject",
                vec![Variable::Object(chest), Variable::Int(1500)],
            );
        }
        world.tick(1.0);
        assert!(world.contains(chest));
        world.tick(0.5);
        assert!(!world.contains(chest));
    }

    /// 0x669550 turns the type argument into a bit index plus one (log2 + 1) and 0x6861f0 builds only 6 (creature, 32)
    /// and 10 (placeable, 512); any other type (item, waypoint, trigger) returns no object, so the script gets
    /// OBJECT_INVALID. All 76 shipped call sites pass 32 or 512.
    #[test]
    fn create_object_makes_only_creatures_and_placeables() {
        use crate::actions::{location_value, Location};
        let mut world = crate::world::test_world();
        let area = object(&mut world, object_type::AREA, "area");
        for kind in [
            object_type::WAYPOINT,
            object_type::ITEM,
            object_type::TRIGGER,
        ] {
            let loc = location_value(Location {
                area,
                position: [4.0, 5.0, 6.0],
                facing: 90.0,
            });
            let got = {
                let mut h = DaHost::dao(&mut world);
                invoke(
                    &mut h,
                    "CreateObject",
                    vec![
                        Variable::Int(kind as i32),
                        Variable::String(String::new()),
                        loc,
                        Variable::String("made".into()),
                    ],
                )
            };
            assert_eq!(got, Variable::Object(ObjectId::INVALID), "type {kind}");
        }
        assert!(world.objects_with_tag("made").is_empty());
    }

    /// 0x669550 places the object in the current area (0x5d6b30: the game's area at +0x254), not in the area the
    /// location names; only the position and facing come from the location. A location with a missing area, or a
    /// world with no current area (a unit test), uses the location's.
    #[test]
    fn create_object_goes_to_the_current_area_not_the_locations() {
        use crate::actions::{location_value, Location};
        let mut world = crate::world::test_world();
        let here = object(&mut world, object_type::AREA, "here");
        let there = object(&mut world, object_type::AREA, "there");
        let loc = location_value(Location {
            area: there,
            position: [4.0, 5.0, 6.0],
            facing: 90.0,
        });
        assert_eq!(
            placement_of(&world, &loc).unwrap().area,
            Some(there),
            "no current area: the location's"
        );
        world.current_area = Some(here);
        let at = create_placement(&world, &loc).unwrap();
        assert_eq!(at.area, Some(here));
        assert_eq!(at.position, [4.0, 5.0, 6.0]);
    }

    #[test]
    fn create_object_with_a_missing_template_gives_an_invalid_object() {
        use crate::actions::{location_value, Location};
        let mut world = crate::world::test_world();
        let area = object(&mut world, object_type::AREA, "area");
        let loc = location_value(Location {
            area,
            position: [0.0; 3],
            facing: 0.0,
        });
        let got = {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "CreateObject",
                vec![
                    Variable::Int(object_type::PLACEABLE as i32),
                    Variable::String("nosuch".into()),
                    loc,
                ],
            )
        };
        assert_eq!(got, Variable::Object(ObjectId::INVALID));
        assert_eq!(world.stats().warnings, 1);
    }

    #[test]
    fn get_item_value_is_zero_for_a_plain_object() {
        let mut world = crate::world::test_world();
        let rock = object(&mut world, object_type::ITEM, "rock");
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetItemValue", vec![Variable::Object(rock)]),
            Variable::Int(0)
        );
    }

    #[test]
    fn remove_item_takes_part_of_a_stack_then_the_rest() {
        let mut world = crate::world::test_world();
        let item = world.new_item("potion", "potion_tag", 5, Placement::default());
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "RemoveItem",
                vec![Variable::Object(item), Variable::Int(2)],
            );
        }
        assert!(world.contains(item));
        assert_eq!(world.creation.items[&item].stack, 3);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "RemoveItem",
                vec![Variable::Object(item), Variable::Int(-1)],
            );
        }
        assert!(!world.contains(item));
    }

    #[test]
    fn move_item_takes_it_from_one_creature_and_gives_it_to_the_other() {
        let mut world = crate::world::test_world();
        let a = world.create_fake_pc();
        let b = object(&mut world, object_type::CREATURE, "b");
        world.rules.set_base(a, 0, 0.0);
        let item = world.create_item(a, "sword", "sword_tag", 1).unwrap();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "MoveItem",
                vec![
                    Variable::Object(a),
                    Variable::Object(b),
                    Variable::Object(item),
                ],
            );
        }
        assert!(world.rules.creatures[&a].inventory.all().next().is_none());
        assert_eq!(world.rules.creatures[&b].inventory.carried, vec![item]);
        assert!(world.contains(item), "moving keeps the object");
    }

    /// 0x665ef0: the three arguments only have to exist (the first two as holders, the third as an item); the
    /// move is a call on the SECOND holder (0x7633f0, `this` = argument 2) that takes the item out of wherever it is.
    /// The first holder is not asked whether it carries the item. A container receives it as well.
    #[test]
    fn move_item_goes_to_the_second_holder_whoever_carried_it() {
        let mut world = crate::world::test_world();
        let owner = world.create_fake_pc();
        let bystander = object(&mut world, object_type::CREATURE, "bystander");
        let chest = object(&mut world, object_type::PLACEABLE, "chest");
        let item = world.create_item(owner, "sword", "sword_tag", 1).unwrap();
        let move_item = |world: &mut World, from: ObjectId, to: ObjectId, what: ObjectId| {
            let mut h = DaHost::dao(world);
            invoke(
                &mut h,
                "MoveItem",
                vec![
                    Variable::Object(from),
                    Variable::Object(to),
                    Variable::Object(what),
                ],
            );
        };
        // No first holder: nothing happens
        move_item(&mut world, ObjectId::INVALID, chest, item);
        assert!(world.inventory_of(chest).is_none_or(|i| !i.contains(item)));
        // A first holder that does not carry the item
        move_item(&mut world, bystander, chest, item);
        assert!(world.inventory_of(chest).is_some_and(|i| i.contains(item)));
        assert!(world.inventory_of(owner).is_none_or(|i| !i.contains(item)));
    }

    #[test]
    fn set_and_get_a_name_strref() {
        let mut world = crate::world::test_world();
        let npc = object(&mut world, object_type::CREATURE, "npc");
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "SetLocName",
            vec![Variable::Object(npc), Variable::Int(4242)],
        );
        assert_eq!(
            invoke(&mut h, "GetNameStrref", vec![Variable::Object(npc)]),
            Variable::Int(4242)
        );
    }

    #[test]
    fn a_body_bag_is_found_through_get_creature_body_bag() {
        let mut world = crate::world::test_world();
        let creature = object(&mut world, object_type::CREATURE, "c");
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(
                &mut h,
                "GetCreatureBodyBag",
                vec![Variable::Object(creature)]
            ),
            Variable::Object(ObjectId::INVALID)
        );
    }
}

#[cfg(test)]
mod party_inventory_tests {
    use super::*;
    use crate::world::{object_type, test_world, Object};

    /// The party shares one inventory (DA:O): a party member's tag lookups and removals take in the party backpack as
    /// well as its own items, so a key the hero looted counts. A creature outside the party sees only its own items.
    #[test]
    fn a_party_members_tag_lookups_read_the_shared_backpack_too() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let carried = world.create_item(hero, "quest_a", "quest_tag", 1).unwrap();
        let shared = world.create_item(hero, "quest_b", "quest_tag", 1).unwrap();
        assert!(world.put_in_backpack(shared));
        assert_eq!(
            items_with_tag(&world, hero, "quest_tag"),
            vec![carried, shared],
            "the backpack's item counts for the party member"
        );
        let outsider = world.insert(Object::new(object_type::CREATURE, "outsider"));
        assert!(items_with_tag(&world, outsider, "quest_tag").is_empty());
        // Once the carried item is gone, the backpack's item is the one left
        world.remove_from_holder(carried);
        world.remove(carried);
        assert_eq!(items_with_tag(&world, hero, "quest_tag"), vec![shared]);
    }
}
