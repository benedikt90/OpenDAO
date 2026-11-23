//! The store screen over the world (`store.gfx`): opened by OpenStore for a store object, fed from the world
//! each frame, and its buy and sell requests carried out in the world. The same life as the inventory screen
//! (see `screens::inventory`): the values are the screen's defaults before it opens, then set on it each frame.

use std::collections::BTreeSet;

use anyhow::Result;
use dragonage::guibackend::Message;
use dragonage::screens_backend::inventory::Category;
use dragonage::screens_backend::store::{self as backend, View, MOVIE};
use dragonage::world::World;
use flash::avm::HostValue;
use nwscript::ObjectId;

use super::game::GameScreens;

/// The screen's values: the backend's, with the store's name from the talk table when the blueprint names it by
/// reference (the backend has no talk table).
fn screen_values(
    game: &mut GameScreens,
    world: &mut World,
    view: View,
    category: Category,
    buy_back: bool,
) -> Vec<(String, HostValue)> {
    let mut values = backend::values_tab(world, view, category, buy_back);
    let name_ref = world.store_def(view.store).and_then(|def| def.name_ref);
    if let Some(text) = name_ref.and_then(|id| game.screens_mut().talk_text(id)) {
        for (key, value) in values.iter_mut() {
            if key == "Store.Name" {
                *value = HostValue::String(text.as_str().into());
            }
        }
    }
    values
}

/// The store screen as the play view keeps it.
#[derive(Default)]
pub struct Store {
    view: Option<View>,
    keys: BTreeSet<String>,
    defaults: BTreeSet<String>,
    /// The category tab the lists show (`GUIStore.SetItemListFilter`).
    category: Category,
    /// The paired Buy Back and Sell Back tabs (tab 7).
    buy_back: bool,
}

impl Store {
    /// Open the screen for the store object `view.store`, with its values.
    pub fn open(&mut self, game: &mut GameScreens, world: &mut World, view: View) -> Result<()> {
        // The tabs open on All
        self.category = Category::All;
        self.buy_back = false;
        world.begin_store_visit(view.store);
        let values = screen_values(game, world, view, self.category, false);
        let keys: BTreeSet<String> = values.iter().map(|(key, _)| key.clone()).collect();
        for stale in self.defaults.difference(&keys) {
            game.remove_default(stale);
        }
        for (key, value) in &values {
            game.set_default(key, value.clone());
        }
        self.defaults = keys.clone();
        game.open(MOVIE)?;
        self.view = Some(view);
        self.keys = keys;
        self.feed(game, world);
        Ok(())
    }

    /// Set the screen's values from the world, and forget the view once the screen has gone.
    pub fn feed(&mut self, game: &mut GameScreens, world: &mut World) {
        let Some(view) = self.view else {
            return;
        };
        if !game.has_screen(MOVIE) {
            world.end_store_visit();
            self.view = None;
            self.keys.clear();
            return;
        }
        let values = screen_values(game, world, view, self.category, self.buy_back);
        let keys: BTreeSet<String> = values.iter().map(|(key, _)| key.clone()).collect();
        for stale in self.keys.difference(&keys) {
            game.remove_value(stale);
        }
        for (key, value) in values {
            game.set_value(&key, value);
        }
        self.keys = keys;
        // The split dialog opens next frame and reads its stack's icon and price as it starts
        if let Some(item) = game.pending_split() {
            for (key, value) in backend::split_stack_values(world, ObjectId(item)) {
                game.set_value(&key, value);
            }
        }
    }

    /// Carry out the buy and sell messages. Returns a line for each, for the log.
    pub fn handle(
        &mut self,
        mut game: Option<&mut GameScreens>,
        world: &mut World,
        messages: &[Message],
    ) -> Vec<String> {
        let Some(view) = self.view else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        for message in messages {
            if message.name == "GUIStore.SetBackpackSort" {
                if let Some(sort) = message.args.first().and_then(|a| a.trim().parse().ok()) {
                    world.set_backpack_sort(sort);
                    lines.push(format!("the backpack sorts by {sort}"));
                }
                continue;
            }
            if message.name == "GUIStore.SetItemListFilter" {
                let tab = message
                    .args
                    .first()
                    .and_then(|a| a.trim().parse::<i64>().ok());
                // The buy-back and sell-back tabs send 7: the stock list shows what the party sold this visit
                self.buy_back = tab == Some(7);
                match tab.and_then(Category::from_number) {
                    Some(category) => {
                        self.category = category;
                        lines.push(format!("the store lists {category:?}"));
                    }
                    None if self.buy_back => {
                        self.category = Category::All;
                        lines.push("the store lists its buy-back and sell-back items".into());
                    }
                    None => lines.push(format!("store tab {tab:?}: no list of its own")),
                }
                continue;
            }
            if let Some(command) = backend::command(world, &message.name, &message.args) {
                let (line, callback) = backend::apply_with_feedback(world, view, command);
                if let (Some(game), Some(function)) = (game.as_deref_mut(), callback) {
                    game.call_screen(MOVIE, function);
                }
                lines.push(line);
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_full_purchase_starts_the_retail_store_overlay() {
        use dragonage::script::host::DaHost;
        use nwscript::{FunctionContext, Host, Variable, VariableContainer};
        use std::sync::Arc;

        let path = std::env::var_os("DAO_PATH").expect("set DAO_PATH");
        let (resources, names) =
            aurora::dao::index_dao_with_names(std::path::Path::new(&path)).unwrap();
        let resources = Arc::new(resources);
        let mut game = GameScreens::new(resources.clone(), &names).unwrap();
        let mut world = World::new(resources);
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.enter_module_from_save(hero);
        world.set_party(vec![hero]);
        world.give_party_gold(1_000_000);
        let mut env = VariableContainer::default();
        let mut limit = FunctionContext {
            params: vec![Variable::Int(1), Variable::Object(hero)],
            params_specified: 2,
            ret: Variable::Void,
            caller: hero,
            triggerer: ObjectId::INVALID,
            env: &mut env,
        };
        DaHost::dao(&mut world)
            .call(405, &mut limit)
            .expect("SetMaxInventorySize");
        world.give_hero_item("gen_im_qck_health_101").unwrap();
        let merchant = world.open_store("den230sr_proprietor").unwrap();
        let manual = backend::stock_of(&world, merchant)
            .into_iter()
            .find(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.resref == "gen_im_manual_spirithealer")
            })
            .unwrap();
        let mut shop = Store::default();
        shop.open(&mut game, &mut world, View { store: merchant })
            .unwrap();
        for _ in 0..10 {
            game.update(33, (1024, 768));
        }
        let timer = "Store.m_nFullOverlayIntervalID";
        let before = game.eval_screen(MOVIE, timer);
        let lines = shop.handle(
            Some(&mut game),
            &mut world,
            &[Message {
                name: "Store.BuyItem".into(),
                args: vec![manual.0.to_string(), "1".into()],
            }],
        );
        assert!(lines[0].contains("backpack is full"), "{lines:?}");
        let after = game.eval_screen(MOVIE, timer);
        assert_ne!(after, before, "the retail movie starts its overlay timer");
        assert!(after.contains("Number"), "{after}");
        assert_eq!(world.party_gold(), 1_000_000);
        assert_eq!(world.owner_of(manual), Some(merchant));
    }
}
