//! The inventory screen (`inventory.gfx`, opened by the `I` key and by OpenInventory): what it reads from the
//! game, and what it asks of the game.
//!
//! What the movie reads (verified in its constant pools, `tools gfx-as inventory`): the party's list
//! `Party.Backpack` and the container's list `Container.Inventory`, each a `<list>.<n>` token per item with
//! the item's fields (`ID`, `Tag`, `Name`, `BaseItemID`, `EquippableSlots`, `StackSize`, `Cost`); the worn
//! items as `GUI.SelectedChar.Equipment.<slot>` (the slot numbers of [`crate::rules::items::slot`]); the gold
//! `Party.Money.Total`; the sizes `Party.BackpackSize` and `Party.BackpackMaxSize`; the owner
//! `GUI.SelectedChar.ID`; and the container `Container.ID`, `Container.Name`, `Container.Tag`.
//!
//! What it sends (verified in its ActionScript): `GUI.SelectedChar.EquipItem`, `GUI.SelectedChar.UnequipItem`,
//! `GUI.SelectedChar.AcquireItem` and `Container.AcquireItem` (take one item), `SelectedChar.AcquireAllItems` (or with `GUI.`)
//! (take all). The order of the arguments of these messages is not decoded (the screen's own code pushes them
//! on a stack): [`command`] takes the item as the argument that names an item, and the slot as the other number.
//!
//! The events: equipping fires EQUIP and unequipping fires UNEQUIP at the item, with the owner as creator, as
//! the item's script receives them. Which object the engine sends these to is not verified (NOTES, items).

use std::collections::BTreeMap;

use aurora::locstring::{Gender, Language, LocString, STRREF_INVALID};
use flash::avm::HostValue;
use nwscript::ObjectId;

use super::charrecord;
use crate::events::{Event, EventType};
use crate::rules::stats::PROPERTY_TOTAL;
use crate::world::World;

/// The movie of the screen.
pub const MOVIE: &str = "inventory";
/// The list of the party's items (the backpack view).
/// The movie passes this name to SetListAttribute (verified: `PlayerItemList`), so it is the list's token name.
pub const BACKPACK: &str = "GUIInventory.PartyBackpackView";
/// The list of the container being looted.
pub const CONTAINER: &str = "GUIInventory.ContainerView";
/// The container's items as the movie's own token: `Container.Inventory.<n>` (the same items as [`CONTAINER`]).
pub const CONTAINER_LIST: &str = "Container.Inventory";
/// The worn items, by slot: `GUI.SelectedChar.Equipment.<slot>`.
pub const EQUIPMENT: &str = "GUI.SelectedChar.Equipment";
/// The backpack capacity used until a script sets the leader's `MaxInventory` (SetMaxInventorySize). The clamp
/// maximum of the routine; the engine's own default is not read (a guess).
pub const DEFAULT_BACKPACK_MAX: i32 = 125;
/// The movie's `DraggableItem.ITEM_ABILITY_INVALID`: the `AbilityID` of an item with no ability.
pub const ITEM_ABILITY_INVALID: i32 = 200_000;

/// What the screen is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    /// The creature whose equipment is shown: the party leader when the game does not name one.
    pub owner: ObjectId,
    /// The container being looted, if the screen opened on one.
    pub container: Option<ObjectId>,
}

/// What the screen asked the game to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Wear `item`, in `slot` if the message named one, else in the first slot it fits.
    Equip { item: ObjectId, slot: Option<u32> },
    /// Take `item` off the owner.
    Unequip { item: ObjectId },
    /// Destroy `item` (the radial's Destroy, after its prompt: `GUI.SelectedChar.DropItem`).
    Drop { item: ObjectId },
    /// Take `item` out of the container into the party backpack.
    Take { item: ObjectId },
    /// Take every item out of the container into the party backpack.
    TakeAll,
    /// `GameModeController.PerformUseObject <character> <container> 2`, which Take All's handler sends before it hides the
    /// screen: the character's use of the container ends. The exe's handler is unread; the port has no use state of a
    /// container beyond the open screen, so nothing is left to do (GUESSED).
    EndUse { container: ObjectId },
    /// Give `item` to `companion` (`GameModeController.GiftItem`): GIFT_ITEM runs first, with the item as the
    /// event's object 0. The approval change and the item's removal are the scripts' (rules_core, sp_module_item_acq).
    Gift { item: ObjectId, companion: ObjectId },
    /// Switch the owner to the other weapon set (the paper doll's toggle, `GUI.SelectedChar.SwitchWeaponSetNow`): its
    /// worn weapons are the other set's from now on (see `World::switch_weapon_set`).
    SwitchWeaponSet,
    /// The inventory has seen `item` (its entry was rolled over, `GUIInventory.ClearNewlyAcquiredFlag`): it stops
    /// being new (see `World::clear_new_item`).
    ClearNew { item: ObjectId },
}

/// The list of the party's plot items (the movie shows it in place of [`BACKPACK`] on the plot tab).
pub const PLOT_ITEMS: &str = "GUIInventory.PartyPlotItemsView";

/// The category tabs of the backpack (`Inventory.CATEGORY_*` in the movie, verified in its constants: 0 all, 1
/// weapons, 2 armour, 3 accessories, 4 other, 5 crafting, 6 plot). A tab sends its number in
/// `GUIInventory.SetItemListFilter`, and the movie lists the party's items by the view it names: the plot tab reads
/// [`PLOT_ITEMS`], the others [`BACKPACK`], so the game fills those lists with the items of the category.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Category {
    #[default]
    All,
    Weapons,
    Armor,
    Accessories,
    Other,
    Crafting,
    Plot,
}

impl Category {
    /// The category the tab number `n` of the movie means. None for a number the movie does not use.
    pub fn from_number(n: i64) -> Option<Category> {
        Some(match n {
            0 => Category::All,
            1 => Category::Weapons,
            2 => Category::Armor,
            3 => Category::Accessories,
            4 => Category::Other,
            5 => Category::Crafting,
            6 => Category::Plot,
            _ => return None,
        })
    }

    /// Whether `item` is listed under this category. Unverified against the engine, which reads the filter in its
    /// own code (the message handler of GUIInventory, which only stores the number): the weapons are the
    /// `bitm_base` rows of `Type` 2 (melee), 5 (staff), 6 (ranged) and 7 (ammunition) with the Shale's arms, the
    /// armour those of `Type` 3 (shields) and 4 (armour, helmets, gloves, boots, clothing), the accessories the other
    /// equippable items (rings, amulets, belts), the crafting items the runes, the recipes and the herbalism, poison
    /// and trap ingredients, and the rest is other. A plot item is listed under plot, and in all.
    pub fn lists(self, world: &World, item: ObjectId) -> bool {
        let plot = crate::script::funcs_query::is_plot_of(world, item);
        if self == Category::Plot {
            return plot;
        }
        if self == Category::All {
            return true;
        }
        let def = world
            .rules
            .items
            .get(&item)
            .and_then(|record| world.rules.tables().base_item(record.base_item));
        let (id, item_type, slots) =
            def.map_or((0, 0, 0), |d| (d.id, d.item_type, d.equippable_slots));
        let found = match item_type {
            2 | 5 | 6 | 7 => Category::Weapons,
            3 | 4 => Category::Armor,
            8 => Category::Crafting,
            // The Shale's arms are the golem's weapons (`StorePanel` 5, with the weapons)
            1 if id == 106 || id == 107 => Category::Weapons,
            // The recipes, and the herbalism, poison and trap ingredients
            1 if matches!(id, 108 | 113 | 114 | 115) => Category::Crafting,
            1 if slots != 0 => Category::Accessories,
            _ => Category::Other,
        };
        found == self
    }
}

/// The backpack's numbers every screen with a party backpack reads (the inventory and the store): how full it is, its
/// size, the gold and the sort order (0, "Sort by type").
pub fn backpack_values(world: &World) -> Vec<(String, HostValue)> {
    vec![
        (
            "Party.BackpackSize".into(),
            number(world.backpack_slots_used() as f64),
        ),
        (
            "Party.BackpackMaxSize".into(),
            number(f64::from(world.backpack_capacity())),
        ),
        (
            "Party.Money.Total".into(),
            number(world.party_gold().into()),
        ),
        (
            "Party.BackpackSort".into(),
            number(f64::from(world.ui().backpack_sort)),
        ),
    ]
}

/// Put the party's backpack `items` in the order the sort picker chose (`Party.BackpackSort`): by type (the base
/// item's `Type`, then its row), alphabetically by name, or newest first (the pool lists items in pick-up order).
pub fn sort_pool(world: &mut World, items: &mut [ObjectId]) {
    match world.ui().backpack_sort {
        1 => {
            let mut keyed: Vec<(String, ObjectId)> = items
                .iter()
                .map(|&item| (item_name(world, item).to_lowercase(), item))
                .collect();
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
            for (slot, (_, item)) in items.iter_mut().zip(keyed) {
                *slot = item;
            }
        }
        2 => items.reverse(),
        _ => items.sort_by_key(|item| {
            world
                .rules
                .items
                .get(item)
                .and_then(|record| world.rules.tables().base_item(record.base_item))
                .map_or((0, 0), |def| (def.item_type, def.id))
        }),
    }
}

/// The values the screen reads for `view`, with the backpack unfiltered. `world` is mutable only to resolve text
/// from the string tables.
pub fn values(world: &mut World, view: View) -> Vec<(String, HostValue)> {
    values_in(world, view, Category::All)
}

