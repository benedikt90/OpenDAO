//! The store screen (`store.gfx`, OpenStore): what it reads from the game, and what it asks of the game.
//!
//! What the movie reads (verified in its constant pools, `tools gfx-as store`): `Store.Name`, `Store.MarkUp`,
//! `Store.MarkDown` (set as the screen starts, so they are the screen's defaults), `Party.Money.Total`, the party the
//! "comparing items to" list and the backpack bar read (`Party.Members.<n>`, `Party.BackpackSize`, `Party.BackpackMaxSize`,
//! `Party.BackpackSort`, `Party.Hero.ID`, `Party.Approval`), and the
//! lists `GUIStore.StoreView` (the stock) and `GUIStore.PartyBackpackView` (the party's items), each entry read
//! under `<list>.<n>.Item` as the inventory's are (see `inventory`).
//!
//! What it sends (verified): `Store.BuyItem` and `Store.SellItem`, each with the buyer, the item and the quantity
//! (the order of the arguments is not decoded, as for the inventory: [`command`] takes the item as the argument
//! that names an item). The price rule is in `crate::store`.

use flash::avm::HostValue;
use nwscript::ObjectId;

use super::inventory::{list, text, Category};
use crate::world::World;

/// The movie of the screen.
pub const MOVIE: &str = "store";
/// The stock of the store: its container's items.
pub const STOCK: &str = "GUIStore.StoreView";
/// The party's items, which the store takes in.
pub const BACKPACK: &str = "GUIStore.PartyBackpackView";

/// What the store screen is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    /// The store object (see `World::open_store`).
    pub store: ObjectId,
}

/// What the screen asked the game to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Buy `quantity` of `item` from the store for the party.
    Buy { item: ObjectId, quantity: i32 },
    /// Sell `quantity` of `item`, one of the party's, to the store.
    Sell { item: ObjectId, quantity: i32 },
}

/// The values the screen reads for `view`, with both lists whole. `world` is mutable only to resolve text from the
/// string tables.
pub fn values(world: &mut World, view: View) -> Vec<(String, HostValue)> {
    values_in(world, view, Category::All)
}

/// The values the screen reads for `view` while its category tab is `category`. The tabs send their number in
/// `GUIStore.SetItemListFilter` (verified in `store.gfx`: the All tab 0, then weapons 1, armour 2, accessories 3, other
/// 4, crafting 5, as the inventory's `Inventory.CATEGORY_*`; the plot tab is disabled and the buy-back and sell-back
/// tabs send 7); the exe's handler class is `GUIStore` (RTTI `MemberFunctionMessageHandler<GUIStore, SetItemListFilterMessage>`),
/// whose filter code was not read, so the categories are the inventory's (see [`Category::lists`]). Both lists
/// are filtered: the stock and the party's items.
pub fn values_in(world: &mut World, view: View, category: Category) -> Vec<(String, HostValue)> {
    values_tab(world, view, category, false)
}

