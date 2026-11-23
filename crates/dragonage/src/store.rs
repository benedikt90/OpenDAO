//! Stores: the merchants' blueprints (UTM), the store objects made from them, and the buy and sell rules.
//!
//! A UTM holds `MarkUp` and `MarkDown` (percent of the item's cost) and `StoreList`, a list of categories each
//! with an `ItemList` of stock blueprints. DAOrigins.exe (0x7eb6f0 and 0x7eb770) applies the
//! percentage to each unit and truncates before multiplying by quantity. During a visit, undoing a
//! purchase or a sale uses the same side of the price list as the original transaction.
//!
//! A store object is `object_type::STORE`. Its stock is its container (`Rules::containers`); its mark-up and
//! mark-down are the game ints `StoreMarkUp` and `StoreMarkDown` that the scripts read and set too.

use aurora::gff3::Struct as Gff3Struct;
use nwscript::ObjectId;

use crate::events::{Event, EventType};

use aurora::locstring::{Gender, Language};

use crate::rules::items::Stowed;
use crate::spawn::Placement;
use crate::world::{object_type, Object, World};

#[derive(Debug, thiserror::Error)]
pub(crate) enum PurchaseError {
    #[error("the backpack is full")]
    BackpackFull,
    #[error("{0}")]
    Refused(String),
}

/// The merchant clears both sides' transaction flags at the end of a visit (0x7ec9b5, 0x7ecaca).
#[derive(Default)]
pub(crate) struct StoreVisit {
    store: Option<ObjectId>,
    flags: crate::det::HashMap<ObjectId, TradeFlag>,
    returned: Vec<ObjectId>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TradeFlag {
    #[default]
    Ordinary = 0,
    JustBought = 1,
    JustSold = 2,
}

impl StoreVisit {
    pub(crate) fn forget(&mut self, id: ObjectId) {
        if self.store == Some(id) {
            *self = Self::default();
        } else {
            self.flags.remove(&id);
        }
    }

    fn set(&mut self, item: ObjectId, flag: TradeFlag) {
        if flag == TradeFlag::Ordinary {
            self.flags.remove(&item);
        } else {
            self.flags.insert(item, flag);
        }
    }
}

/// One line of a store's stock: an item blueprint, how many in a stack, and whether the store never runs out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StockLine {
    pub resref: String,
    pub stack: i32,
    pub infinite: bool,
}

/// A store as its UTM blueprint gives it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoreDef {
    /// The UTM blueprint the store was made from (set by [`World::open_store`]; empty for a def read on its own).
    pub resref: String,
    pub tag: String,
    /// The store's name as the screen's title shows it: the blueprint's `LocName` in English, "" when none.
    pub name: String,
    /// The talk table string of the `LocName` (when the blueprint names it by reference): the title's text is
    /// looked up in the talk table by the screen (`screens::store`), since a store has no talk table of its own.
    pub name_ref: Option<u32>,
    /// The percent of an item's cost the party pays to buy it. 100 when the blueprint has none (a guess).
    pub mark_up: i32,
    /// The percent of an item's cost the party gets for selling it. 100 when the blueprint has none (a guess).
    pub mark_down: i32,
    pub stock: Vec<StockLine>,
    /// The base items (`BaseItem` of each `WillNotBuy` entry) the store refuses to buy from the party.
    pub will_not_buy: Vec<i32>,
    /// The base items of `WillOnlyBuy`: when it is not empty the store buys these and no others.
    pub will_only_buy: Vec<i32>,
}

impl StoreDef {
    pub(crate) fn default_tag(&self) -> &str {
        if self.tag.is_empty() {
            &self.resref
        } else {
            &self.tag
        }
    }

    /// Whether the store buys an item of base item `base_item` (`WillNotBuy` / `WillOnlyBuy`, read by the exe's
    /// `0x7ebdd0`; the rule that a non-empty only-list excludes every other base item is GUESSED from the names).
    pub fn buys(&self, base_item: i32) -> bool {
        !self.will_not_buy.contains(&base_item)
            && (self.will_only_buy.is_empty() || self.will_only_buy.contains(&base_item))
    }
}

/// The `BaseItem` of each entry of a UTM list (`WillNotBuy`, `WillOnlyBuy`).
fn base_item_list(top: &Gff3Struct<'_>, label: &str) -> Vec<i32> {
    top.list(label)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get_sint("BaseItem").ok().flatten())
                .map(|id| id as i32)
                .collect()
        })
        .unwrap_or_default()
}

/// Read a UTM's top structure.
pub fn read_store(top: &Gff3Struct<'_>) -> StoreDef {
    let mut stock = Vec::new();
    if let Ok(categories) = top.list("StoreList") {
        for category in categories.iter() {
            let Ok(items) = category.list("ItemList") else {
                continue;
            };
            for item in items.iter() {
                let resref = item
                    .get_string("InventoryRes")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                if resref.is_empty() {
                    continue;
                }
                stock.push(StockLine {
                    resref,
                    stack: item
                        .get_sint("StackSize")
                        .ok()
                        .flatten()
                        .unwrap_or(1)
                        .max(1) as i32,
                    infinite: item.get_sint("Infinite").ok().flatten().unwrap_or(0) != 0,
                });
            }
        }
    }
    let loc_name = crate::object::locstring(top, "LocName");
    StoreDef {
        resref: String::new(),
        tag: top.get_string("Tag").ok().flatten().unwrap_or_default(),
        name: loc_name
            .get(Language::English as u32, Gender::Male)
            .unwrap_or_default()
            .to_string(),
        name_ref: (loc_name.str_ref != aurora::locstring::STRREF_INVALID)
            .then_some(loc_name.str_ref),
        mark_up: top.get_sint("MarkUp").ok().flatten().unwrap_or(100) as i32,
        mark_down: top.get_sint("MarkDown").ok().flatten().unwrap_or(100) as i32,
        stock,
        will_not_buy: base_item_list(top, "WillNotBuy"),
        will_only_buy: base_item_list(top, "WillOnlyBuy"),
    }
}

/// What the party pays to buy an item of `cost` from a store with `mark_up` percent: `trunc(cost * mark_up / 100)`.
pub fn buy_price(cost: i32, mark_up: i32) -> i32 {
    percent(cost, mark_up)
}

/// What the party gets for selling an item of `cost` to a store with `mark_down` percent: `trunc(cost * mark_down / 100)`.
pub fn sell_price(cost: i32, mark_down: i32) -> i32 {
    percent(cost, mark_down)
}

fn percent(cost: i32, percent: i32) -> i32 {
    (i64::from(cost) * i64::from(percent) / 100).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
        as i32
}

impl World {
    pub fn begin_store_visit(&mut self, store: ObjectId) {
        if self.rules.store_visit.store != Some(store) {
            self.end_store_visit();
            self.rules.store_visit.store = Some(store);
        }
    }