/// The values the screen reads for `view` while its category tab is `category`: the backpack view lists the party's
/// items of the category (the plot view, those of the plot), and the sizes and the gold are the whole backpack's.
pub fn values_in(world: &mut World, view: View, category: Category) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    let pool = world.party_pool();
    out.extend(backpack_values(world));
    // The party pool (`Party.PoolMembers`, counted by NumPartyPoolMembers in the movie)
    out.extend(charrecord::pool_values(world));
    let mut shown: Vec<ObjectId> = pool
        .iter()
        .copied()
        .filter(|&item| category.lists(world, item))
        .collect();
    sort_pool(world, &mut shown);
    let view_name = if category == Category::Plot {
        PLOT_ITEMS
    } else {
        BACKPACK
    };
    list(world, view_name, &shown, &mut out);

    // The owner's tokens as the character record has them: the attributes the core-stats block of the
    // paper doll shows (`GUI.SelectedChar.Attributes.<n>.Total|Current`), the race and class, and the
    // worn items' ids. The worn items below repeat the equipment with their item fields.
    out.extend(charrecord::creature_values(
        world,
        view.owner,
        charrecord::SUBJECT,
    ));
    out.push((
        "GUI.SelectedChar.CanChangeEquipment".into(),
        HostValue::Boolean(true),
    ));
    // What the item entries' radial menu asks of the selected character (`CreatureCanUseItem`): the party's items and
    // the worn ones
    let worn_ids: Vec<ObjectId> = world
        .inventory_of(view.owner)
        .map(|inventory| inventory.equipped.values().copied().collect())
        .unwrap_or_default();
    for &item in pool.iter().chain(worn_ids.iter()) {
        out.push((
            format!("{CAN_USE}.{}.{}", view.owner.0, item.0),
            number(f64::from(u8::from(can_use(world, item, view.owner)))),
        ));
    }
    // The toggle shows the set the owner uses; a creature has both sets (SwitchWeaponSet)
    out.push((
        "GUI.SelectedChar.CanSwitchWeaponSets".into(),
        HostValue::Boolean(world.rules.creatures.contains_key(&view.owner)),
    ));
    out.push((
        "GUI.SelectedChar.ActiveWeaponSet".into(),
        number(f64::from(world.active_weapon_set_of(view.owner))),
    ));
    out.push(("GUI.SelectedChar.EquipmentLayout".into(), number(0.0)));
    let owner_name = object_name(world, view.owner);
    out.push(("GUI.SelectedChar.ID".into(), number(view.owner.0.into())));
    out.push(("GUI.SelectedChar.Name".into(), text(&owner_name)));
    // The companions' approval: `CanGift` reads `CreatureUtils.GetApprovalInfo(GUI.SelectedChar.ID).Enabled`
    out.extend(charrecord::approval_values_for_movies(world));
    let worn: Vec<(u32, ObjectId)> = world
        .inventory_of(view.owner)
        .map(|inventory| inventory.equipped.iter().map(|(&s, &i)| (s, i)).collect())
        .unwrap_or_default();
    for (slot, item) in worn {
        let prefix = format!("{EQUIPMENT}.{slot}");
        out.push((prefix.clone(), number(item.0.into())));
        item_fields(world, &prefix, item, &mut out);
        // The movie dims slot 2 for the native item's DefaultAmmo flag (item +0x5d0).
        if slot == crate::rules::items::slot::RANGED_AMMO {
            out.push((
                format!("{prefix}.DefaultAmmo"),
                number(f64::from(u8::from(world.is_default_ammunition(item)))),
            ));
        }
    }

    match view.container {
        Some(container) => {
            let items: Vec<ObjectId> = world
                .inventory_of(container)
                .map(|inventory| inventory.all().collect())
                .unwrap_or_default();
            let name = object_name(world, container);
            let tag = world
                .object(container)
                .map(|o| o.tag.clone())
                .unwrap_or_default();
            out.push(("Container.ID".into(), number(container.0.into())));
            out.push(("Container.Name".into(), text(&name)));
            out.push(("Container.Tag".into(), text(&tag)));
            list(world, CONTAINER, &items, &mut out);
            // The movie counts the container's items under `Container.Inventory` (GetNumMembers, Take All's
            // "anything left" test: with none it closes the bag at once, so the take never ran)
            list(world, CONTAINER_LIST, &items, &mut out);
            out.push((
                "GUIInventory.ShowContainer".into(),
                HostValue::Boolean(true),
            ));
            out.push((
                "GUIInventory.ContainerHasPlotItems".into(),
                HostValue::Boolean(false),
            ));
            out.push((
                "GUIInventory.CanAddItemsToContainer".into(),
                HostValue::Boolean(false),
            ));
        }
        None => out.push((
            "GUIInventory.ShowContainer".into(),
            HostValue::Boolean(false),
        )),
    }
    out
}

/// The command a message of the screen asks for. None for a message the inventory does not handle, or one
/// without an item it can name.
pub fn command(world: &World, name: &str, args: &[String]) -> Option<Command> {
    let numbers: Vec<i64> = args
        .iter()
        .filter_map(|arg| arg.trim().parse::<i64>().ok())
        .collect();
    let item = numbers
        .iter()
        .copied()
        .filter(|&n| n > 0 && n <= i64::from(u32::MAX))
        .map(|n| ObjectId(n as u32))
        .find(|&id| world.rules.items.contains_key(&id));
    match name {
        "GUI.SelectedChar.EquipItem" => {
            let item = item?;
            let slot = numbers
                .iter()
                .copied()
                .filter(|&n| (0..32).contains(&n) && n as u32 != item.0)
                .map(|n| n as u32)
                .next();
            Some(Command::Equip { item, slot })
        }
        "GUI.SelectedChar.UnequipItem" => Some(Command::Unequip { item: item? }),
        "GUI.SelectedChar.DropItem" => Some(Command::Drop { item: item? }),
        "GUI.SelectedChar.SwitchWeaponSetNow" | "SelectedChar.SwitchWeaponSetNow" => {
            Some(Command::SwitchWeaponSet)
        }
        // The arguments are the companion (GUI.SelectedChar.ID) and the item; the order is not decoded, so the
        // companion is the number that names a party member other than the item.
        "GameModeController.GiftItem" => {
            let item = item?;
            let companion = numbers
                .iter()
                .copied()
                .filter(|&n| n > 0 && n <= i64::from(u32::MAX))
                .map(|n| ObjectId(n as u32))
                .find(|&id| id != item && is_companion(world, id))?;
            Some(Command::Gift { item, companion })
        }
        "GUI.SelectedChar.AcquireItem" | "Container.AcquireItem" => {
            Some(Command::Take { item: item? })
        }
        "GUIInventory.ClearNewlyAcquiredFlag" => Some(Command::ClearNew { item: item? }),
        // The Take All button (`TakeAllItems`) sends it without the `GUI.` prefix
        "GUI.SelectedChar.AcquireAllItems" | "SelectedChar.AcquireAllItems" => {
            Some(Command::TakeAll)
        }
        // The movie's arguments: the character, the container and the kind (2)
        "GameModeController.PerformUseObject" => {
            let container = numbers
                .iter()
                .copied()
                .filter(|&n| n > 0 && n <= i64::from(u32::MAX))
                .map(|n| ObjectId(n as u32))
                .nth(1)?;
            Some(Command::EndUse { container })
        }
        _ => None,
    }
}

