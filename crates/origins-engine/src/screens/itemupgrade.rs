//! The item upgrade screen over the world (`itemupgrade.gfx`): opened by OpenItemUpgradeGUI, fed from the world each
//! frame, and its attach and detach carried out in the world. The same life as the chanters' board (see
//! `screens::chanters`).
//!
//! The data and the commands are `dragonage::screens_backend::itemupgrade`.

use std::collections::BTreeSet;

use anyhow::Result;
use dragonage::guibackend::Message;
use dragonage::screens_backend::itemupgrade::{self as backend, MOVIE};
use dragonage::world::World;

use super::game::GameScreens;

/// The item upgrade screen as the play view keeps it: whether it is open, and the values it has set.
#[derive(Default)]
pub struct ItemUpgrade {
    open: bool,
    /// A rune went in or out: the movie drew its slots before the world had it (`ItemUpgrade.AttachRune` sends the message
    /// and redraws in the same call), so it draws them again once the values are set.
    redraw: bool,
    keys: BTreeSet<String>,
    defaults: BTreeSet<String>,
}

impl ItemUpgrade {
    /// Open the screen. The values are set as its defaults first: the movie lists the items while it starts.
    pub fn open(&mut self, game: &mut GameScreens, world: &mut World) -> Result<()> {
        let values = backend::values(world);
        let keys: BTreeSet<String> = values.iter().map(|(key, _)| key.clone()).collect();
        for stale in self.defaults.difference(&keys) {
            game.remove_default(stale);
        }
        for (key, value) in &values {
            game.set_default(key, value.clone());
        }
        self.defaults = keys;
        game.open(MOVIE)?;
        self.open = true;
        self.feed(game, world);
        Ok(())
    }

    /// Set the screen's values from the world, unset the ones it no longer has, and forget the screen once it has gone.
    pub fn feed(&mut self, game: &mut GameScreens, world: &mut World) {
        if !self.open {
            return;
        }
        if !game.has_screen(MOVIE) {
            self.open = false;
            for stale in std::mem::take(&mut self.keys) {
                game.remove_value(&stale);
            }
            return;
        }
        let values = backend::values(world);
        let keys: BTreeSet<String> = values.iter().map(|(key, _)| key.clone()).collect();
        for stale in self.keys.difference(&keys) {
            game.remove_value(stale);
        }
        for (key, value) in values {
            game.set_value(&key, value);
        }
        self.keys = keys;
        if std::mem::take(&mut self.redraw) {
            game.call_screen(MOVIE, "ItemUpgrade.UpdateUpgradePane");
        }
    }

    /// Carry out the screen's messages. Returns a line for each, for the log.
    pub fn handle(&mut self, world: &mut World, messages: &[Message]) -> Vec<String> {
        if !self.open {
            return Vec::new();
        }
        let mut lines = Vec::new();
        for message in messages {
            if let Some(command) = backend::command(world, &message.name, &message.args) {
                lines.push(backend::apply(world, command));
                self.redraw = true;
            }
        }
        lines
    }
}