    pub fn end_store_visit(&mut self) {
        let visit = std::mem::take(&mut self.rules.store_visit);
        if visit.returned.is_empty() {
            return;
        }
        let Some(stock) = visit.store.and_then(|id| self.inventory_of(id)) else {
            return;
        };
        let stock: Vec<_> = stock.all().collect();
        // Keep buy-back items individually priced while the shop is open. On close,
        // Ostagar's returned flasks go back into the existing finite stock line.
        for item in visit.returned {
            let Some(index) = stock.iter().position(|&id| id == item) else {
                continue;
            };
            let Some(record) = self.rules.items.get(&item) else {
                continue;
            };
            let Some(limit) = self
                .rules
                .tables
                .base_item(record.base_item)
                .map(|b| b.max_stack)
                .filter(|&max| max > 1)
            else {
                continue;
            };
            let mut remaining = self.item_stack_of(item).unwrap_or(0);
            for &target in &stock[..index] {
                if self.infinite_stock(target)
                    || !self.stack_matches(item, target)
                    || self.item_cost(item) != self.item_cost(target)
                {
                    continue;
                }
                let old = self.item_stack_of(target).unwrap_or(0);
                let n = remaining.min((limit - old).max(0));
                if n == 0 {
                    continue;
                }
                self.set_item_stack(target, old + n);
                remaining -= n;
                if remaining == 0 {
                    self.destroy_object(item);
                    break;
                }
                self.set_item_stack(item, remaining);
            }
        }
    }

    pub(crate) fn trade_flag(&self, item: ObjectId) -> TradeFlag {
        self.rules
            .store_visit
            .flags
            .get(&item)
            .copied()
            .unwrap_or_default()
    }

    /// Make a store from the UTM blueprint `resref`: a store object with its mark-up, mark-down and stock (each
    /// stock line made as an item in the store's container). None if the blueprint cannot be read.
    pub fn open_store(&mut self, resref: &str) -> Option<ObjectId> {
        let mut def = self.store_blueprint(resref)?;
        let stock = std::mem::take(&mut def.stock);
        let store = self.insert_store(def, None);
        for line in &stock {
            if let Some(item) = self.create_item(store, &line.resref, "", line.stack) {
                self.game
                    .set_int(item, "InfiniteStock", i32::from(line.infinite));
            }
        }
        self.rules.stores.get_mut(&store)?.stock = stock;
        Some(store)
    }

    pub(crate) fn store_blueprint(&self, resref: &str) -> Option<StoreDef> {
        let gff = self.blueprint(resref, "utm", b"UTM ")?;
        let mut def = read_store(&gff.top());
        def.resref = resref.to_string();
        Some(def)
    }

    /// Create the merchant object before filling its container from either UTM or saved stock.
    pub(crate) fn insert_store(&mut self, def: StoreDef, instance_tag: Option<&str>) -> ObjectId {
        let tag = instance_tag
            .filter(|tag| !tag.is_empty())
            .unwrap_or_else(|| def.default_tag());
        let mut object = Object::new(object_type::STORE, tag);
        object.area = self.current_area();
        object.resref = def.resref.clone();
        let store = self.insert(object);
        self.game.set_int(store, "StoreMarkUp", def.mark_up);
        self.game.set_int(store, "StoreMarkDown", def.mark_down);
        // No UTM field names them (checked: the 50 blueprints); every record of Slot_5 holds -1 for both (no limit).
        self.game.set_int(store, "StoreMoney", -1);
        self.game.set_int(store, "StoreMaxBuyPrice", -1);
        self.rules.containers.entry(store).or_default();
        self.rules.stores.insert(store, def);
        store
    }

    /// The store object a player's open reaches (`play store`): the one an earlier open made from the same blueprint,
    /// with the stock it has left, else a new one ([`World::open_store`]). A store is an object of the world, not a
    /// list made at the click: no script restocks it (the UTM's `EventScript` `merchant_core` is a 23-byte `RETN`
    /// stub and the exe holds no restock string), so what the party bought stays gone until the world is made again
    /// (a load). The harness trades (`play buy`, `play sell`) keep making a store afresh: scenarios buy the same
    /// one-unit ware again and again.
    pub fn reopen_store(&mut self, resref: &str) -> Option<ObjectId> {
        let gff = self.blueprint(resref, "utm", b"UTM ")?;
        let tag = read_store(&gff.top()).tag;
        let tag = if tag.is_empty() { resref } else { &tag };
        match self.existing_store(tag) {
            Some(store) => Some(store),
            None => self.open_store(resref),
        }
    }

    /// What a save writes of the world's stores: each store's blueprint, percents and stock `(blueprint, stack)` (the stores
    /// opened this session, or made by a load). Gold and the will-not-buy lists are not modelled.
    pub fn store_saves(&self) -> Vec<(ObjectId, crate::save_session::StoreSave)> {
        let mut stores: Vec<(ObjectId, &StoreDef)> = self
            .rules
            .stores
            .iter()
            .filter(|(id, def)| !def.resref.is_empty() && self.inventory_of(**id).is_some())
            .map(|(id, def)| (*id, def))
            .collect();
        stores.sort_by_key(|(id, _)| id.0);
        stores
            .into_iter()
            .map(|(id, def)| {
                (
                    id,
                    crate::save_session::StoreSave {
                        resref: def.resref.clone(),
                        mark_up: self.game.int_or(id, "StoreMarkUp", def.mark_up),
                        mark_down: self.game.int_or(id, "StoreMarkDown", def.mark_down),
                        gold: self.store_gold(id),
                        max_buy: self.store_max_buy(id),
                        items: self
                            .inventory_of(id)
                            .map(|inventory| inventory.all().collect::<Vec<_>>())
                            .unwrap_or_default()
                            .into_iter()
                            .map(|item| {
                                let resref = self
                                    .rules
                                    .items
                                    .get(&item)
                                    .map(|record| record.resref.clone())
                                    .unwrap_or_default();
                                (resref, self.item_stack_of(item).unwrap_or(1).max(1))
                            })
                            .collect(),
                    },
                )
            })
            .collect()
    }

    /// A load's stores: each saved one is made from its blueprint (a blueprint the install lacks is skipped) with the saved
    /// percents, and its stock replaced by the saved stock, so what the party bought and sold stays. An infinite line of
    /// the blueprint is a saved item like another (the save wrote it).
    pub fn restore_stores(&mut self, saved: &[crate::save_session::StoreSave]) {
        for store in saved {
            let Some(id) = self.open_store(&store.resref) else {
                continue;
            };
            self.game.set_int(id, "StoreMarkUp", store.mark_up);
            self.game.set_int(id, "StoreMarkDown", store.mark_down);
            self.game.set_int(id, "StoreMoney", store.gold);
            self.game.set_int(id, "StoreMaxBuyPrice", store.max_buy);
            let stock: Vec<ObjectId> = self
                .inventory_of(id)
                .map(|inventory| inventory.all().collect())
                .unwrap_or_default();
            for item in stock {
                self.destroy_object(item);
            }
            for (resref, stack) in &store.items {
                self.create_item(id, resref, "", *stack);
            }
        }
    }