/// Carry out `command` for `view`. Returns a line for the log: what was done, or why nothing was.
pub fn apply(world: &mut World, view: View, command: Command) -> String {
    match command {
        Command::Equip { item, slot } => {
            let Some(slot) = slot.or_else(|| world.first_fitting_slot(item)) else {
                return format!("equip {}: no slot fits the item", item.0);
            };
            if !world.fits_slot(item, slot) {
                return format!("equip {}: it does not fit slot {slot}", item.0);
            }
            // The radial menu greys Equip out for a creature that cannot use the item (`CreatureCanUseItem`)
            if !can_use(world, item, view.owner) {
                return format!("equip {}: the owner cannot use it", item.0);
            }
            if !world.move_item_to(item, view.owner) {
                return format!("equip {}: the item cannot be moved to its owner", item.0);
            }
            if !world.equip_carried_item(view.owner, item, slot) {
                return format!("equip {}: the owner cannot wear it", item.0);
            }
            world.make_ammunition(view.owner, item);
            world.fire(item, EventType::EQUIP, view.owner);
            world.fire_equipment_at_owner(EventType::EQUIP, view.owner, item, slot as i32);
            world.training_event(EventType::TRAINING_ITEM_EQUIPPED);
            format!("equipped {} in slot {slot}", item.0)
        }
        Command::Drop { item } => {
            if world.item_indestructible(item) {
                return format!("destroy {}: it is indestructible", item.0);
            }
            let Some(holder) = world.owner_of(item) else {
                return format!("destroy {}: nobody holds it", item.0);
            };
            // A worn item is taken off first; the party's items (the pool) and the owner's are the player's to destroy.
            if holder != view.owner && !world.party_pool().contains(&item) {
                return format!("destroy {}: it is not the party's", item.0);
            }
            if world.item_irremovable(item) {
                return format!("destroy {}: it cannot be taken off", item.0);
            }
            world.unequip_item_of(view.owner, item);
            world.remove_from_holder(item);
            world.fire_inventory_removed(item, holder);
            world.destroy_object(item);
            format!("destroyed {}", item.0)
        }
        Command::Unequip { item } => {
            if world.item_irremovable(item) {
                return format!("unequip {}: it is irremovable", item.0);
            }
            if world.unequip_item_of(view.owner, item) {
                if world.party_members().contains(&view.owner) {
                    world.put_in_backpack(item);
                }
                world.fire(item, EventType::UNEQUIP, view.owner);
                world.fire_equipment_at_owner(EventType::UNEQUIP, view.owner, item, -1);
                world.training_event(EventType::TRAINING_ITEM_UNEQUIPPED);
                format!("unequipped {}", item.0)
            } else {
                format!("unequip {}: it is not worn by the owner", item.0)
            }
        }
        Command::Take { item } => match view.container {
            Some(container) if world.owner_of(item) == Some(container) => {
                let acquirer = world.hero().unwrap_or(nwscript::ObjectId::INVALID);
                if !take_if_room(world, item, acquirer) {
                    return format!("take {}: the backpack is full", item.0);
                }
                format!("took {} from the container", item.0)
            }
            _ => format!("take {}: it is not in the open container", item.0),
        },
        Command::TakeAll => {
            let Some(container) = view.container else {
                return "take all: no container is open".into();
            };
            let items: Vec<ObjectId> = world
                .inventory_of(container)
                .map(|inventory| inventory.all().collect())
                .unwrap_or_default();
            let acquirer = world.hero().unwrap_or(nwscript::ObjectId::INVALID);
            for &item in &items {
                if std::env::var_os("DAO_CMD_LOG").is_some() {
                    let resref = world
                        .object(item)
                        .map(|o| o.resref.clone())
                        .unwrap_or_default();
                    eprintln!("[cmd] take {item:?} from {container:?}: {resref}");
                }
                if !take_if_room(world, item, acquirer) {
                    return "take all: the backpack is full".into();
                }
            }
            format!("took {} items from the container", items.len())
        }
        Command::EndUse { container } => format!("the use of container {} ends", container.0),
        Command::Gift { item, companion } => {
            if !world.party_pool().contains(&item) {
                return format!("gift {}: it is not in the party's items", item.0);
            }
            let giver = world.hero().unwrap_or(nwscript::ObjectId::INVALID);
            let mut event = Event::new(EventType::GIFT_ITEM, giver, companion);
            event.set_object(0, item);
            world.dispatch(event);
            // The gift is not destroyed here. The signal GIFT_ITEM raises (EVENT_TYPE_MODULE_HANDLE_GIFT, 1055) is
            // handled on the next tick by `sp_module_item_acq`, which reads the item's tag (the unique gifts, the
            // wrong recipient, Morrigan's real grimoire that makes her Friendly eligible) and then destroys the item
            // itself when the companion takes it (pass 414: an item destroyed here read as an empty tag, so no unique
            // gift was ever recognised).
            format!("gave {} to {}", item.0, companion.0)
        }
        Command::ClearNew { item } => {
            world.clear_new_item(item);
            format!("seen {}", item.0)
        }
        Command::SwitchWeaponSet => {
            if world.switch_weapon_set(view.owner, -1) {
                format!(
                    "weapon set {} in use",
                    world.active_weapon_set_of(view.owner)
                )
            } else {
                format!("switch: {} has no weapon sets", view.owner.0)
            }
        }
    }
}

/// Whether `id` is a companion the hero can give a gift to: a member of the party, or one who waits in the camp or the pool
/// (pass 732: the camp's talk offers the gift to the companion standing there, who is in no active party).
fn is_companion(world: &World, id: ObjectId) -> bool {
    world.party_members().contains(&id)
        || world.in_camp_followers().contains(&id)
        || world.pool_members().contains(&id)
}

/// The player's take of `item` from a container or a body: into the backpack when it has room, else the item stays and the
/// module hears INVENTORY_FULL (85), which `module_core` answers with the tutorial popup. Money never needs room (it adds to
/// the gold). The room is the backpack's items against [`World::backpack_capacity`]. Pass 751, GUESSED: the original's capacity rule (the
/// exe's sender 0x631059) was not traced; the count is of items, a stack counting one.
fn take_if_room(world: &mut World, item: ObjectId, acquirer: ObjectId) -> bool {
    let money = world
        .rules
        .items
        .get(&item)
        .is_some_and(|record| record.base_item == World::CURRENCY_BASE_ITEM);
    let capacity = world.backpack_capacity();
    if !money && capacity >= 0 && world.rules.backpack.carried.len() >= capacity as usize {
        world.inventory_full();
        return false;
    }
    world.take_into_backpack(item, acquirer);
    true
}

/// A list of items: `<name>.<n>` is the item's id, and its fields follow as `<name>.<n>.<field>`.
pub(crate) fn list(
    world: &mut World,
    name: &str,
    items: &[ObjectId],
    out: &mut Vec<(String, HostValue)>,
) {
    for (index, &item) in items.iter().enumerate() {
        let prefix = format!("{name}.{index}");
        out.push((prefix.clone(), number(item.0.into())));
        // The entry's own item token is `<list>.<n>.Item` (ItemEntry.TokenName, verified in the movie)
        item_fields(world, &format!("{prefix}.Item"), item, out);
        // The entry's pending-ability token (`<list>.<n>.AbilityInstance`, ItemEntry.AbilityInstanceToken). The
        // movie's InitPendingHighlight shows the animated glow unless it reads "0" (no ability instance is pending).
        // Unset, it reads undefined, which is not "0", so every entry glowed (pass 369).
        out.push((format!("{prefix}.AbilityInstance"), text("0")));
    }
    // The list's own token is what the movie observes (SetListAttribute): an observer is only told of
    // a value that is set and has changed, so the token carries the members, and it changes with them.
    // The movie then re-synchronises the list (SynchronizeList), which draws its rows.
    // It carries each member's stack size too: the movie's observer ignores the value and only re-synchronises the
    // rows, so a split sale (8 to 1 of the same item) changes the token and the row's count follows (pass 650)
    let members: Vec<String> = items
        .iter()
        .map(|item| {
            let stack = world.creation.items.get(item).map_or(1, |info| info.stack);
            format!("{}x{stack}", item.0)
        })
        .collect();
    out.push((
        name.to_string(),
        HostValue::String(members.join(",").into()),
    ));
}

/// What the item examine screen reads for `item`, under the token the screen was opened with (`token`, an item
/// entry's `<list>.<n>.Item`): the same fields the list writes, plus the rune slots (`<token>.RuneSlots`, none). The
/// screen reads them once while it starts (`LoadDetails`), before the next frame's feed, so they are set before it opens.
pub fn examine_values(world: &mut World, token: &str, item: ObjectId) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    item_fields(world, token, item, &mut out);
    if world.rune_slot_count(item) == 0 {
        out.push((format!("{token}.RuneSlots"), number(0.0)));
    }
    // The requirement lines for each party member: GetItemRequirements (the movie's `ItemRequirements`) asks
    // for the item and the creature it would be worn by, and the backend answers from these.
    for member in world.party() {
        let answer = requirement_text(world, item, member) + &restriction_text(world, item, member);
        out.push((
            format!("{REQUIREMENTS}.{}.{}", item.0, member.0),
            text(&answer),
        ));
    }
    out
}

/// The restriction lines of the answer to GetItemRequirements, after the attribute lines (exe `0x715440`, its second
/// loop over the item's properties): for each property whose `itemprps` row has `IPType` 3 ("Required: Mage",
/// "Restriction: Sten"), `1` or `0` and the row's `NameStrID` text (its label when the string is 0), each followed by
/// `;`. Met is the answer of the row's `ConditionScript` for the creature (`0x6acf60`, the can-use test of
/// [`can_use`]); a row with no script is met. The class and race lines of the examine page come from here: there is
/// no level line in the builder (the `ReqScale` level scales the stats, it is not listed).
pub fn restriction_text(world: &mut World, item: ObjectId, creature: ObjectId) -> String {
    let mut out = String::new();
    for (row, script) in world.item_restriction_rows(item) {
        let Some(def) = world.rules.tables().item_property(row).cloned() else {
            continue;
        };
        let met = script.is_empty() || world.restriction_script_allows(creature, item, &script);
        let name = if def.name_str_id == 0 {
            def.label.clone()
        } else {
            world
                .string_table_text(def.name_str_id as i32)
                .unwrap_or_else(|| def.label.clone())
        };
        out.push_str(&format!("{};{name};", u8::from(met)));
    }
    out
}

/// The published requirement answers: `Query.GetItemRequirements.<item>.<creature>`, read by the backend's
/// `GetItemRequirements`.
pub const REQUIREMENTS: &str = "Query.GetItemRequirements";

/// The published answers of `CreatureCanUseItem`: `Query.CreatureCanUseItem.<creature>.<item>`, 1 or 0.
pub const CAN_USE: &str = "Query.CreatureCanUseItem";

/// Whether `creature` can use `item`: it meets every attribute requirement the base item has (see [`requirements`]) and
/// the restriction scripts of the item's properties allow it (class, race, companion: the exe's `0x6ae8b0`, see
/// [`World::item_restrictions_allow`]). The GUI command `CreatureCanUseItem` itself was not read; the exe's check also
/// has a branch on the item's ability (`0x71a1d0`) that is not ported.
pub fn can_use(world: &mut World, item: ObjectId, creature: ObjectId) -> bool {
    // 0x6ae8b0 first rejects damage (+0x5e0). Its final check compares
    // reservations against the raw count (+0x5f0), even on nonstackable gear.
    // The port currently has no pending item reservations.
    world.game.int(item, "ItemDamaged") == 0
        && requirements(world, item, creature)
            .iter()
            .all(|&(_, _, met)| met)
        && world.item_restrictions_allow(creature, item)
        && world.item_stack_of(item).unwrap_or(1) > 0
}

