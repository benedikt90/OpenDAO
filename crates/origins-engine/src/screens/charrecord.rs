//! The character record (`characterrecord.gfx`), opened by the C key on the party's lead, and fed
//! from the world while it is open. Its values are `dragonage::screens_backend::charrecord`.
//!
//! The record's level-up button sends `GUI.GoToLevelUp` (see `screens::levelup`); its Close button
//! sends `GUI.HideFullScreenGUI`, which the stack answers.

use anyhow::Result;
use dragonage::screens_backend::charrecord;
use dragonage::world::World;
use nwscript::ObjectId;

use super::game::GameScreens;
use super::inventory::show_paperdoll;

/// The screen's name for `gui_manager::screen_movie`.
pub const SCREEN: &str = "CharacterRecord";

/// Open the character record of `subject`, with its values set before it starts.
pub fn open(game: &mut GameScreens, world: &mut World, subject: ObjectId) -> Result<()> {
    let values = charrecord::values(world, subject, &|id| game.talk_text(id));
    game.open_with(SCREEN, &values)?;
    game.set_subject(Some(subject));
    Ok(())
}

/// Feed the open screens' creature from the world, once a frame. The subject is cleared when no screen
/// is open any more.
pub fn feed(game: &mut GameScreens, world: &mut World) {
    let Some(subject) = game.subject() else {
        return;
    };
    if !game.modal() {
        game.set_subject(None);
        return;
    }
    let values = charrecord::values(world, subject, &|id| game.talk_text(id));
    // The effect and pool entries are set, and the ones past the current count are unset (the feed only sets)
    let stale: Vec<String> = charrecord::stale_effect_keys(
        charrecord::SUBJECT,
        charrecord::effect_count(world, subject),
    )
    .into_iter()
    .chain(charrecord::stale_pool_keys(world.pool_members().len()))
    .collect();
    game.feed(&values);
    for key in &stale {
        game.screens_mut().remove_value(key);
    }
    show_paperdoll(game, world, subject, SCREEN, PAPERDOLL);
}

/// The character id of the paper doll clip of `characterrecord.gfx` (sprite 275, placed unnamed): see
/// `screens::inventory::PAPERDOLL` for the window.
const PAPERDOLL: u16 = 275;