    /// The store object of `tag` the world still holds.
    fn existing_store(&self, tag: &str) -> Option<ObjectId> {
        self.rules
            .stores
            .iter()
            .filter(|(id, _)| {
                self.object(**id)
                    .is_some_and(|o| o.tag == tag && o.area == self.current_area())
                    && self.inventory_of(**id).is_some()
            })
            .map(|(id, _)| *id)
            .max_by_key(|id| id.0)
    }

    /// Harness trade (`play buy`/`play sell`): open the store of blueprint `store`, buy the stock item of
    /// blueprint `item` (or sell the backpack item of that blueprint), and report the price and the gold
    /// before and after.
    pub fn debug_trade(
        &mut self,
        store_resref: &str,
        item_resref: &str,
        buy: bool,
    ) -> Result<String, String> {
        let store = self
            .open_store(store_resref)
            .ok_or_else(|| format!("no store {store_resref}"))?;
        let by_resref = |w: &World, ids: Vec<ObjectId>| {
            ids.into_iter().find(|id| {
                w.rules
                    .items
                    .get(id)
                    .is_some_and(|r| r.resref == item_resref)
            })
        };
        let candidates: Vec<ObjectId> = if buy {
            self.inventory_of(store)
                .map(|inv| inv.all().collect())
                .unwrap_or_default()
        } else {
            self.party_pool()
        };
        let item = by_resref(self, candidates)
            .ok_or_else(|| format!("no {item_resref} to {}", if buy { "buy" } else { "sell" }))?;
        let before = self.party_gold();
        let price = if buy {
            self.buy_from_store(store, item, 1)?
        } else {
            self.sell_to_store(store, item, 1)?
        };
        let after = self.party_gold();
        Ok(format!("price {price}, gold {before} -> {after}"))
    }

    /// The store's cash (`StoreMoney`, the save's 16152): -1 is no limit, the value of a store nothing has set.
    pub fn store_gold(&self, store: ObjectId) -> i32 {
        self.game.int_or(store, "StoreMoney", -1)
    }

    /// The dearest single item the store buys (`StoreMaxBuyPrice`, the save's 16153): -1 is no cap.
    pub fn store_max_buy(&self, store: ObjectId) -> i32 {
        self.game.int_or(store, "StoreMaxBuyPrice", -1)
    }

    /// The definition of a store made by [`World::open_store`].
    pub fn store_def(&self, store: ObjectId) -> Option<&StoreDef> {
        self.rules.stores.get(&store)
    }

    /// Current unit value, shared by the merchant, item display and script routine GetItemValue.
    pub fn item_cost(&self, item: ObjectId) -> i32 {
        let (Some(info), Some(record)) =
            (self.creation.items.get(&item), self.rules.items.get(&item))
        else {
            return 0;
        };
        let entries = record
            .properties
            .iter()
            .filter(|p| !p.all_attributes || p.int0 == crate::rules::tables::STRENGTH)
            .map(|p| (p.property_id, p.power));
        self.rules
            .tables()
            .item_unit_value(
                record.base_item,
                info.cost,
                record.material,
                entries.chain(info.other_price_properties.iter().copied()),
            )
            .saturating_add(info.rune_value)
    }

    pub(crate) fn infinite_stock(&self, item: ObjectId) -> bool {
        self.game.int(item, "InfiniteStock") != 0
    }

