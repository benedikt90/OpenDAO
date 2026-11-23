//! The chanters' board over the world (`chanters.gfx`): opened by ShowChantersGUI for a board, fed from the world each
//! frame, and its accept carried out in the world. The same life as the crafting screen (see `screens::crafting`).
//!
//! The data and the accept are `dragonage::chanters` and `dragonage::screens_backend::chanters`.

use std::collections::BTreeSet;

use anyhow::Result;
use dragonage::chanters::BoardRow;
use dragonage::guibackend::Message;
use dragonage::screens_backend::chanters::{self as backend, Command, MOVIE};
use dragonage::world::World;

use super::game::GameScreens;

/// The chanters' board as the play view keeps it.
#[derive(Default)]
pub struct Chanters {
    view: Option<View>,
    keys: BTreeSet<String>,
    defaults: BTreeSet<String>,
}

/// The board on the screen: its header, and the rows it listed when it opened. The rows are read once (they parse the
/// install's plots); the accepted state of each is read from the world every feed.
struct View {
    header: String,
    rows: Vec<BoardRow>,
}

impl Chanters {
    /// Open the board `board`. Returns how many rows it lists.
    pub fn open(&mut self, game: &mut GameScreens, world: &mut World, board: i32) -> Result<usize> {
        let header = world.chanter_header(board);
        let rows = world.chanter_rows(board);
        let values = backend::values(world, &header, &rows);
        let keys: BTreeSet<String> = values.iter().map(|(key, _)| key.clone()).collect();
        for stale in self.defaults.difference(&keys) {
            game.remove_default(stale);
        }
        for (key, value) in &values {
            game.set_default(key, value.clone());
        }
        self.defaults = keys;
        game.open(MOVIE)?;
        let count = rows.len();
        self.view = Some(View { header, rows });
        self.feed(game, world);
        Ok(count)
    }

    /// Set the screen's values from the world, and forget the board once the screen has gone.
    pub fn feed(&mut self, game: &mut GameScreens, world: &World) {
        if self.view.is_none() {
            return;
        }
        if !game.has_screen(MOVIE) {
            self.view = None;
            for stale in std::mem::take(&mut self.keys) {
                game.remove_value(&stale);
            }
            return;
        }
        let Some(view) = &self.view else {
            return;
        };
        let values = backend::values(world, &view.header, &view.rows);
        let keys: BTreeSet<String> = values.iter().map(|(key, _)| key.clone()).collect();
        for stale in self.keys.difference(&keys) {
            game.remove_value(stale);
        }
        for (key, value) in values {
            game.set_value(&key, value);
        }
        self.keys = keys;
    }

    /// Carry out the board's messages. Returns a line for each, for the log. The screen is fed again after an accept, so
    /// the row shows its seal at once.
    pub fn handle(
        &mut self,
        game: Option<&mut GameScreens>,
        world: &mut World,
        messages: &[Message],
    ) -> Vec<String> {
        let Some(view) = self.view.as_ref() else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        let mut closed = false;
        for message in messages {
            match backend::command(&message.name, &message.args) {
                Some(Command::Clear) => closed = true,
                Some(command) => lines.push(backend::apply(world, &view.rows, command)),
                None => {}
            }
        }
        if closed {
            self.view = None;
            lines.push("the board is closed".into());
        }
        if !lines.is_empty() {
            if let Some(game) = game {
                self.feed(game, world);
            }
        }
        lines
    }
}
