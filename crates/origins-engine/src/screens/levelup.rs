//! The level-up screen (`levelup.gfx`), opened for a creature with its level-up flag (the character
//! record's button, the portrait's `GUI.GoToLevelUp`). Its values are
//! `dragonage::screens_backend::levelup`, fed every frame while it is open.
//!
//! What the screen does is partly the game's: the purchases (attribute, skill, talent and
//! specialization points) are answered by the scripts' level-up path, which the port does not run
//! yet (see `gaps/progression-and-quests.md`, G2 and G4). The screen answers its own protocol:
//! `GUILevelUp.CharGenEnd` clears the creature's level-up flag, and the messages it sends are logged.

use anyhow::Result;
use dragonage::guibackend::Message;
use dragonage::screens_backend::levelup;
pub use dragonage::screens_backend::levelup::set_pending;
use dragonage::world::World;
use flash::avm::HostValue;
use nwscript::ObjectId;

use super::chains;
use super::game::GameScreens;
use crate::portrait;

/// The screen's name for `gui_manager::screen_movie`.
pub const SCREEN: &str = "LevelUp";

/// The values of the screen for creature `id`: the backend's, and the creature's picture (`CharGenCreature.Portrait`,
/// the head the portrait module renders; none until it is rendered, which the next frame's feed picks up).
fn values_of(game: &GameScreens, world: &mut World, id: ObjectId) -> Vec<(String, HostValue)> {
    let mut values = levelup::values(world, id);
    values.extend(levelup::queries(world, id));
    // The Skills, Talents and Spells lists of the creature's class (the movie's ability pages)
    let class = world.creature_property(id, 27, 1) as i32;
    let owned = world.creature_ability_list(id);
    let humanoid = world.creature_is_humanoid(id);
    for list in chains::ability_chains(world, "CharGenCreature", class, &owned, humanoid, |text| {
        game.talk_text(text)
    }) {
        values.extend(list.values);
    }
    if let Some(picture) = portrait::member_picture(world, id) {
        values.push((
            format!("{}.Portrait", levelup::CREATURE),
            HostValue::String(picture.as_str().into()),
        ));
    }
    values
}

/// Open the level-up screen for creature `id`.
pub fn open(game: &mut GameScreens, world: &mut World, id: ObjectId) -> Result<()> {
    let values = values_of(game, world, id);
    game.open_with(SCREEN, &values)?;
    game.set_subject(Some(id));
    game.level_up_of = Some(id);
    Ok(())
}

/// Feed the level-up screen's creature while it is on display. When the screen closes with its level-up
/// still open, the level-up is finished: the movie's Play button ends the movie without sending
/// `GUILevelUp.CharGenEnd` (its FinishScene is not reached from the talent page; verified headless), so the
/// closing is the completion the port answers.
pub fn feed(game: &mut GameScreens, world: &mut World) {
    if !game.shows(SCREEN) {
        if let Some(id) = game.level_up_of.take() {
            levelup::finish(world, id);
        }
        return;
    }
    if let Some(id) = game.subject() {
        let values = values_of(game, world, id);
        game.feed(&values);
    }
}

/// The creature a level-up message is about: its first argument, or the screen's subject.
fn creature_of(game: &GameScreens, message: &Message) -> Option<ObjectId> {
    message
        .args
        .first()
        .and_then(|a| a.parse::<f64>().ok())
        .map(|id| ObjectId(id as u32))
        .or(game.subject())
}

/// The integer argument `i` of a message (0 when missing).
fn number(message: &Message, i: usize) -> i32 {
    message
        .args
        .get(i)
        .and_then(|a| a.parse::<f64>().ok())
        .map_or(0, |v| v as i32)
}

/// Answer the level-up messages a screen sent. `GUILevelUp.CharGenEnd` finishes the level-up; the
/// purchases are the scripts' (`sys_chargen`, events 50 and 51) on the screen's creature. Returns true
/// when the message was answered here.
///
/// The argument layout: an attribute is `(creature, attribute, points)`; a talent or skill is
/// `(creature, ability, 0)` (the level-up's ability screen, verified in the window log). A specialization
/// comes from the level-up movie's own message (`GUILevelUp.CharGenAssignAbility`: (creature, ability, 1),
/// verified in the window with `SPC_ASSASSIN` unlocked, ["2", "4014", "1"]; without the achievement the
/// icon sends nothing), a talent or skill from the shared ability screen (`GUICharGen.CharGenAssignAbility`).
pub fn answer(game: &mut GameScreens, world: &mut World, message: &Message) -> bool {
    match message.name.as_str() {
        "GUICharGen.CharGenAssignAttribute" => {
            if let Some(id) = game.subject() {
                levelup::assign_attribute(world, id, number(message, 1), number(message, 2));
            }
            true
        }
        // The shared ability screen sends `(creature, ability, 0)` on the level-up (verified in the window log:
        // ["2", "100000", "0"]); the trailing 0 is not the ability. A negative ability takes it back.
        "GUICharGen.CharGenAssignAbility" => {
            if let Some(id) = game.subject() {
                levelup::assign_ability(world, id, number(message, 1).abs(), false);
            }
            true
        }
        // The specialization buttons send `(creature, ability, 1)`, the ability signed (negative: unlearn,
        // from `UnspendSpecializationPoint`). The script decides learn or unlearn from HasAbility.
        "GUILevelUp.CharGenAssignAbility" => {
            if let Some(id) = game.subject() {
                levelup::assign_ability(world, id, number(message, 1).abs(), true);
            }
            true
        }
        "GUILevelUp.CharGenStart" => {
            if let Some(id) = creature_of(game, message) {
                levelup::start(world, id);
            }
            true
        }
        // The Auto button: the movie then closes the screen, which finishes the level
        "GUILevelUp.AutoLevelUp" => {
            if let Some(id) = creature_of(game, message) {
                levelup::auto_level_up(world, id);
            }
            true
        }
        "GUILevelUp.CharGenEnd" => {
            game.level_up_of = None;
            if let Some(id) = creature_of(game, message) {
                levelup::finish(world, id);
            }
            true
        }
        _ => false,
    }
}