    /// The party buys `quantity` units of `item` from `store`: the party pays [`buy_price`] a unit from its gold, and
    /// the units go to the party backpack. Part of a stack is split off (the rest stays in the store); an infinite
    /// stock line leaves the store's item where it is and sells a copy. Returns the price, or why the purchase
    /// failed (nothing changes then).
    pub fn buy_from_store(
        &mut self,
        store: ObjectId,
        item: ObjectId,
        quantity: i32,
    ) -> Result<i32, String> {
        self.purchase(store, item, quantity)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn purchase(
        &mut self,
        store: ObjectId,
        item: ObjectId,
        quantity: i32,
    ) -> Result<i32, PurchaseError> {
        self.begin_store_visit(store);
        let def = self
            .store_def(store)
            .ok_or_else(|| PurchaseError::Refused("no such store".into()))?;
        let in_store = self
            .inventory_of(store)
            .is_some_and(|inventory| inventory.contains(item));
        if !in_store {
            return Err(PurchaseError::Refused(format!(
                "item {} is not in the store",
                item.0
            )));
        }
        let record = self
            .rules
            .items
            .get(&item)
            .ok_or_else(|| PurchaseError::Refused("no such item".into()))?;
        let infinite = self.infinite_stock(item);
        let stack = self.item_stack_of(item).unwrap_or(1).max(1);
        if quantity < 1 || (!infinite && quantity > stack) {
            return Err(PurchaseError::Refused(format!(
                "{quantity} of {stack} is not a count the store has"
            )));
        }
        let buying_back = self.trade_flag(item) == TradeFlag::JustSold;
        let acquired_flag = if buying_back {
            TradeFlag::Ordinary
        } else {
            TradeFlag::JustBought
        };
        let rate = if buying_back {
            self.game.int_or(store, "StoreMarkDown", def.mark_down)
        } else {
            self.game.int_or(store, "StoreMarkUp", def.mark_up)
        };
        let price = buy_price(self.item_cost(item), rate)
            .checked_mul(quantity)
            .ok_or_else(|| PurchaseError::Refused("purchase price is out of range".into()))?;
        if price < 0 || self.party_gold() < price {
            return Err(PurchaseError::Refused(format!(
                "the party cannot pay {price}"
            )));
        }

        // The original checks funds first, then tries the transfer. A failed admission flashes
        // Store.FlashFullOverlay without a payment (0x7ecf00). Plan all merges before touching stock.
        let limit = self
            .rules
            .tables
            .base_item(record.base_item)
            .map(|def| def.max_stack.max(1));
        let bypass = record.base_item == World::CURRENCY_BASE_ITEM
            || crate::script::funcs_query::is_plot_of(self, item);
        let mut remaining = quantity;
        let mut fills = Vec::new();
        if let Some(max) = limit.filter(|&max| max > 1 && !bypass) {
            for target in self.party_pool() {
                if self.trade_flag(target) != acquired_flag || !self.stack_matches(item, target) {
                    continue;
                }
                let old = self.item_stack_of(target).unwrap_or(1);
                let add = remaining.min((max - old).max(0));
                if add > 0 {
                    fills.push((target, old + add));
                    remaining -= add;
                }
                if remaining == 0 {
                    break;
                }
            }
        }
        // Unknown base-item rows retain the stock's supplied stack as one item.
        let stack_limit = if bypass {
            quantity
        } else {
            limit.unwrap_or(quantity)
        };
        let slots = (remaining as u32).div_ceil(stack_limit as u32) as usize;
        let capacity = self.backpack_capacity();
        if !bypass
            && slots != 0
            && capacity >= 0
            && slots > (capacity as usize).saturating_sub(self.backpack_slots_used())
        {
            return Err(PurchaseError::BackpackFull);
        }

        // No callbacks run between validating the purchase and committing the gold and stock.
        self.spend_party_gold(price);
        let gold = self.store_gold(store);
        if gold >= 0 {
            self.game
                .set_int(store, "StoreMoney", gold.saturating_add(price));
        }
        let hero = self.hero().unwrap_or(ObjectId::INVALID);
        let whole = !infinite && quantity == stack;
        if !whole && !infinite {
            self.set_item_stack(item, stack - quantity);
        }
        for &(target, new_size) in &fills {
            self.set_item_stack(target, new_size);
            self.mark_new_item(target);
        }
        if remaining == 0 {
            if whole {
                self.fire_inventory_removed(item, store);
                self.destroy(item);
            }
            // The repository reports the destination stack as the acquired item. A single
            // purchase sends one acquisition even if several partial stacks were filled.
            if let Some(&(target, _)) = fills.last() {
                self.fire_inventory_added(target, hero);
            }
        }
        while remaining > 0 {
            let count = remaining.min(stack_limit);
            remaining -= count;
            // Preserve the original object for a whole purchase with units still to place.
            let part = if whole && remaining == 0 {
                self.set_item_stack(item, count);
                item
            } else {
                self.split_off(item, count)
            };
            self.rules.store_visit.set(part, acquired_flag);
            if remaining == 0 {
                self.take_into_backpack(part, hero);
            } else {
                self.put_in_backpack(part);
                self.mark_new_item(part);
            }
        }
        self.signal_money_changed(-price);
        Ok(price)
    }

    /// The native compatibility predicate (0x755cb0 / 0x755a70) compares the item tag and
    /// instance attributes before combining units. Preserve differences represented by the port.
    fn stack_matches(&self, item: ObjectId, target: ObjectId) -> bool {
        let (Some(a), Some(b)) = (self.rules.items.get(&item), self.rules.items.get(&target))
        else {
            return false;
        };
        self.object(item)
            .zip(self.object(target))
            .is_some_and(|(x, y)| x.tag == y.tag)
            && !self.is_default_ammunition(item)
            && !self.is_default_ammunition(target)
            && a.base_item == b.base_item
            && a.material == b.material
            && a.properties == b.properties
            && a.runes == b.runes
            && a.rune_properties == b.rune_properties
            && self.game.int(item, "ItemDamaged") == self.game.int(target, "ItemDamaged")
            && self.usable_item_ability(item) == self.usable_item_ability(target)
            && !crate::script::funcs_query::is_plot_of(self, target)
            && self.item_irremovable(item) == self.item_irremovable(target)
            && self.item_indestructible(item) == self.item_indestructible(target)
    }

    /// A new item of `quantity` units made like `item` (its blueprint and its cost): the part a purchase or a sale
    /// splits off a stack. The caller puts it somewhere.
    fn split_off(&mut self, item: ObjectId, quantity: i32) -> ObjectId {
        let record = self.rules.items.get(&item).cloned().unwrap_or_default();
        let object = self.object(item).expect("split item exists");
        let tag = object.tag.clone();
        let state = (
            object.vars.clone(),
            object.overrides.clone(),
            object.name.clone(),
        );
        let part = self.new_item(&record.resref, &tag, quantity, Placement::default());
        self.rules.items.insert(part, record);
        if let Some(mut template) = self.store_templates.get(&item).cloned() {
            template.set(16232, aurora::gff4_write::Value::Uint8(0));
            self.store_templates.insert(part, template);
        }
        if let Some(mut info) = self.creation.items.get(&item).cloned() {
            info.stack = quantity;
            self.creation.items.insert(part, info);
        }
        if let Some(object) = self.object_mut(part) {
            (object.vars, object.overrides, object.name) = state;
        }
        self.game.copy_item_values(item, part);
        part
    }

    /// The party sells `quantity` units of `item`, one of its stacks, to `store`: the store takes them into its
    /// stock (a part of a stack is split off the party's item) and the party gets [`sell_price`] a unit. Returns the
    /// price, or why the sale failed.
    pub fn sell_to_store(
        &mut self,
        store: ObjectId,
        item: ObjectId,
        quantity: i32,
    ) -> Result<i32, String> {
        self.begin_store_visit(store);
        let def = self
            .store_def(store)
            .ok_or_else(|| "no such store".to_string())?;
        if !self.party_pool().contains(&item) {
            return Err(format!("item {} is not the party's", item.0));
        }
        let stack = self.item_stack_of(item).unwrap_or(1).max(1);
        if quantity < 1 || quantity > stack {
            return Err(format!(
                "{quantity} of {stack} is not a count the party has"
            ));
        }
        let base_item = self
            .rules
            .items
            .get(&item)
            .map_or(0, |record| record.base_item);
        if !def.buys(base_item) {
            return Err(format!("the store does not buy item {}", item.0));
        }
        // A quest item cannot be sold (the Indestructible flag, a plot item's; GUESSED, see `World::item_indestructible`).
        if self.item_indestructible(item) {
            return Err(format!(
                "item {} is a quest item and cannot be sold",
                item.0
            ));
        }
        let refund = self.trade_flag(item) == TradeFlag::JustBought;
        let sold_flag = if refund {
            TradeFlag::Ordinary
        } else {
            TradeFlag::JustSold
        };
        let rate = if refund {
            self.game.int_or(store, "StoreMarkUp", def.mark_up)
        } else {
            self.game.int_or(store, "StoreMarkDown", def.mark_down)
        };
        let unit = sell_price(self.item_cost(item), rate);
        let price = unit
            .checked_mul(quantity)
            .ok_or("sale price is out of range")?;
        // GUESSED (the reader 0x7ebdd0 and the buy handler 0x7eb770 are not decoded): a store that has a cap (`>= 0`)
        // refuses an item dearer than it, and one that has cash (`>= 0`) refuses a sale it cannot pay and pays it out.
        let (gold, max_buy) = (self.store_gold(store), self.store_max_buy(store));
        if max_buy >= 0 && unit > max_buy {
            return Err(format!("the store pays no more than {max_buy} for an item"));
        }
        if gold >= 0 && price > gold {
            return Err(format!("the store has only {gold} gold"));
        }
        if quantity < stack {
            let part = self.split_off(item, quantity);
            if !self.move_item_to(part, store) {
                return Err(format!("item {} cannot go to the store", item.0));
            }
            self.rules.store_visit.returned.push(part);
            self.rules.store_visit.set(part, sold_flag);
            self.set_item_stack(item, stack - quantity);
        } else {
            if !self.move_item_to(item, store) {
                return Err(format!("item {} cannot go to the store", item.0));
            }
            self.rules.store_visit.returned.push(item);
            self.rules.store_visit.set(item, sold_flag);
            if let Some(hero) = self.hero() {
                self.fire_inventory_removed(item, hero);
            }
        }
        if gold >= 0 {
            self.game.set_int(store, "StoreMoney", gold - price);
        }
        self.give_party_gold(price);
        self.signal_money_changed(price);
        Ok(price)
    }

    /// PARTY_MONEY_CHANGED (99) to the module, the gold change as integer 0 (a sign for a payment and a sale). Only
    /// a store sends it: the save restore changes the money too, and does not. The exe's sender (0x62ff15) is not
    /// traced past this module call (todo-inventory.md 3.1), so the sign convention is a guess.
    fn signal_money_changed(&mut self, change: i32) {
        let (Some(module), Some(hero)) = (self.module(), self.hero()) else {
            return;
        };
        let mut event = Event::new(EventType::PARTY_MONEY_CHANGED, hero, module);
        event.set_int(0, change);
        self.signal_event(event, None);
    }

    /// StorePartyInventory: move the party's items (the pool) into the placeable or store `container`. Returns
    /// how many moved. The engine's rule for which items go is not decoded (ROUTINES 345): all of them are moved.
    pub fn store_party_items(&mut self, container: ObjectId) -> usize {
        let pool = self.party_pool();
        for &item in &pool {
            self.move_item_to(item, container);
        }
        pool.len()
    }

    /// RestorePartyInventory: move the items of `container` back into the party backpack. Returns how many moved.
    pub fn restore_party_items(&mut self, container: ObjectId) -> usize {
        let items: Vec<ObjectId> = self
            .inventory_of(container)
            .map(|inventory| inventory.all().collect())
            .unwrap_or_default();
        for &item in &items {
            self.put_in_backpack(item);
        }
        items.len()
    }

    /// StoreFollowerInventory: move everything `creature` holds into `container`, its worn items and the other weapon
    /// set's too (they come off first, and each remembers its slot and its weapon set on its item record). Returns how
    /// many moved. The engine's handler (0x665d50 -> 0x638eb0) is decoded only in shape (ROUTINES 346): the handler
    /// keeps a location record for each item of the creature's list and then moves the list (0x762e90); the port
    /// keeps the slot in `Item::stowed`. The captured Warden's gear goes this way (gaps/playthrough-blockers.md, pass 183).
    pub fn store_follower_items(&mut self, creature: ObjectId, container: ObjectId) -> usize {
        let set = self.active_weapon_set_of(creature);
        let items: Vec<ObjectId> = self
            .inventory_of(creature)
            .map(|inventory| inventory.all().collect())
            .unwrap_or_default();
        for &item in &items {
            let stowed = match self.equipped_slot(creature, item) {
                Some(slot) => Some(Stowed {
                    slot,
                    weapon_set: set,
                }),
                None => self
                    .inventory_of(creature)
                    .and_then(|inventory| {
                        inventory
                            .other_set
                            .iter()
                            .find(|(_, &id)| id == item)
                            .map(|(&slot, _)| slot)
                    })
                    .map(|slot| Stowed {
                        slot,
                        weapon_set: 1 - set,
                    }),
            };
            self.unequip_item_of(creature, item);
            if let Some(record) = self.rules.items.get_mut(&item) {
                record.stowed = stowed;
                record.stored_from = Some(creature);
            }
            self.move_item_to(item, container);
        }
        items.len()
    }

    /// RestoreFollowerInventory (handler 0x665e50 -> 0x639290, decoded in shape; the port's rule): move the items of
    /// `container` that `creature` stored to `creature` (what the container held of its own stays). An item that was worn when the store took it off goes back in its slot, when its
    /// weapon set is the creature's active set; one of the other set goes back into that set's slot; the others come
    /// back carried. Returns how many moved.
    pub fn restore_follower_items(&mut self, creature: ObjectId, container: ObjectId) -> usize {
        let set = self.active_weapon_set_of(creature);
        // Only what this creature stored comes back (0x639290 acts on the records whose owner is the creature); the
        // container's own contents stay. The Prelude's hut footlocker rolls a loot item at its spawn, and the hero
        // used to take it (a small wooden shield, carried, in the Redcliffe census chain).
        let items: Vec<ObjectId> = self
            .inventory_of(container)
            .map(|inventory| {
                inventory
                    .all()
                    .filter(|item| {
                        self.rules
                            .items
                            .get(item)
                            .is_some_and(|record| record.stored_from == Some(creature))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for &item in &items {
            let stowed = self.rules.items.get_mut(&item).and_then(|record| {
                record.stored_from = None;
                record.stowed.take()
            });
            self.move_item_to(item, creature);
            if let Some(Stowed { slot, weapon_set }) = stowed {
                if weapon_set == set {
                    self.equip_carried_item(creature, item, slot);
                } else {
                    self.stow_in_other_set(creature, item, slot);
                }
            }
        }
        items.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::test_world;

    #[test]
    fn the_price_truncates_each_unit_toward_zero() {
        assert_eq!(buy_price(100, 100), 100);
        assert_eq!(buy_price(37, 100), 37);
        assert_eq!(sell_price(100, 25), 25);
        assert_eq!(sell_price(10, 25), 2, "floor(10 * 25 / 100) is 2");
        assert_eq!(buy_price(7, 150), 10, "floor(7 * 150 / 100) is 10");
        assert_eq!(buy_price(0, 300), 0);
        assert_eq!(sell_price(7, -150), -10);
    }

    #[test]
    fn the_party_buys_and_sells_at_the_mark_up_and_mark_down() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.set_hero_for_tests(hero);
        let module = world.ensure_module();
        world.give_party_gold(100);
        let store = world.insert(Object::new(object_type::STORE, "store_test"));
        world.rules.containers.entry(store).or_default();
        world.rules.stores.insert(
            store,
            StoreDef {
                resref: "store_test".into(),
                tag: "store_test".into(),
                name: String::new(),
                name_ref: None,
                mark_up: 150,
                mark_down: 25,
                ..StoreDef::default()
            },
        );
        let potion = world.create_item(store, "potion", "", 1).unwrap();
        world.creation.items.get_mut(&potion).unwrap().cost = 40;
        assert_eq!(world.buy_from_store(store, potion, 1), Ok(60));
        assert_eq!(world.party_gold(), 40);
        assert!(world.in_backpack(potion));
        assert_eq!(world.sell_to_store(store, potion, 1), Ok(60));
        assert_eq!(world.party_gold(), 100);
        assert_eq!(world.owner_of(potion), Some(store));

        let dear = world.create_item(store, "dear", "", 1).unwrap();
        world.creation.items.get_mut(&dear).unwrap().cost = 1000;
        assert!(world.buy_from_store(store, dear, 1).is_err());
        assert_eq!(world.party_gold(), 100, "a refused purchase takes no gold");
        assert_eq!(world.owner_of(dear), Some(store));

        // The purchase and the sale each send PARTY_MONEY_CHANGED to the module; the refused purchase sends nothing.
        world.tick(0.0);
        let changed = world
            .dispatched
            .iter()
            .filter(|&&e| e == (module, EventType::PARTY_MONEY_CHANGED))
            .count();
        assert_eq!(changed, 2, "{:?}", world.dispatched);
    }

    /// Pass 767: a store refuses the base items of its `WillNotBuy`, and with a `WillOnlyBuy` buys nothing else.
    #[test]
    fn a_store_honours_its_buy_lists() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.set_hero_for_tests(hero);
        let store = world.insert(Object::new(object_type::STORE, "store_test"));
        world.rules.containers.entry(store).or_default();
        world.rules.stores.insert(
            store,
            StoreDef {
                tag: "store_test".into(),
                mark_down: 100,
                will_not_buy: vec![5],
                ..StoreDef::default()
            },
        );
        let sword = world.new_item("sword", "", 1, Placement::default());
        world.rules.items.get_mut(&sword).unwrap().base_item = 5;
        world.put_in_backpack(sword);
        assert!(world.sell_to_store(store, sword, 1).is_err());
        assert!(world.in_backpack(sword), "a refused sale moves nothing");
        // A plot (quest) item is never sold.
        world.object_mut(sword).unwrap().overrides.plot = Some(true);
        world
            .rules
            .stores
            .get_mut(&store)
            .unwrap()
            .will_not_buy
            .clear();
        assert!(world.sell_to_store(store, sword, 1).is_err());
        world.object_mut(sword).unwrap().overrides.plot = Some(false);
        let def = world.rules.stores.get_mut(&store).unwrap();
        def.will_not_buy.clear();
        def.will_only_buy = vec![7];
        assert!(world.sell_to_store(store, sword, 1).is_err());
        world.rules.stores.get_mut(&store).unwrap().will_only_buy = vec![5, 7];
        assert!(world.sell_to_store(store, sword, 1).is_ok());
    }

    /// Pass 786 (audit round 2, 2.5; GUESSED rule): a store with a cash limit pays only what it has and a store with a
    /// cap refuses an item dearer than it; -1 (the real saves' value) is no limit, and a purchase fills the store's cash.
    #[test]
    fn a_store_with_gold_and_a_cap_limits_what_it_buys() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.set_hero_for_tests(hero);
        let store = world.insert(Object::new(object_type::STORE, "store_test"));
        world.rules.containers.entry(store).or_default();
        world.rules.stores.insert(
            store,
            StoreDef {
                resref: "store_test".into(),
                tag: "store_test".into(),
                mark_down: 100,
                ..StoreDef::default()
            },
        );
        let sword = world.new_item("sword", "", 1, Placement::default());
        world.creation.items.get_mut(&sword).unwrap().cost = 3000;
        world.put_in_backpack(sword);
        assert_eq!(
            (world.store_gold(store), world.store_max_buy(store)),
            (-1, -1)
        );
        world.game.set_int(store, "StoreMaxBuyPrice", 500);
        assert!(
            world.sell_to_store(store, sword, 1).is_err(),
            "over the cap"
        );
        world.game.set_int(store, "StoreMaxBuyPrice", 5000);
        world.game.set_int(store, "StoreMoney", 2000);
        assert!(
            world.sell_to_store(store, sword, 1).is_err(),
            "more than it has"
        );
        assert!(world.in_backpack(sword));
        world.game.set_int(store, "StoreMoney", 3500);
        assert_eq!(world.sell_to_store(store, sword, 1), Ok(3000));
        assert_eq!(world.store_gold(store), 500);
        let have = world.party_gold();
        world.give_party_gold(100 - have);
        let potion = world.create_item(store, "potion", "", 1).unwrap();
        world.creation.items.get_mut(&potion).unwrap().cost = 40;
        world.rules.stores.get_mut(&store).unwrap().mark_up = 100;
        world.game.set_int(store, "StoreMarkUp", 100);
        assert_eq!(world.buy_from_store(store, potion, 1), Ok(40));
        assert_eq!(world.store_gold(store), 540, "a purchase fills the cash");
    }

    /// A player's second open of a store finds the first one's stock (the world holds the store; nothing restocks it).
    #[test]
    fn a_store_the_world_holds_is_found_again_by_its_tag() {
        let mut world = test_world();
        let store = world.insert(Object::new(object_type::STORE, "store_test"));
        world.rules.containers.entry(store).or_default();
        world.rules.stores.insert(
            store,
            StoreDef {
                resref: "store_test".into(),
                tag: "store_test".into(),
                ..StoreDef::default()
            },
        );
        assert_eq!(world.existing_store("store_test"), Some(store));
        assert_eq!(world.existing_store("store_other"), None);
        // a store made afresh by a harness trade with the same tag is the newer one: the later open reaches it
        let newer = world.insert(Object::new(object_type::STORE, "store_test"));
        world.rules.containers.entry(newer).or_default();
        world.rules.stores.insert(
            newer,
            StoreDef {
                resref: "store_test".into(),
                tag: "store_test".into(),
                ..StoreDef::default()
            },
        );
        assert_eq!(world.existing_store("store_test"), Some(newer));
    }

    #[test]
    fn a_full_store_purchase_is_atomic_and_uses_compatible_stack_space() {
        use crate::rules::items::BaseItemDef;
        use crate::screens_backend::store::{apply_with_feedback, Command, View};
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.join_party(hero);
        let module = world.ensure_module();
        world.game.set_int(hero, "MaxInventory", 1);
        world.give_party_gold(100);
        let store = world.insert(Object::new(object_type::STORE, "merchant"));
        world.rules.containers.entry(store).or_default();
        world.rules.stores.insert(
            store,
            StoreDef {
                mark_up: 100,
                ..Default::default()
            },
        );
        world.rules.tables.base_items.insert(
            20,
            BaseItemDef {
                id: 20,
                max_stack: 10,
                ..Default::default()
            },
        );
        let stock = world.create_item(store, "potion", "", 8).unwrap();
        world.creation.items.get_mut(&stock).unwrap().cost = 5;
        world.rules.items.get_mut(&stock).unwrap().base_item = 20;
        let carried = world.new_item("potion", "", 7, Placement::default());
        world.rules.items.get_mut(&carried).unwrap().base_item = 20;
        world.put_in_backpack(carried);
        let buy = |w: &mut World, quantity| {
            apply_with_feedback(
                w,
                View { store },
                Command::Buy {
                    item: stock,
                    quantity,
                },
            )
        };
        let full = Some("Store.FlashFullOverlay");
        assert_eq!(buy(&mut world, 4).1, full);
        assert_eq!(
            (
                world.party_gold(),
                world.item_stack_of(stock),
                world.item_stack_of(carried)
            ),
            (100, Some(8), Some(7))
        );
        assert_eq!(
            buy(&mut world, 1).1,
            full,
            "new purchases cannot merge into an ordinary stack"
        );
        world.rules.store_visit.set(carried, TradeFlag::JustBought);
        world.game.set_int(carried, "ItemDamaged", 1);
        assert_eq!(
            buy(&mut world, 1).1,
            full,
            "a damaged item has a different stack"
        );
        world.game.set_int(carried, "ItemDamaged", 0);
        world.game.set_int(carried, "DefaultAmmo", 1);
        assert_eq!(buy(&mut world, 1).1, full);
        world.game.set_int(carried, "DefaultAmmo", 0);
        assert_eq!(buy(&mut world, 2).1, None);
        assert_eq!(
            (
                world.party_gold(),
                world.item_stack_of(stock),
                world.item_stack_of(carried)
            ),
            (90, Some(6), Some(9))
        );
        world.game.set_int(hero, "MaxInventory", 2);
        assert_eq!(buy(&mut world, 3).1, None);
        assert_eq!(
            (
                world.party_gold(),
                world.item_stack_of(stock),
                world.item_stack_of(carried)
            ),
            (75, Some(3), Some(10))
        );
        let second = *world.backpack().carried.last().unwrap();
        assert_ne!(second, carried);
        assert_eq!(world.item_stack_of(second), Some(2));
        assert_eq!(world.rules.items[&second].base_item, 20);
        assert_eq!(buy(&mut world, 3).1, None);
        assert!(!world.contains(stock));
        assert_eq!(world.item_stack_of(second), Some(5));
        assert_eq!(world.party_gold(), 60);
        assert_eq!(world.backpack_slots_used(), 2);
        world.tick(0.0);
        assert_eq!(
            world
                .dispatched
                .iter()
                .filter(|&&event| event == (module, EventType::PARTY_MONEY_CHANGED))
                .count(),
            3
        );
    }

    #[test]
    fn infinite_wares_keep_their_stock_and_plot_items_and_copper_bypass_full_slots() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.join_party(hero);
        world.game.set_int(hero, "MaxInventory", 1);
        world.give_party_gold(20);
        let store = world.insert(Object::new(object_type::STORE, "merchant"));
        world.rules.containers.entry(store).or_default();
        world.rules.stores.insert(
            store,
            StoreDef {
                mark_up: 100,
                stock: vec![StockLine {
                    resref: "sword".into(),
                    stack: 1,
                    infinite: true,
                }],
                ..Default::default()
            },
        );
        let stock = world.create_item(store, "sword", "", 1).unwrap();
        world.game.set_int(stock, "InfiniteStock", 1);
        world.creation.items.get_mut(&stock).unwrap().cost = 5;
        assert_eq!(world.buy_from_store(store, stock, 1), Ok(5));
        assert!(matches!(
            world.purchase(store, stock, 1),
            Err(PurchaseError::BackpackFull)
        ));
        assert_eq!(world.party_gold(), 15);
        assert_eq!(world.item_stack_of(stock), Some(1));
        assert_eq!(world.owner_of(stock), Some(store));
        let plot = world.create_item(store, "quest", "", 1).unwrap();
        world.object_mut(plot).unwrap().overrides.plot = Some(true);
        assert_eq!(world.buy_from_store(store, plot, 1), Ok(0));
        assert!(world.in_backpack(plot));
        let copper = world.create_item(store, "coin", "", 3).unwrap();
        world.rules.items.get_mut(&copper).unwrap().base_item = World::CURRENCY_BASE_ITEM;
        assert_eq!(world.buy_from_store(store, copper, 3), Ok(0));
        assert_eq!(world.party_gold(), 18);
        assert!(!world.contains(copper));
        assert_eq!(world.backpack_slots_used(), 1);
    }

    /// A stack is bought and sold part by part: the price is per unit, and the part is split off its item, which keeps
    /// the rest (the store's stock, or the party's pool).
    #[test]
    fn a_stack_is_bought_and_sold_part_by_part() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.set_hero_for_tests(hero);
        world.give_party_gold(100);
        let store = world.insert(Object::new(object_type::STORE, "store_test"));
        world.rules.containers.entry(store).or_default();
        world.rules.stores.insert(
            store,
            StoreDef {
                resref: "store_test".into(),
                tag: "store_test".into(),
                name: String::new(),
                name_ref: None,
                mark_up: 100,
                mark_down: 50,
                ..StoreDef::default()
            },
        );
        let potions = world.create_item(store, "potion", "", 5).unwrap();
        world.creation.items.get_mut(&potions).unwrap().cost = 10;
        assert_eq!(world.buy_from_store(store, potions, 2), Ok(20));
        assert_eq!(world.party_gold(), 80);
        assert_eq!(
            world.item_stack_of(potions),
            Some(3),
            "the store keeps the rest"
        );
        let bought = world
            .party_pool()
            .into_iter()
            .find(|&id| world.item_stack_of(id) == Some(2));
        let bought = bought.expect("the two bought are in the party's pool");
        assert_eq!(world.sell_to_store(store, bought, 1), Ok(10));
        assert_eq!(world.party_gold(), 90);
        assert!(
            world.buy_from_store(store, potions, 4).is_err(),
            "only 3 are left"
        );
        assert_eq!(
            world.sell_to_store(store, bought, 2),
            Err("2 of 1 is not a count the party has".into())
        );
        world.end_store_visit();
        assert_eq!(
            world.sell_to_store(store, bought, 1),
            Ok(5),
            "the last unit moves the item itself"
        );
        assert_eq!(world.owner_of(bought), Some(store));
        assert_eq!(
            world.buy_from_store(store, bought, 1),
            Ok(5),
            "buy back at the sale price"
        );
        assert_eq!(world.trade_flag(bought) as i32, 0);
        world.game.set_int(store, "StoreMarkDown", 30);
        assert_eq!(world.sell_to_store(store, bought, 1), Ok(3));
        world.end_store_visit();
        world.game.set_int(store, "StoreMarkUp", 135);
        assert_eq!(
            world.buy_from_store(store, bought, 1),
            Ok(13),
            "a new visit uses live markup"
        );
    }

    #[test]
    fn party_items_go_into_a_container_and_come_back() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let coin = world.create_item(hero, "coin", "", 1).unwrap();
        assert_eq!(world.store_party_items(chest), 1);
        assert_eq!(world.owner_of(coin), Some(chest));
        assert_eq!(world.restore_party_items(chest), 1);
        assert!(world.in_backpack(coin));
    }