/// The `itemprps` row "No attribute requirements".
const NO_ATTRIBUTE_REQUIREMENTS: i32 = 10000;

/// The attribute requirements of `item` as `creature` meets them: each base item `ReqProp` that names an attribute
/// (1 to 6) with a value, as (the attribute's name, the value needed, whether the creature's total meets it). The
/// value is the base item's plus the material's `ReqProp1Mod` (exe `0x755270`); the item's level (`ReqScale`) is not
/// in the rule.
pub fn requirements(world: &World, item: ObjectId, creature: ObjectId) -> Vec<(String, i32, bool)> {
    let Some(base) = world
        .rules
        .items
        .get(&item)
        .and_then(|record| world.rules.tables().base_item(record.base_item))
    else {
        return Vec::new();
    };
    // Property 10000 "No attribute requirements" (the Duncan, Everd and Loghain gear, the disguise, the Valor sword):
    // `0x6ae8b0` calls `0x755e50` (does the item have it) and skips the whole requirement loop when it does.
    if world.rules.items.get(&item).is_some_and(|record| {
        record
            .properties
            .iter()
            .any(|p| p.property_id == NO_ATTRIBUTE_REQUIREMENTS)
    }) {
        return Vec::new();
    }
    let tables = world.rules.tables();
    let material = world
        .rules
        .items
        .get(&item)
        .map_or(0, |record| record.material);
    let material_mod = tables.material_requirement_mod(material);
    base.req_props
        .iter()
        .filter(|&&(attribute, needed)| {
            needed > 0 && crate::rules::tables::ATTRIBUTES.contains(&attribute)
        })
        .map(|&(attribute, needed)| {
            let name = tables
                .properties
                .get(&attribute)
                .map_or_else(String::new, |def| def.label.clone());
            let needed = needed + material_mod.round() as i32;
            let total = world.creature_property_read(creature, attribute, PROPERTY_TOTAL);
            (name, needed, total >= needed as f32)
        })
        .collect()
}

/// The answer to GetItemRequirements: for each requirement, `1` or `0` (met or not) and its text, each followed by `;`
/// (the movie splits the string and takes pairs while `i + 2 < length`, so a pair counts only with the `;` after it:
/// `1;Strength 11` gave no line, `1;Strength 11;` gives it; pass 650). Empty for an item with none.
pub fn requirement_text(world: &World, item: ObjectId, creature: ObjectId) -> String {
    requirements(world, item, creature)
        .iter()
        .map(|(name, needed, met)| format!("{};{name} {needed};", u8::from(*met)))
        .collect()
}

/// The list entry (`<list>.<n>`) an item token (`<list>.<n>.Item`) belongs to; the entry's value is the item's id (see
/// [`list`]). None when the token is not an entry's.
pub fn entry_of_token(token: &str) -> Option<&str> {
    token.strip_suffix(".Item")
}

/// The fields of one item under `prefix`: what the movie's item entries and tooltips read.
pub fn item_fields(
    world: &mut World,
    prefix: &str,
    item: ObjectId,
    out: &mut Vec<(String, HostValue)>,
) {
    let base_item = world.rules.items.get(&item).map(|record| record.base_item);
    let tag = world
        .rules
        .items
        .get(&item)
        .map(|record| record.tag.clone())
        .unwrap_or_default();
    let stack = world.creation.items.get(&item).map_or(1, |info| info.stack);
    let cost = world.item_cost(item);
    let slots = base_item
        .and_then(|base| world.rules.tables().base_item(base))
        .map_or(0, |def| def.equippable_slots);
    let name = item_name(world, item);
    let (mut icon, description) = world
        .creation
        .items
        .get(&item)
        .map(|info| (info.icon.clone(), info.description.clone()))
        .unwrap_or_default();
    if icon.is_empty() || icon == "****" {
        icon = base_item
            .and_then(|base| world.rules.tables().base_item(base))
            .map(|def| def.default_icon.as_str())
            .filter(|icon| *icon != "****")
            .unwrap_or_default()
            .to_string();
    }
    let description = localized(world, &description);
    out.push((format!("{prefix}.Icon"), text(&icon)));
    out.push((format!("{prefix}.Description"), text(&description)));
    out.push((format!("{prefix}.ID"), number(item.0.into())));
    out.push((format!("{prefix}.Tag"), text(&tag)));
    out.push((format!("{prefix}.Name"), text(&name)));
    out.push((
        format!("{prefix}.BaseItemID"),
        number(base_item.unwrap_or(0).into()),
    ));
    out.push((format!("{prefix}.EquippableSlots"), number(slots.into())));
    // The item's ability, which the item radial branches on: a gift has none (ITEM_ABILITY_INVALID), so it takes the
    // Gift branch; an item with an ability takes the Use branch (pass 339)
    let ability = match world.game.int_or(item, "ItemAbility", 0) {
        ability if ability > 0 => ability,
        _ => ITEM_ABILITY_INVALID,
    };
    out.push((format!("{prefix}.AbilityID"), number(ability.into())));
    // The item's material (a materialtypes row): the movie's ItemUtils.MaterialType reads it under the token, and its
    // name line is "Name (Material)" for an item whose base item shows the material (`ShowMaterial`).
    let material = world
        .rules
        .items
        .get(&item)
        .map_or(0, |record| record.material);
    out.push((format!("{prefix}.MaterialType"), number(material.into())));
    out.push((format!("{prefix}.StackSize"), number(stack.into())));
    out.push((format!("{prefix}.Cost"), number(cost.into())));
    // The item flags the movie's item entries read: Destroy is greyed for `.Indestructible`, Unequip for `.Irremovable`, and
    // a unique item's name has its own colour.
    let flags = [
        ("Unique", world.item_unique(item)),
        ("Irremovable", world.item_irremovable(item)),
        ("Indestructible", world.item_indestructible(item)),
        ("Damaged", world.game.int(item, "ItemDamaged") != 0),
        ("InfiniteStock", world.infinite_stock(item)),
    ];
    for (flag, value) in flags {
        out.push((format!("{prefix}.{flag}"), HostValue::Boolean(value)));
    }
    // The new mark (the movie's NewItem_mc shows its glow while this is true): the items acquired and not yet seen
    out.push((
        format!("{prefix}.NewlyAcquired"),
        HostValue::Boolean(world.is_new_item(item)),
    ));
    // `RecipeID` is the recipe a recipe item teaches (`CraftingRecipeID`), 0 for any other item.
    let recipe = world
        .creation
        .items
        .get(&item)
        .map_or(0, |info| info.recipe);
    out.push((
        format!("{prefix}.StoreFlag"),
        number(f64::from(world.trade_flag(item) as i32)),
    ));
    out.push((format!("{prefix}.RecipeID"), number(recipe.into())));
    // A rune's `RuneSlotMask` is its base item's `RuneSlots` (the slots it goes in); the item-upgrade movie lists the
    // backpack items that have one. Its slots: see [`rune_slot_fields`].
    let mask = base_item
        .and_then(|base| world.rules.tables().base_item(base))
        .map_or(0, |def| def.rune_slot_mask);
    out.push((format!("{prefix}.RuneSlotMask"), number(mask.into())));
    rune_slot_fields(world, prefix, item, out);
    stat_and_property_fields(world, prefix, item, out);
}

/// The rune slots of `item` under `prefix`: `<prefix>.RuneSlots.<k>` for each slot (the movie counts them with
/// GetNumMembers), and for a slot that holds a rune its `.ID` (not an object: the rune is a blueprint in the slot, so
/// the id is made up from the item and the slot, non-zero), `.Name`, `.Icon`, `.Description` and `.Tag`. An empty slot
/// has `.ID` 0 (the movie tests it with Boolean). Nothing for an item with no slots.
pub(crate) fn rune_slot_fields(
    world: &mut World,
    prefix: &str,
    item: ObjectId,
    out: &mut Vec<(String, HostValue)>,
) {
    let slots = world.rune_slot_count(item);
    let runes = world.item_runes(item);
    for slot in 0..slots {
        let slot_prefix = format!("{prefix}.RuneSlots.{slot}");
        out.push((slot_prefix.clone(), number(slot as f64)));
        let Some(rune) = world.rune_in_slot(item, slot).and_then(|i| runes.get(i)) else {
            out.push((format!("{slot_prefix}.ID"), number(0.0)));
            continue;
        };
        let (name, icon, description) = blueprint_text(world, rune);
        out.push((
            format!("{slot_prefix}.ID"),
            number(f64::from(item.0) * 8.0 + slot as f64 + 1.0),
        ));
        out.push((format!("{slot_prefix}.Name"), text(&name)));
        out.push((format!("{slot_prefix}.Icon"), text(&icon)));
        out.push((format!("{slot_prefix}.Description"), text(&description)));
        out.push((format!("{slot_prefix}.Tag"), text(rune)));
    }
}

/// The name, icon and description of the blueprint `resref` (a UTI), for a rune in a slot.
fn blueprint_text(world: &mut World, resref: &str) -> (String, String, String) {
    let Some(gff) = world.blueprint(resref, "uti", b"UTI ") else {
        return Default::default();
    };
    let top = gff.top();
    let name = crate::object::locstring(&top, "LocalizedName");
    let description = crate::object::locstring(&top, "Description");
    let icon = top.get_string("Icon").ok().flatten().unwrap_or_default();
    (
        localized(world, &name),
        icon,
        localized(world, &description),
    )
}