/// Tab 7 pairs the Buy Back and Sell Back tabs. Each side lists reversible transactions this visit.
pub fn values_tab(
    world: &mut World,
    view: View,
    category: Category,
    buy_back: bool,
) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    // The title is the store's name, and the tag when the blueprint has no name
    let (name, mark_up, mark_down) = match world.store_def(view.store) {
        Some(def) if !def.name.is_empty() => (def.name.clone(), def.mark_up, def.mark_down),
        Some(def) => (def.tag.clone(), def.mark_up, def.mark_down),
        None => (String::new(), 100, 100),
    };
    let mark_up = world.game.int_or(view.store, "StoreMarkUp", mark_up);
    let mark_down = world.game.int_or(view.store, "StoreMarkDown", mark_down);
    out.push(("Store.Name".into(), text(&name)));
    out.push(("Store.MarkUp".into(), HostValue::Number(f64::from(mark_up))));
    out.push((
        "Store.MarkDown".into(),
        HostValue::Number(f64::from(mark_down)),
    ));
    // The party the "comparing items to" list and the backpack bar read (`store.gfx` reads `Party.Members.<n>`,
    // `Party.BackpackSize`, `Party.BackpackMaxSize`, `Party.BackpackSort`, `Party.Hero.ID`, `Party.Approval`): without them
    // the movie shows its own defaults ("Character Name", 100/100) when the store is the first screen opened.
    out.extend(super::inventory::backpack_values(world));
    out.extend(super::charrecord::party_values(world, &|_| None));
    out.extend(super::charrecord::pool_values(world));
    // The character the comparison list opens on (`GUI.SelectedChar.ID`, `.Name` and the worn items, which the movie
    // compares the stock with): the party leader
    if let Some(leader) = world.party_leader().or_else(|| world.hero()) {
        out.extend(super::charrecord::creature_values(
            world,
            leader,
            super::charrecord::SUBJECT,
        ));
    }
    let stock: Vec<ObjectId> = world
        .inventory_of(view.store)
        .into_iter()
        .flat_map(|inventory| inventory.all())
        .filter(|&item| category.lists(world, item))
        .filter(|&item| !buy_back || world.trade_flag(item) == crate::store::TradeFlag::JustSold)
        .collect();
    list(world, STOCK, &stock, &mut out);
    let mut pool: Vec<ObjectId> = world
        .party_pool()
        .into_iter()
        .filter(|&item| category.lists(world, item))
        .filter(|&item| !buy_back || world.trade_flag(item) == crate::store::TradeFlag::JustBought)
        .collect();
    super::inventory::sort_pool(world, &mut pool);
    list(world, BACKPACK, &pool, &mut out);
    out
}

/// The items the store holds.
pub fn stock_of(world: &World, store: ObjectId) -> Vec<ObjectId> {
    world
        .inventory_of(store)
        .map(|inventory| inventory.all().collect())
        .unwrap_or_default()
}

/// The prefix of the stack the split dialog is for: the dialog reads `<prefix>.Icon`, `.Cost` and `.StoreFlag` as it
/// starts (`popuplayer.gfx`, `Icon_mc_init` and `Money_mc_init`).
pub const SPLIT_STACK: &str = "GUIPopupLayer.ItemStack";

/// The fields of the item the split dialog is for, under [`SPLIT_STACK`].
pub fn split_stack_values(world: &mut World, item: ObjectId) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    super::inventory::item_fields(world, SPLIT_STACK, item, &mut out);
    out
}

/// The command a message of the store screen asks for. None for a message it does not handle.
pub fn command(world: &World, name: &str, args: &[String]) -> Option<Command> {
    let item = item_argument(world, args)?;
    let quantity = quantity_argument(world, args, item);
    match name {
        "Store.BuyItem" => Some(Command::Buy { item, quantity }),
        "Store.SellItem" => Some(Command::Sell { item, quantity }),
        _ => None,
    }
}

/// Carry out `command` for `view`. Returns a line for the log: the price, or why nothing was done.
pub fn apply(world: &mut World, view: View, command: Command) -> String {
    apply_with_feedback(world, view, command).0
}

/// Also return the store movie callback requested by a failed backpack transfer.
pub fn apply_with_feedback(
    world: &mut World,
    view: View,
    command: Command,
) -> (String, Option<&'static str>) {
    match command {
        Command::Buy { item, quantity } => match world.purchase(view.store, item, quantity) {
            Ok(price) => (format!("bought {quantity} of {} for {price}", item.0), None),
            Err(why) => {
                let callback = matches!(why, crate::store::PurchaseError::BackpackFull)
                    .then_some("Store.FlashFullOverlay");
                (format!("buy {}: {why}", item.0), callback)
            }
        },
        Command::Sell { item, quantity } => {
            let line = match world.sell_to_store(view.store, item, quantity) {
                Ok(price) => format!("sold {quantity} of {} for {price}", item.0),
                Err(why) => format!("sell {}: {why}", item.0),
            };
            (line, None)
        }
    }
}

/// The first argument that names an item object the port made.
fn item_argument(world: &World, args: &[String]) -> Option<ObjectId> {
    args.iter()
        .filter_map(|arg| arg.trim().parse::<i64>().ok())
        .filter(|&n| n > 0 && n <= i64::from(u32::MAX))
        .map(|n| ObjectId(n as u32))
        .find(|&id| world.rules.items.contains_key(&id))
}