    #[test]
    fn a_followers_worn_and_carried_items_go_into_its_container_and_come_back() {
        use crate::rules::items::{slot, BaseItemDef};
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let coin = world.create_item(hero, "coin", "", 1).unwrap();
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::CHEST,
                ..Default::default()
            },
        );
        let armour = world.create_item(hero, "armour", "", 1).unwrap();
        assert!(world.equip_carried_item(hero, armour, slot::CHEST));
        assert_eq!(world.owner_of(armour), Some(hero));

        assert_eq!(world.store_follower_items(hero, chest), 2);
        assert_eq!(world.owner_of(coin), Some(chest));
        assert_eq!(
            world.owner_of(armour),
            Some(chest),
            "the worn item comes off and goes too"
        );
        assert_eq!(world.inventory_of(hero).unwrap().all().count(), 0);

        assert_eq!(world.restore_follower_items(hero, chest), 2);
        assert_eq!(world.owner_of(coin), Some(hero));
        assert_eq!(
            world.equipped_slot(hero, armour),
            Some(slot::CHEST),
            "the worn item goes back into the slot it came from"
        );
        assert_eq!(
            world.equipped_slot(hero, coin),
            None,
            "the carried item comes back carried"
        );
    }

    #[test]
    fn a_restore_leaves_the_containers_own_contents_in_it() {
        // The Prelude's hut footlocker rolls a loot item when it spawns; the hero's restore took it (pass 396)
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let other = world.insert(Object::new(object_type::CREATURE, "other"));
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let coin = world.create_item(hero, "coin", "", 1).unwrap();
        let loot = world.create_item(chest, "loot", "", 1).unwrap();
        let theirs = world.create_item(other, "theirs", "", 1).unwrap();
        assert_eq!(world.store_follower_items(hero, chest), 1);
        assert_eq!(world.store_follower_items(other, chest), 1);

        assert_eq!(world.restore_follower_items(hero, chest), 1);
        assert_eq!(world.owner_of(coin), Some(hero));
        assert_eq!(
            world.owner_of(loot),
            Some(chest),
            "the container's own loot stays"
        );
        assert_eq!(
            world.owner_of(theirs),
            Some(chest),
            "another creature's stored item stays"
        );
    }

    #[test]
    fn a_worn_item_of_the_other_weapon_set_comes_back_carried() {
        use crate::rules::items::{slot, BaseItemDef};
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::CHEST,
                ..Default::default()
            },
        );
        let armour = world.create_item(hero, "armour", "", 1).unwrap();
        assert!(world.equip_carried_item(hero, armour, slot::CHEST));
        world.rules.creatures.get_mut(&hero).unwrap().weapon_set = Some(0);

        assert_eq!(world.store_follower_items(hero, chest), 1);
        world.rules.creatures.get_mut(&hero).unwrap().weapon_set = Some(1);
        assert_eq!(world.restore_follower_items(hero, chest), 1);
        assert_eq!(world.owner_of(armour), Some(hero));
        assert_eq!(
            world.equipped_slot(hero, armour),
            None,
            "set 1 is not the active set, so the item is carried"
        );
    }

    #[test]
    fn a_stored_weapon_of_each_set_comes_back_to_its_set() {
        use crate::rules::items::{slot, BaseItemDef};
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: u32::MAX,
                ..Default::default()
            },
        );
        // The sword is worn in set 0, the bow is set 1's main hand
        let sword = world.create_item(hero, "sword", "", 1).unwrap();
        let bow = world.create_item(hero, "bow", "", 1).unwrap();
        assert!(world.equip_carried_item(hero, sword, slot::MAIN_HAND));
        assert!(world.stow_in_other_set(hero, bow, slot::MAIN_HAND));
        world.rules.creatures.get_mut(&hero).unwrap().weapon_set = Some(0);
        assert_eq!(world.store_follower_items(hero, chest), 2);
        // Back in set 0: the sword is worn again and the bow is the other set's
        assert_eq!(world.restore_follower_items(hero, chest), 2);
        let inventory = world.inventory_of(hero).unwrap();
        assert_eq!(inventory.equipped.get(&slot::MAIN_HAND), Some(&sword));
        assert_eq!(inventory.other_set.get(&slot::MAIN_HAND), Some(&bow));
        // Stored again and back in set 1: the bow is worn and the sword is the other set's
        world.store_follower_items(hero, chest);
        world.rules.creatures.get_mut(&hero).unwrap().weapon_set = Some(1);
        assert_eq!(world.restore_follower_items(hero, chest), 2);
        let inventory = world.inventory_of(hero).unwrap();
        assert_eq!(inventory.equipped.get(&slot::MAIN_HAND), Some(&bow));
        assert_eq!(inventory.other_set.get(&slot::MAIN_HAND), Some(&sword));
        assert!(inventory.carried.is_empty());
    }

    #[test]
    fn a_stowed_items_visual_ends_and_it_does_not_start_in_another_weapon_set() {
        use crate::effects_visual::WornVisualChange;
        use crate::rules::items::{slot, BaseItemDef};
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::CHEST,
                ..Default::default()
            },
        );
        let axe = world.create_item(hero, "axe", "", 1).unwrap();
        world.set_item_visual_rows(axe, vec![1067]);
        assert!(world.equip_carried_item(hero, axe, slot::CHEST));
        assert_eq!(
            world.take_worn_visual_changes(),
            [WornVisualChange {
                target: hero,
                vfx: 1067,
                start: true
            }],
            "wearing the axe starts its visual"
        );
        world.rules.creatures.get_mut(&hero).unwrap().weapon_set = Some(0);

        // Stored with its set: the visual ends
        assert_eq!(world.store_follower_items(hero, chest), 1);
        assert_eq!(
            world.take_worn_visual_changes(),
            [WornVisualChange {
                target: hero,
                vfx: 1067,
                start: false
            }]
        );
        // Restored into the other set: carried, so no visual starts
        world.rules.creatures.get_mut(&hero).unwrap().weapon_set = Some(1);
        assert_eq!(world.restore_follower_items(hero, chest), 1);
        assert!(world.take_worn_visual_changes().is_empty());
        // Worn again in the active set (the axe is carried now): its visual starts
        world.rules.creatures.get_mut(&hero).unwrap().weapon_set = Some(0);
        assert!(world.equip_carried_item(hero, axe, slot::CHEST));
        assert_eq!(
            world.take_worn_visual_changes(),
            [WornVisualChange {
                target: hero,
                vfx: 1067,
                start: true
            }]
        );
    }
}