/// The stat lines and the properties the item examine page and the tooltips read (`ItemUtils.ItemStatsList`,
/// `ItemPropertiesList`). GetItemStat is a command of the movie's `DAExternalCommands`, answered by the GUI backend
/// from `Query.GetItemStat.<item>.<stat>`, which this publishes for each stat the engine gives the item a non-zero
/// value (the movie skips the zeros). The properties are `<prefix>.Properties.<n>` (the property id) and
/// `<prefix>.PropertyPowers.<n>` (its power), the blueprint's list as the movie reads it.
fn stat_and_property_fields(
    world: &World,
    prefix: &str,
    item: ObjectId,
    out: &mut Vec<(String, HostValue)>,
) {
    let Some(record) = world.rules.items.get(&item) else {
        return;
    };
    let tables = world.rules.tables();
    let mut stats: Vec<(i32, f32)> = tables
        .item_stat_labels
        .keys()
        .map(|&stat| {
            (
                stat,
                tables.item_stat_value(record.base_item, record.material, stat),
            )
        })
        .filter(|&(_, value)| value != 0.0)
        .collect();
    stats.sort_by_key(|&(stat, _)| stat);
    for (stat, value) in stats {
        out.push((
            format!("Query.GetItemStat.{}.{stat}", item.0),
            number(f64::from(value)),
        ));
    }
    // The attached runes' properties follow the blueprint's: a socketed item's tooltip lists what its runes give
    // (GUESSED; whether the original's does is unread, pass 731)
    let properties = record
        .properties
        .iter()
        .chain(record.rune_properties.iter())
        .filter(|property| property.property_id != 0);
    for (index, property) in properties.enumerate() {
        out.push((
            format!("{prefix}.Properties.{index}"),
            number(f64::from(property.property_id)),
        ));
        out.push((
            format!("{prefix}.PropertyPowers.{index}"),
            number(f64::from(property.power)),
        ));
    }
}

/// The name of an item: its English text in the blueprint, else the talk table's text for its string reference.
pub fn item_name(world: &mut World, item: ObjectId) -> String {
    let Some(name) = world
        .creation
        .items
        .get(&item)
        .map(|info| info.name.clone())
    else {
        return String::new();
    };
    let own = localized(world, &name);
    if !own.is_empty() {
        return own;
    }
    // A blueprint with no name of its own (LocalizedName invalid, as the golem stone's is) takes its base item's
    // name, `bitm_base`'s NameStrRef, as the engine does; the resref is never shown as a name.
    let base_name = world
        .rules
        .items
        .get(&item)
        .and_then(|record| world.rules.tables().base_item(record.base_item))
        .map_or(0, |def| def.name_str_ref);
    if base_name == 0 || base_name == STRREF_INVALID {
        return own;
    }
    world
        .string_table_text(base_name as i32)
        .unwrap_or_default()
}

/// The text of a localised string: the English male text if the blueprint has it, else the string table's.
pub(crate) fn localized(world: &mut World, name: &LocString) -> String {
    if let Some(text) = name.get(Language::English as u32, Gender::Male) {
        if !text.is_empty() {
            return text.to_string();
        }
    }
    if name.str_ref == STRREF_INVALID {
        return String::new();
    }
    world
        .string_table_text(name.str_ref as i32)
        .unwrap_or_default()
}

/// The name an object is shown by: its display name, or the English text of its blueprint name.
fn object_name(world: &mut World, id: ObjectId) -> String {
    world.object_name_text(id)
}

fn number(value: f64) -> HostValue {
    HostValue::Number(value)
}

pub(crate) fn text(value: &str) -> HostValue {
    HostValue::String(value.into())
}

