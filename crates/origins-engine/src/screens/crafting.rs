//! The crafting screen over the world (`crafting.gfx`): opened by ShowCraftingGUI, fed from the world each frame, and
//! its craft requests carried out in the world. The same life as the store screen (see `screens::store`): the values
//! are the screen's defaults before it opens, then set on it each frame.
//!
//! The data and the craft are `dragonage::screens_backend::crafting` and `dragonage::rules::crafting`.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use dragonage::guibackend::Message;
use dragonage::rules::crafting::{self, Group};
use dragonage::screens_backend::crafting::{self as backend, Blueprint, View, MOVIE};
use dragonage::world::World;
use flash::avm::HostValue;
use nwscript::ObjectId;

use super::game::GameScreens;

/// The crafting screen as the play view keeps it.
#[derive(Default)]
pub struct Crafting {
    view: Option<View>,
    keys: BTreeSet<String>,
    defaults: BTreeSet<String>,
    /// The text and icons of the blueprints the recipes name, read when the screen opened.
    blueprints: BTreeMap<String, Blueprint>,
    /// The tab the movie showed last (its own `GUICrafting.Skill` as it was while on display), kept across openings.
    last: Option<Group>,
}

impl Crafting {
    /// Open the screen for the crafter `owner`, on the tab of the skill ability the script named (`ability`, see
    /// `backend::opening` for the fallback).
    pub fn open(
        &mut self,
        game: &mut GameScreens,
        world: &mut World,
        owner: ObjectId,
        ability: i32,
    ) -> Result<()> {
        let view = backend::opening(world, owner, ability, self.last);
        let resrefs = world.recipe_resrefs();
        self.blueprints = backend::blueprints(world, &resrefs);
        let start = backend::start_values(view);
        let values = backend::values(world, view, &self.blueprints);
        let keys: BTreeSet<String> = start
            .iter()
            .chain(values.iter())
            .map(|(key, _)| key.clone())
            .collect();
        for stale in self.defaults.difference(&keys) {
            game.remove_default(stale);
        }
        for (key, value) in start.iter().chain(values.iter()) {
            game.set_default(key, value.clone());
        }
        self.defaults = keys.clone();
        game.open(MOVIE)?;
        self.view = Some(view);
        self.keys = values.iter().map(|(key, _)| key.clone()).collect();
        self.feed(game, world);
        Ok(())
    }

    /// The rank id the open screen shows (`GUICrafting.Skill` as it was opened with), None when none is open.
    pub fn skill(&self) -> Option<i32> {
        self.view.map(|view| view.skill)
    }

    /// Set the screen's values from the world, and forget the view once the screen has gone.
    pub fn feed(&mut self, game: &mut GameScreens, world: &mut World) {
        let Some(view) = self.view else {
            return;
        };
        if !game.has_screen(MOVIE) {
            self.view = None;
            self.keys.clear();
            return;
        }
        // A tab click is the movie's own write of the token, so the value on display is the tab the player chose
        if let HostValue::Number(skill) = game.screen_value(MOVIE, backend::SKILL_TOKEN) {
            self.last = crafting::group_of(skill as i32).or(self.last);
        }
        let values = backend::values(world, view, &self.blueprints);
        let keys: BTreeSet<String> = values.iter().map(|(key, _)| key.clone()).collect();
        for stale in self.keys.difference(&keys) {
            game.remove_value(stale);
        }
        for (key, value) in values {
            game.set_value(&key, value);
        }
        self.keys = keys;
    }

    /// Carry out the craft messages. Returns a line for each, for the log.
    ///
    /// The movie refreshes its recipe list and its Create Item button in the same frame it sends the message,
    /// before the craft is carried out, so it reads the counts from before the craft. After a craft the screen's
    /// values are fed again and the movie's own `OnRecipeSelected` runs (as SetSelectedRecipe runs it), so the
    /// Create Item button is right at once. The ingredient rows refresh through the list's token observer: the list
    /// token changes with its counts (`screens_backend::crafting::values`), so the game delivers it on the next frame.
    pub fn handle(
        &mut self,
        game: Option<&mut GameScreens>,
        world: &mut World,
        messages: &[Message],
    ) -> Vec<String> {
        let Some(view) = self.view else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        for message in messages {
            if let Some(command) = backend::command(world, &message.name, &message.args, view.owner)
            {
                lines.push(backend::apply(world, view, command));
            }
        }
        if !lines.is_empty() {
            if let Some(game) = game {
                self.feed(game, world);
                game.call_screen(MOVIE, "Crafting.RefreshRecipes");
                game.call_screen(MOVIE, "Crafting.OnRecipeSelected");
            }
        }
        lines
    }
}

/// The tab a rank id belongs to, for the log (see `dragonage::rules::crafting::group_of`).
pub fn tab_name(group: Option<Group>) -> &'static str {
    match group {
        Some(Group::Traps) => "traps",
        Some(Group::Herbalism) => "herbalism",
        Some(Group::Poisons) => "poisons",
        Some(Group::Runes) => "runes",
        None => "none",
    }
}