/// The quantity the message asks for: the first number that is neither the item nor the hero (the buyer, which the
/// split dialog's message names too). A message with no quantity is for one item, as the movie sends it.
fn quantity_argument(world: &World, args: &[String], item: ObjectId) -> i32 {
    let hero = world.hero().map(|hero| i64::from(hero.0));
    args.iter()
        .filter_map(|arg| arg.trim().parse::<i64>().ok())
        .filter(|&n| n != i64::from(item.0) && Some(n) != hero)
        .find(|&n| n > 0 && n <= i64::from(i32::MAX))
        .map_or(1, |n| n as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{object_type, test_world, Object};

    fn list_values(world: &mut World, items: &[ObjectId]) -> Vec<(String, HostValue)> {
        let mut out = Vec::new();
        super::super::inventory::list(world, "L", items, &mut out);
        out
    }

    #[test]
    fn a_message_names_the_item_and_buy_or_sell() {
        let mut world = test_world();
        let chest = world.insert(Object::new(object_type::PLACEABLE, "shop"));
        let coin = world.create_item(chest, "gold", "", 5).unwrap();
        let id = coin.0.to_string();
        assert_eq!(
            command(&world, "Store.BuyItem", &[id.clone(), "1".into()]),
            Some(Command::Buy {
                item: coin,
                quantity: 1
            })
        );
        assert_eq!(
            command(&world, "Store.SellItem", &["1".into(), id]),
            Some(Command::Sell {
                item: coin,
                quantity: 1
            })
        );
        assert_eq!(command(&world, "Store.Other", &[]), None);
    }

    /// The split dialog's message names the item, the buyer and the quantity; the quantity is the number that is
    /// neither of the other two.
    #[test]
    fn a_split_message_names_the_quantity() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.set_hero_for_tests(hero);
        let chest = world.insert(Object::new(object_type::PLACEABLE, "shop"));
        let potion = world.create_item(chest, "potion", "", 5).unwrap();
        let args = [potion.0.to_string(), hero.0.to_string(), "3".to_string()];
        assert_eq!(
            command(&world, "Store.BuyItem", &args),
            Some(Command::Buy {
                item: potion,
                quantity: 3
            })
        );
    }

    /// The list's token carries the stack sizes: the movie's observer re-draws the rows only when the token changes,
    /// and a split sale (8 to 1) left the member ids as they were, so the row kept its old count (pass 650).
    #[test]
    fn a_list_token_changes_when_a_stack_does() {
        let mut world = test_world();
        let chest = world.insert(Object::new(object_type::PLACEABLE, "shop"));
        let potion = world.create_item(chest, "potion", "", 8).unwrap();
        let token = |world: &mut World| {
            let values = list_values(world, &[potion]);
            values.into_iter().find(|(name, _)| name == "L").unwrap().1
        };
        let before = token(&mut world);
        world.creation.items.get_mut(&potion).unwrap().stack = 1;
        assert_ne!(token(&mut world), before);
    }

    /// A category tab lists the stock and the party's items of its category only (`GUIStore.SetItemListFilter`).
    #[test]
    fn a_category_tab_filters_both_lists() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.set_hero_for_tests(hero);
        let store = world.insert(Object::new(object_type::PLACEABLE, "shop"));
        for (id, item_type) in [(2, 2), (9, 4)] {
            world.rules.tables.base_items.insert(
                id,
                crate::rules::items::BaseItemDef {
                    id,
                    item_type,
                    ..Default::default()
                },
            );
        }
        let sword = world.create_item(store, "sword", "sword", 1).unwrap();
        let armour = world.create_item(store, "armour", "armour", 1).unwrap();
        let pack_sword = world.create_item(hero, "mine", "mine", 1).unwrap();
        world.rules.items.get_mut(&sword).unwrap().base_item = 2;
        world.rules.items.get_mut(&armour).unwrap().base_item = 9;
        world.rules.items.get_mut(&pack_sword).unwrap().base_item = 2;
        let tags = |world: &mut World, category: Category, list: &str| -> Vec<String> {
            let values = values_in(world, View { store }, category);
            let mut tags: Vec<String> = values
                .iter()
                .filter(|(k, _)| k.starts_with(list) && k.ends_with(".Item.Tag"))
                .map(|(_, v)| format!("{v:?}"))
                .collect();
            tags.sort();
            tags
        };
        assert_eq!(tags(&mut world, Category::All, STOCK).len(), 2);
        assert_eq!(tags(&mut world, Category::Weapons, STOCK).len(), 1);
        assert_eq!(tags(&mut world, Category::Armor, STOCK).len(), 1);
        assert_eq!(tags(&mut world, Category::Weapons, BACKPACK).len(), 1);
        assert_eq!(tags(&mut world, Category::Armor, BACKPACK).len(), 0);
    }

    /// The buy-back tab lists only the items the party sold this visit, out of the store's stock.
    #[test]
    fn the_buy_back_tab_lists_only_what_was_sold() {
        let mut world = test_world();
        let store = world.insert(Object::new(object_type::PLACEABLE, "shop"));
        let ware = world.create_item(store, "ware", "ware", 1).unwrap();
        let sold = world.create_item(store, "sold", "sold", 1).unwrap();
        world.rules.stores.insert(store, Default::default());
        world.begin_store_visit(store);
        world.put_in_backpack(sold);
        world.sell_to_store(store, sold, 1).unwrap();
        let count = |world: &mut World, back: bool| {
            values_tab(world, View { store }, Category::All, back)
                .iter()
                .filter(|(k, _)| k.starts_with(STOCK) && k.ends_with(".Item.Tag"))
                .count()
        };
        assert_eq!(count(&mut world, false), 2);
        assert_eq!(count(&mut world, true), 1);
        world.end_store_visit();
        assert_eq!(count(&mut world, true), 0);
        assert_eq!(stock_of(&world, store), vec![ware, sold]);
    }

    /// The store is often the first screen opened, so it feeds the party its comparison list and backpack bar read: the
    /// window check (pass 695) showed the movie's own defaults ("Character Name", 100/100) when only the store was open.
    #[test]
    fn the_store_feeds_the_party_its_lists_read() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.set_hero_for_tests(hero);
        let store = world.insert(Object::new(object_type::PLACEABLE, "shop"));
        world.create_item(hero, "mine", "mine", 1).unwrap();
        let values = values_in(&mut world, View { store }, Category::All);
        let get = |name: &str| {
            values
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        assert_eq!(
            get("Party.Members.0"),
            Some(HostValue::Number(f64::from(hero.0)))
        );
        assert_eq!(
            get("Party.Hero.ID"),
            Some(HostValue::Number(f64::from(hero.0)))
        );
        assert_eq!(
            get("GUI.SelectedChar.ID"),
            Some(HostValue::Number(f64::from(hero.0)))
        );
        assert_eq!(get("Party.BackpackSize"), Some(HostValue::Number(1.0)));
        assert!(get("Party.BackpackMaxSize").is_some() && get("Party.BackpackSort").is_some());
    }

    /// The split dialog's stack fields are the item's, under the dialog's own prefix.
    #[test]
    fn the_split_stack_has_the_items_icon_and_cost() {
        let mut world = test_world();
        let chest = world.insert(Object::new(object_type::PLACEABLE, "shop"));
        let potion = world.create_item(chest, "potion", "", 8).unwrap();
        world.creation.items.get_mut(&potion).unwrap().cost = 25;
        let values = split_stack_values(&mut world, potion);
        let get = |field: &str| {
            values
                .iter()
                .find(|(name, _)| name == &format!("{SPLIT_STACK}.{field}"))
                .map(|(_, value)| value.clone())
        };
        assert_eq!(get("Cost"), Some(HostValue::Number(25.0)));
        assert_eq!(get("StackSize"), Some(HostValue::Number(8.0)));
        assert!(get("Icon").is_some() && get("StoreFlag").is_some());
    }
}