/// The equipment of `owner` as a map from slot to item, for tests and the log.
pub fn worn(world: &World, owner: ObjectId) -> BTreeMap<u32, ObjectId> {
    world
        .inventory_of(owner)
        .map(|inventory| inventory.equipped.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::items::{slot, BaseItemDef};
    use crate::world::{object_type, test_world, Object};

    /// Take All's last send names the container as its second argument, after the character.
    #[test]
    fn the_use_object_send_names_its_container() {
        let world = crate::world::test_world();
        let args = ["100".to_string(), "200".to_string(), "2".to_string()];
        assert_eq!(
            command(&world, "GameModeController.PerformUseObject", &args),
            Some(Command::EndUse {
                container: ObjectId(200)
            })
        );
    }

    #[test]
    fn an_equip_reaches_the_creature_with_the_item_and_the_slot() {
        // Pass 749: `player_core`'s set-bonus count and `rules_core`'s weapon properties run at the creature
        let mut w = test_world();
        let owner = w.create_fake_pc();
        let item = w.insert(Object::new(object_type::ITEM, "armour"));
        w.dispatched.clear();
        w.fire_equipment_at_owner(EventType::EQUIP, owner, item, 4);
        assert_eq!(w.dispatched, vec![(owner, EventType::EQUIP)]);
    }

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn item_uses_base_icon_when_blueprint_has_none() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let item = world.create_item(hero, "gold", "", 5).unwrap();
        world.rules.items.get_mut(&item).unwrap().base_item = 17;
        world.rules.tables.base_items.insert(17, BaseItemDef {
            default_icon: "money_copper".into(),
            ..Default::default()
        });
        world.creation.items.get_mut(&item).unwrap().icon.clear();
        let mut fields = Vec::new();
        item_fields(&mut world, "Item", item, &mut fields);
        assert!(fields.iter().any(|(key, value)| key == "Item.Icon" && *value == text("money_copper")));
        world.creation.items.get_mut(&item).unwrap().icon = "custom_icon".into();
        fields.clear();
        item_fields(&mut world, "Item", item, &mut fields);
        assert!(fields.iter().any(|(key, value)| key == "Item.Icon" && *value == text("custom_icon")));
    }

    /// A world with one hero and a sword (base item 0 fits the main hand) carried by the hero.
    fn hero_with_sword() -> (World, ObjectId, ObjectId) {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let sword = world.create_item(hero, "sword", "sword_tag", 1).unwrap();
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::MAIN_HAND,
                ..Default::default()
            },
        );
        (world, hero, sword)
    }

    /// Pass 767: the item flags reach the item's token, the radial's Destroy destroys (`GUI.SelectedChar.DropItem`) unless the
    /// item is indestructible (a script's flag, or a plot item), and Unequip is refused for an irremovable item.
    #[test]
    fn the_item_flags_guard_destroy_and_unequip() {
        let (mut world, hero, sword) = hero_with_sword();
        let view = View {
            owner: hero,
            container: None,
        };
        let flag = |world: &mut World, name: &str| {
            let key = format!("GUIInventory.PartyBackpackView.0.Item.{name}");
            let mut out = Vec::new();
            item_fields(
                world,
                "GUIInventory.PartyBackpackView.0.Item",
                sword,
                &mut out,
            );
            out.into_iter().find(|(k, _)| *k == key).map(|(_, v)| v)
        };
        assert_eq!(
            flag(&mut world, "Indestructible"),
            Some(HostValue::Boolean(false))
        );
        world.game.set_int(sword, "ItemIrremovable", 1);
        world.game.set_int(sword, "ItemUnique", 1);
        assert_eq!(
            flag(&mut world, "Irremovable"),
            Some(HostValue::Boolean(true))
        );
        assert_eq!(flag(&mut world, "Unique"), Some(HostValue::Boolean(true)));
        assert!(world.equip_carried_item(hero, sword, slot::MAIN_HAND));
        assert!(apply(&mut world, view, Command::Unequip { item: sword }).contains("irremovable"));
        assert!(world.rules.items.contains_key(&sword));
        world.game.set_int(sword, "ItemIrremovable", 0);
        world.game.set_int(sword, "ItemIndestructible", 1);
        assert!(apply(&mut world, view, Command::Drop { item: sword }).contains("indestructible"));
        assert!(world.rules.items.contains_key(&sword));
        world.game.set_int(sword, "ItemIndestructible", 0);
        assert!(apply(&mut world, view, Command::Drop { item: sword }).starts_with("destroyed"));
        assert!(!world.rules.items.contains_key(&sword));
        assert_eq!(
            command(&world, "GUI.SelectedChar.DropItem", &args(&["1"])),
            None
        );
    }

    #[test]
    fn the_messages_name_the_item_whatever_the_argument_order() {
        let (world, _, sword) = hero_with_sword();
        let id = sword.0.to_string();
        let slot_arg = "0".to_string();
        let forward = command(
            &world,
            "GUI.SelectedChar.EquipItem",
            &[id.clone(), slot_arg.clone()],
        );
        let backward = command(&world, "GUI.SelectedChar.EquipItem", &[slot_arg, id]);
        let want = Some(Command::Equip {
            item: sword,
            slot: Some(0),
        });
        assert_eq!(forward, want);
        assert_eq!(backward, want);
        assert_eq!(
            command(
                &world,
                "GUI.SelectedChar.UnequipItem",
                &args(&[&sword.0.to_string()])
            ),
            Some(Command::Unequip { item: sword })
        );
        assert_eq!(
            command(&world, "GUI.SelectedChar.DropItem", &args(&["1"])),
            None
        );
        assert_eq!(
            command(&world, "GUI.SelectedChar.EquipItem", &args(&["5"])),
            None
        );
    }

    /// Pass 732: a companion who waits in the camp (in the party pool, not in the active party) is given a gift too.
    #[test]
    fn a_gift_goes_to_a_companion_waiting_in_the_camp() {
        let (mut world, _hero, sword) = hero_with_sword();
        let waiting = world.insert(Object::new(object_type::CREATURE, "gen00fl_leliana"));
        world.remember_in_pool(waiting);
        assert!(!world.party_members().contains(&waiting));
        assert_eq!(
            command(
                &world,
                "GameModeController.GiftItem",
                &args(&[&sword.0.to_string(), &waiting.0.to_string()])
            ),
            Some(Command::Gift {
                item: sword,
                companion: waiting
            })
        );
    }

    #[test]
    fn a_gift_names_a_party_companion_and_the_item_in_either_order() {
        let (mut world, hero, sword) = hero_with_sword();
        let companion = world.insert(Object::new(object_type::CREATURE, "gen00fl_alistair"));
        world.join_party(companion);
        let stranger = world.insert(Object::new(object_type::CREATURE, "stranger"));
        let want = Some(Command::Gift {
            item: sword,
            companion,
        });
        let name = "GameModeController.GiftItem";
        let (item, who) = (sword.0.to_string(), companion.0.to_string());
        assert_eq!(command(&world, name, &args(&[&item, &who])), want);
        assert_eq!(command(&world, name, &args(&[&who, &item])), want);
        assert_eq!(
            command(&world, name, &args(&[&item, &stranger.0.to_string()])),
            None
        );

        // The event carries the item as object 0 and the hero as the giver; the item is then gone.
        let view = View {
            owner: hero,
            container: None,
        };
        let line = apply(
            &mut world,
            view,
            Command::Gift {
                item: sword,
                companion,
            },
        );
        assert!(line.starts_with("gave"), "{line}");
        assert!(world
            .dispatched
            .contains(&(companion, EventType::GIFT_ITEM)));
        // The scripts consume the item (on the next tick), so it is still there when the event is dispatched.
        assert!(world.party_pool().contains(&sword));
    }

    #[test]
    fn equipping_wears_the_item_and_unequipping_takes_it_off() {
        let (mut world, hero, sword) = hero_with_sword();
        let view = View {
            owner: hero,
            container: None,
        };
        let line = apply(
            &mut world,
            view,
            Command::Equip {
                item: sword,
                slot: None,
            },
        );
        assert!(line.starts_with("equipped"), "{line}");
        assert_eq!(worn(&world, hero).get(&slot::MAIN_HAND), Some(&sword));
        let line = apply(&mut world, view, Command::Unequip { item: sword });
        assert!(line.starts_with("unequipped"), "{line}");
        assert!(worn(&world, hero).is_empty());
    }

    #[test]
    fn a_slot_the_item_does_not_fit_leaves_it_where_it_was() {
        let (mut world, hero, sword) = hero_with_sword();
        let view = View {
            owner: hero,
            container: None,
        };
        let line = apply(
            &mut world,
            view,
            Command::Equip {
                item: sword,
                slot: Some(slot::CHEST),
            },
        );
        assert!(line.contains("does not fit"), "{line}");
        assert!(worn(&world, hero).is_empty());
        assert!(world.inventory_of(hero).unwrap().carried.contains(&sword));
    }

    /// Pass 335: the radial's Gift wedge is shown when `CanGift` finds the selected companion's approval
    /// (`CreatureUtils.GetApprovalInfo(GUI.SelectedChar.ID).Enabled`), which reads the `Party.Approval.<n>`
    /// tokens. The inventory did not publish them, so the wedge was never shown for a companion.
    #[test]
    fn the_inventory_publishes_the_companions_approval_for_the_gift_wedge() {
        let (mut world, hero, _) = hero_with_sword();
        world.set_hero_for_tests(hero);
        let ally = world.insert(Object::new(object_type::CREATURE, "gen00fl_alistair"));
        world.join_party(ally);
        let values = values(
            &mut world,
            View {
                owner: ally,
                container: None,
            },
        );
        let get = |key: &str| {
            values
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        // The hero has no approval entry; the companion is the first one
        assert_eq!(get("Party.Approval.0"), Some(number(f64::from(ally.0))));
        assert_eq!(
            get("Party.Approval.0.ObjectID"),
            Some(number(f64::from(ally.0)))
        );
        assert_eq!(get("Party.Approval.0.Approval"), Some(number(0.0)));
        assert_eq!(get("Party.Approval.1"), None);
        assert_ne!(get("GUI.SelectedChar.ID"), Some(number(f64::from(hero.0))));
    }

    /// Pass 339: the item radial branches on the item's `AbilityID` (`inv_as`, the backpack branch of the item's
    /// `onRightPressHitArea`). A non-equippable item with `AbilityID` equal to `ITEM_ABILITY_INVALID` (200000) takes
    /// the Gift branch, which shows the Gift wedge; any other `AbilityID` takes the Use branch. The inventory did not
    /// publish `AbilityID`, so the test on it was false for every item and the Gift wedge was never reached.
    #[test]
    fn the_inventory_publishes_the_items_ability_the_radial_reads() {
        let (mut world, hero, sword) = hero_with_sword();
        let gift = world
            .create_item(hero, "gen_im_gift_nugg", "gift", 1)
            .unwrap();
        world.rules.items.get_mut(&gift).unwrap().base_item = 109;
        world.game.set_int(sword, "ItemAbility", 200010);
        let mut ability = |item: ObjectId| {
            examine_values(&mut world, "Probe", item)
                .into_iter()
                .find(|(k, _)| k == "Probe.AbilityID")
                .map(|(_, v)| v)
        };
        // A gift has no ability: the movie's ITEM_ABILITY_INVALID
        assert_eq!(ability(gift), Some(number(200_000.0)));
        assert_eq!(ability(sword), Some(number(200_010.0)));
        // The screen's feed carries the backpack row's copy too (the entry reads `<row>.Item.AbilityID`)
        let listed = values(
            &mut world,
            View {
                owner: hero,
                container: None,
            },
        );
        let rows: Vec<&String> = listed
            .iter()
            .map(|(k, _)| k)
            .filter(|k| {
                k.starts_with("GUIInventory.PartyBackpackView.") && k.ends_with(".Item.AbilityID")
            })
            .collect();
        assert!(
            !rows.is_empty(),
            "the backpack rows publish AbilityID: {rows:?}"
        );
    }

    #[test]
    fn values_list_the_pool_the_gold_and_the_worn_items() {
        let (mut world, hero, sword) = hero_with_sword();
        let view = View {
            owner: hero,
            container: None,
        };
        world.give_party_gold(12);
        apply(
            &mut world,
            view,
            Command::Equip {
                item: sword,
                slot: None,
            },
        );
        let values = values(&mut world, view);
        let get = |key: &str| {
            values
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("Party.Money.Total"), Some(number(12.0)));
        // The owner's tokens are the character record's (the plain subject id is what the movie reads)
        assert_eq!(get("GUI.SelectedChar"), Some(number(f64::from(hero.0))));
        assert_eq!(get("Party.BackpackSize"), Some(number(0.0)));
        assert_eq!(get("Party.BackpackMaxSize"), Some(number(125.0)));
        let worn_key = format!("{EQUIPMENT}.{}.ID", slot::MAIN_HAND);
        assert_eq!(get(&worn_key), Some(number(f64::from(sword.0))));
        assert_eq!(
            get("GUIInventory.ShowContainer"),
            Some(HostValue::Boolean(false))
        );
    }

    /// The category tabs filter the backpack list (pass 215: the movie sent `GUIInventory.SetItemListFilter` and the
    /// list stayed whole). The numbers are the movie's (`Inventory.CATEGORY_*`).
    #[test]
    fn a_category_tab_lists_the_items_of_its_category() {
        let (mut world, hero, sword) = hero_with_sword();
        // (base item id, Type, equippable slots, label): the `bitm_base` rows the categories are read from
        let rows = [
            (2, 2, 3, "sword"),
            (9, 4, 16, "armour"),
            (28, 1, 1536, "ring"),
            (39, 1, 0, "potion"),
            (113, 1, 0, "herb"),
            (102, 8, 0, "rune"),
        ];
        let mut items = Vec::new();
        for (id, item_type, slots, name) in rows {
            world.rules.tables.base_items.insert(
                id,
                BaseItemDef {
                    id,
                    item_type,
                    equippable_slots: slots,
                    ..Default::default()
                },
            );
            let item = if name == "sword" {
                sword
            } else {
                world.create_item(hero, name, name, 1).unwrap()
            };
            world.rules.items.get_mut(&item).unwrap().base_item = id;
            items.push((name, item));
        }
        let plot = world.create_item(hero, "letter", "letter", 1).unwrap();
        world.object_mut(plot).unwrap().overrides.plot = Some(true);
        let view = View {
            owner: hero,
            container: None,
        };
        let listed = |world: &mut World, category: Category| -> Vec<String> {
            let list = if category == Category::Plot {
                PLOT_ITEMS
            } else {
                BACKPACK
            };
            let values = values_in(world, view, category);
            let mut names: Vec<String> = values
                .iter()
                .filter(|(k, _)| k.starts_with(list) && k.ends_with(".Item.Tag"))
                .map(|(_, v)| match v {
                    HostValue::String(s) => s.to_string(),
                    other => format!("{other:?}"),
                })
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            listed(&mut world, Category::All).len(),
            7,
            "the whole backpack"
        );
        assert_eq!(listed(&mut world, Category::Weapons), ["sword_tag"]);
        assert_eq!(listed(&mut world, Category::Armor), ["armour"]);
        assert_eq!(listed(&mut world, Category::Accessories), ["ring"]);
        assert_eq!(listed(&mut world, Category::Other), ["letter", "potion"]);
        assert_eq!(listed(&mut world, Category::Crafting), ["herb", "rune"]);
        assert_eq!(listed(&mut world, Category::Plot), ["letter"]);
        // The six ordinary items use slots. The plot letter is in the separate plot repository.
        let size = values_in(&mut world, view, Category::Armor)
            .into_iter()
            .find(|(k, _)| k == "Party.BackpackSize");
        assert_eq!(size, Some(("Party.BackpackSize".into(), number(6.0))));
        // The tab numbers are the movie's
        assert_eq!(Category::from_number(0), Some(Category::All));
        assert_eq!(Category::from_number(6), Some(Category::Plot));
        assert_eq!(Category::from_number(7), None);
        // The sort picker: by type puts the weapons (Type 2) after the Type 1 items and before the armour (Type 4);
        // newest first reverses the pick-up order; an unknown number leaves the order alone
        let order = |world: &mut World, sort: i64| -> Vec<ObjectId> {
            world.set_backpack_sort(sort);
            let mut pool = world.party_pool();
            sort_pool(world, &mut pool);
            pool
        };
        let pickup = world.party_pool();
        let newest = order(&mut world, 2);
        assert_eq!(newest, pickup.iter().rev().copied().collect::<Vec<_>>());
        let by_type = order(&mut world, 0);
        let pos = |item| by_type.iter().position(|&i| i == item).unwrap();
        assert!(pos(items[2].1) < pos(items[0].1) && pos(items[0].1) < pos(items[1].1));
        order(&mut world, 9);
        assert_eq!(world.ui().backpack_sort, 0, "9 is no order");
        order(&mut world, 1);
        assert_eq!(world.ui().backpack_sort, 1);
        assert_eq!(
            values_in(&mut world, view, Category::All)
                .into_iter()
                .find(|(k, _)| k == "Party.BackpackSort"),
            Some(("Party.BackpackSort".into(), number(1.0)))
        );
    }

    #[test]
    fn taking_from_a_container_puts_the_item_in_the_backpack() {
        let (mut world, hero, _) = hero_with_sword();
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let coin = world.create_item(chest, "gold", "", 5).unwrap();
        let view = View {
            owner: hero,
            container: Some(chest),
        };
        let values = values(&mut world, view);
        assert!(values
            .iter()
            .any(|(k, v)| k == "GUIInventory.ContainerView.0" && *v == number(f64::from(coin.0))));
        assert!(values
            .iter()
            .any(|(k, _)| k == "GUIInventory.ContainerView.0.Item.Name"));
        // The movie's own count of the container's items (Take All closes the bag when it is 0)
        assert!(values
            .iter()
            .any(|(k, v)| k == "Container.Inventory.0" && *v == number(f64::from(coin.0))));
        let line = apply(&mut world, view, Command::Take { item: coin });
        assert!(line.starts_with("took"), "{line}");
        assert!(world.in_backpack(coin));
        assert!(world.inventory_of(chest).unwrap().all().next().is_none());
    }

    /// Pass 751: a take that does not fit the backpack leaves the item in the container and sends INVENTORY_FULL (85) to
    /// the module; one that fits does not.
    #[test]
    fn a_take_into_a_full_backpack_is_refused_and_the_module_hears_inventory_full() {
        let (mut world, hero, sword) = hero_with_sword();
        let module = world.ensure_module();
        world.put_in_backpack(sword);
        world.game.set_int(hero, "MaxInventory", 2);
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let first = world.create_item(chest, "potion", "", 1).unwrap();
        let second = world.create_item(chest, "potion", "", 1).unwrap();
        let view = View {
            owner: hero,
            container: Some(chest),
        };
        world.dispatched.clear();
        let line = apply(&mut world, view, Command::Take { item: first });
        assert!(line.starts_with("took"), "{line}");
        assert!(!world
            .dispatched
            .contains(&(module, EventType::INVENTORY_FULL)));
        world.dispatched.clear();
        let line = apply(&mut world, view, Command::Take { item: second });
        assert!(line.contains("full"), "{line}");
        assert_eq!(world.owner_of(second), Some(chest));
        assert_eq!(world.dispatched, vec![(module, EventType::INVENTORY_FULL)]);
    }

    /// The entries of the item lists publish their pending-ability token as "0" (no ability instance is pending). The
    /// movie's InitPendingHighlight shows the animated glow unless it reads "0", so an unset token (undefined) lit every
    /// entry (pass 369).
    #[test]
    fn an_entry_publishes_no_pending_ability_so_no_glow_shows() {
        let (mut world, hero, sword) = hero_with_sword();
        world.put_in_backpack(sword);
        let view = View {
            owner: hero,
            container: None,
        };
        let values = values(&mut world, view);
        let key = format!("{BACKPACK}.0.AbilityInstance");
        assert!(
            values.iter().any(|(k, v)| *k == key && *v == text("0")),
            "{key} is not \"0\""
        );
    }

    /// An item acquired into the party's items is new until the inventory sees it: its entry's NewlyAcquired is true,
    /// and the entry's roll-over (`GUIInventory.ClearNewlyAcquiredFlag`) clears it. An item the party already held is not
    /// new (pass 369: the glow is for new items only).
    #[test]
    fn an_acquired_item_is_new_until_the_inventory_sees_it() {
        let (mut world, hero, sword) = hero_with_sword();
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let coin = world.create_item(chest, "gold", "", 5).unwrap();
        let view = View {
            owner: hero,
            container: Some(chest),
        };
        // The backpack lists its items first, so the coin, taken into it, is entry 0
        let key = format!("{BACKPACK}.0.Item.NewlyAcquired");
        let flag = |world: &mut World| {
            values(world, view)
                .into_iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v)
        };
        assert!(!world.is_new_item(sword));
        apply(&mut world, view, Command::Take { item: coin });
        assert!(world.is_new_item(coin));
        assert!(!world.is_new_item(sword));
        assert_eq!(flag(&mut world), Some(HostValue::Boolean(true)));
        let line = apply(&mut world, view, Command::ClearNew { item: coin });
        assert!(line.starts_with("seen"), "{line}");
        assert!(!world.is_new_item(coin));
        assert_eq!(flag(&mut world), Some(HostValue::Boolean(false)));
    }

    /// The new mark reaches the message the movie sends on the roll-over: `GUIInventory.ClearNewlyAcquiredFlag` with
    /// the item's id clears the mark, and the command reads the id among the arguments.
    #[test]
    fn the_roll_over_message_clears_the_new_mark() {
        let (mut world, hero, sword) = hero_with_sword();
        world.put_in_backpack(sword);
        world.mark_new_item(sword);
        let view = View {
            owner: hero,
            container: None,
        };
        let id = sword.0.to_string();
        let command = command(
            &world,
            "GUIInventory.ClearNewlyAcquiredFlag",
            &args(&[id.as_str()]),
        );
        assert!(matches!(command, Some(Command::ClearNew { item }) if item == sword));
        apply(&mut world, view, command.unwrap());
        assert!(!world.is_new_item(sword));
    }

    #[test]
    fn the_examine_values_have_the_items_fields_under_the_token() {
        let (mut world, hero, _) = hero_with_sword();
        let view = View {
            owner: hero,
            container: None,
        };
        let listed = values(&mut world, view);
        let token = "GUIInventory.PartyBackpackView.0.Item";
        let entry = entry_of_token(token).expect("a token ends in .Item");
        let item = match listed.iter().find(|(k, _)| k == entry) {
            Some((_, HostValue::Number(n))) => ObjectId(*n as u32),
            other => panic!("the entry holds its item: {other:?}"),
        };
        let examine = examine_values(&mut world, token, item);
        let get = |name: &str| {
            examine
                .iter()
                .find(|(k, _)| *k == format!("{token}.{name}"))
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("ID"), Some(number(f64::from(item.0))));
        assert!(get("Name").is_some() && get("BaseItemID").is_some());
        assert!(get("Description").is_some() && get("Icon").is_some());
        assert_eq!(get("StackSize"), Some(number(1.0)));
        assert_eq!(get("RuneSlots"), Some(number(0.0)));
        assert_eq!(entry_of_token("not a token"), None);
    }

    #[test]
    fn an_item_with_no_name_of_its_own_never_shows_its_resref() {
        // The golem stone's blueprint has no LocalizedName, so the name is its base item's (bitm_base's NameStrRef,
        // read from the install). Without that text (no string table here) the name is empty, not the resref.
        let (mut world, _, sword) = hero_with_sword();
        assert_eq!(item_name(&mut world, sword), "");
        assert_ne!(item_name(&mut world, sword), "sword");
    }

    /// The radial menu's Equip is enabled by `CreatureCanUseItem(selected character, item)`: the feed publishes it for the
    /// owner's pool and worn items, 0 while an attribute requirement is not met (the backend answers 1 for a pair it
    /// has no answer for).
    #[test]
    fn the_feed_says_whether_the_selected_character_can_use_an_item() {
        let (mut world, hero, sword) = hero_with_sword();
        world
            .rules
            .tables
            .base_items
            .get_mut(&0)
            .expect("the base item")
            .req_props = [(1, 11), (0, 0)];
        world.rules.tables.properties.insert(
            1,
            crate::rules::tables::PropertyDef {
                id: 1,
                label: "Strength".into(),
                kind: crate::rules::tables::PropertyKind::Attribute,
                min: 0.0,
                max: 1000.0,
                engine_link: 0,
            },
        );
        let view = View {
            owner: hero,
            container: None,
        };
        let key = format!("{CAN_USE}.{}.{}", hero.0, sword.0);
        let answer = |world: &mut World| {
            values(world, view)
                .into_iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v)
        };
        world
            .rules
            .set_base(hero, crate::rules::tables::STRENGTH, 10.0);
        assert!(!can_use(&mut world, sword, hero));
        assert_eq!(answer(&mut world), Some(number(0.0)));
        world
            .rules
            .set_base(hero, crate::rules::tables::STRENGTH, 12.0);
        assert_eq!(answer(&mut world), Some(number(1.0)));
    }

    /// Pass 767: an item with property 10000 has no attribute requirements, whatever its base item asks.
    #[test]
    fn the_property_no_attribute_requirements_skips_the_requirements() {
        let (mut world, hero, sword) = hero_with_sword();
        world
            .rules
            .tables
            .base_items
            .get_mut(&0)
            .expect("the base item")
            .req_props = [(1, 11), (0, 0)];
        world.rules.tables.properties.insert(
            1,
            crate::rules::tables::PropertyDef {
                id: 1,
                label: "Strength".into(),
                kind: crate::rules::tables::PropertyKind::Attribute,
                min: 0.0,
                max: 1000.0,
                engine_link: 0,
            },
        );
        world
            .rules
            .set_base(hero, crate::rules::tables::STRENGTH, 5.0);
        assert!(!can_use(&mut world, sword, hero));
        world
            .rules
            .items
            .get_mut(&sword)
            .expect("the item")
            .properties
            .push(crate::rules::items::ItemProperty {
                property_id: 10000,
                power: 1,
                ..Default::default()
            });
        assert!(requirements(&world, sword, hero).is_empty());
        assert!(can_use(&mut world, sword, hero));
    }

    #[test]
    fn an_item_needs_its_base_items_attribute_and_the_wearer_meets_it_or_not() {
        // The longsword needs 11 Strength (its base item's ReqProp1). The examine publishes, for each party member,
        // the answer GetItemRequirements gives: `0;` (not met) or `1;` (met), then the requirement's text.
        let (mut world, hero, sword) = hero_with_sword();
        world
            .rules
            .tables
            .base_items
            .get_mut(&0)
            .expect("the base item")
            .req_props = [(1, 11), (0, 0)];
        world.rules.tables.properties.insert(
            1,
            crate::rules::tables::PropertyDef {
                id: 1,
                label: "Strength".into(),
                kind: crate::rules::tables::PropertyKind::Attribute,
                min: 0.0,
                max: 1000.0,
                engine_link: 0,
            },
        );
        world
            .rules
            .set_base(hero, crate::rules::tables::STRENGTH, 10.0);
        assert_eq!(
            requirement_text(&world, sword, hero),
            "0;Strength 11;",
            "10 Strength does not meet 11"
        );
        world
            .rules
            .set_base(hero, crate::rules::tables::STRENGTH, 12.0);
        assert_eq!(requirement_text(&world, sword, hero), "1;Strength 11;");
        let values = examine_values(&mut world, "GUIInventory.PartyBackpackView.0.Item", sword);
        let key = format!("{REQUIREMENTS}.{}.{}", sword.0, hero.0);
        assert_eq!(
            values
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone()),
            Some(text("1;Strength 11;")),
            "the examine answers the wearer's requirement"
        );
        let blank = ObjectId(hero.0 + 1000);
        assert_eq!(
            requirement_text(&world, sword, blank),
            "0;Strength 11;",
            "a creature with no stats has none of the attribute"
        );
    }

    #[test]
    fn a_restriction_property_adds_its_line_to_the_requirement_answer() {
        // Exe 0x715440: after the attribute lines, each `IPType` 3 property of the item lists its `NameStrID` text (the
        // label when the string is 0) with 1 or 0 for its condition script; a row with no script is met.
        let (mut world, hero, sword) = hero_with_sword();
        world.rules.tables.item_properties.insert(
            6010,
            crate::rules::items::ItemPropertyDef {
                id: 6010,
                label: "Required: Mage".into(),
                ip_type: 3,
                ..Default::default()
            },
        );
        world
            .rules
            .items
            .get_mut(&sword)
            .expect("the item")
            .properties
            .push(crate::rules::items::ItemProperty {
                property_id: 6010,
                ..Default::default()
            });
        assert_eq!(
            restriction_text(&mut world, sword, hero),
            "1;Required: Mage;"
        );
        let values = examine_values(&mut world, "GUIInventory.PartyBackpackView.0.Item", sword);
        let key = format!("{REQUIREMENTS}.{}.{}", sword.0, hero.0);
        let answer = values
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.clone());
        assert_eq!(answer, Some(text("1;Required: Mage;")));
    }

    #[test]
    fn the_materials_requirement_mod_is_added_to_the_base_items() {
        // Exe 0x755270: the requirement is the base item's ReqProp value plus the material grade's `ReqProp1Mod`
        // (materialrules: Grey Iron 2 up to Dragonbone 20). Here a Strength 11 sword of grade 14, mod 20.
        let (mut world, hero, sword) = hero_with_sword();
        world
            .rules
            .tables
            .base_items
            .get_mut(&0)
            .expect("the base item")
            .req_props = [(1, 11), (0, 0)];
        world.rules.tables.properties.insert(
            1,
            crate::rules::tables::PropertyDef {
                id: 1,
                label: "Strength".into(),
                kind: crate::rules::tables::PropertyKind::Attribute,
                min: 0.0,
                max: 1000.0,
                engine_link: 0,
            },
        );
        world
            .rules
            .items
            .get_mut(&sword)
            .expect("the item")
            .material = 39;
        world.rules.tables.material_types.insert(39, 14);
        world.rules.tables.material_rules.insert(
            14,
            [("reqprop1mod".to_string(), 20.0)].into_iter().collect(),
        );
        world
            .rules
            .set_base(hero, crate::rules::tables::STRENGTH, 25.0);
        assert_eq!(requirement_text(&world, sword, hero), "0;Strength 31;");
        world
            .rules
            .set_base(hero, crate::rules::tables::STRENGTH, 31.0);
        assert_eq!(requirement_text(&world, sword, hero), "1;Strength 31;");
    }

    #[test]
    fn an_item_publishes_its_material_for_the_name_line_the_movie_builds() {
        // The movie's item name is `Name (Material)` for a base item with ShowMaterial (the armour, the shields): its
        // `ItemUtils.MaterialType(token)` reads `<token>.MaterialType`, the blueprint's `Material` (a materialtypes
        // row). Without it the line is "Name ()" (the armour rows of the party inventory, pass 357).
        let (mut world, _, sword) = hero_with_sword();
        world
            .rules
            .items
            .get_mut(&sword)
            .expect("the sword")
            .material = 3;
        let token = "GUIInventory.PartyBackpackView.0.Item";
        let values = examine_values(&mut world, token, sword);
        let material = values
            .iter()
            .find(|(k, _)| *k == format!("{token}.MaterialType"))
            .map(|(_, v)| v.clone());
        assert_eq!(material, Some(number(3.0)), "the item's material row");
    }

    #[test]
    fn an_item_publishes_its_non_zero_stats_and_its_properties() {
        // The examine page's stat lines (ItemStatsList) ask GetItemStat for each stat; the item's non-zero ones are
        // published for the backend to answer, and its properties as the movie's `.Properties` and `.PropertyPowers`.
        let (mut world, _, sword) = hero_with_sword();
        world.rules.tables.item_stats.insert(
            0,
            crate::rules::tables::ItemStatDef {
                id: 0,
                damage: 6.0,
                ..Default::default()
            },
        );
        world
            .rules
            .tables
            .item_stat_labels
            .insert(2, "Damage".into());
        world
            .rules
            .tables
            .item_stat_labels
            .insert(1, "Armor".into());
        world
            .rules
            .items
            .get_mut(&sword)
            .expect("the sword")
            .properties = vec![
            crate::rules::items::ItemProperty {
                property_id: 17,
                power: 3,
                ..Default::default()
            },
            crate::rules::items::ItemProperty::default(),
        ];
        let token = "GUIInventory.PartyBackpackView.0.Item";
        let values = examine_values(&mut world, token, sword);
        let get = |key: String| {
            values
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(
            get(format!("Query.GetItemStat.{}.2", sword.0)),
            Some(number(6.0)),
            "the damage"
        );
        assert_eq!(
            get(format!("Query.GetItemStat.{}.1", sword.0)),
            None,
            "a zero stat is not published"
        );
        assert_eq!(get(format!("{token}.Properties.0")), Some(number(17.0)));
        assert_eq!(get(format!("{token}.PropertyPowers.0")), Some(number(3.0)));
        assert_eq!(
            get(format!("{token}.Properties.1")),
            None,
            "a property with no id is not listed"
        );
        // A socketed rune's property follows the blueprint's
        world
            .rules
            .items
            .get_mut(&sword)
            .expect("the sword")
            .rune_properties = vec![crate::rules::items::ItemProperty {
            property_id: 23,
            power: 2,
            ..Default::default()
        }];
        let values = examine_values(&mut world, token, sword);
        let get = |key: String| {
            values
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get(format!("{token}.Properties.1")), Some(number(23.0)));
        assert_eq!(get(format!("{token}.PropertyPowers.1")), Some(number(2.0)));
    }
}
