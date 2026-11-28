//! The Skills and the Spells and Talents screens (`abilities.gfx`, the K and P keys, the navbar's buttons): the
//! creature's abilities as pages of the book. One movie serves both pages; the value `GUI.AbilityScene` (1 talents,
//! 2 spells, 3 skills) picks the page (`AbilityScene.GetAbilityType`), and a class that uses mana shows spells where
//! the others show talents. The lists are the creature's chains (`GUI.SelectedChar.Stats.SkillChains`,
//! `TalentChains`, `SpellChains`, see `screens::chains`), read by the movie after it sends
//! `GameModeController.FindAbilityChains`. Pass 230.
//!
//! The book is for looking and for dragging an ability to the quickbar. Learning is the level-up screen's
//! (`screens::levelup`: the same icons there are in the chargen mode, where the Learn button shows with points to
//! spend); in the book the icon of an ability the creature has sends `GameModeController.PerformAbility` on a click.

use anyhow::Result;
use dragonage::hud_backend;
use dragonage::screens_backend::charrecord;
use dragonage::world::World;
use flash::avm::HostValue;
use nwscript::ObjectId;

use super::chains;
use super::game::GameScreens;

/// The screen's name for `gui_manager::screen_movie`.
pub const SCREEN: &str = "abilities";

/// `GUI.AbilityScene` of the skills page and of the talents page (`AbilityScene.SKILLS`, `TALENTS`).
pub const SKILLS: f64 = 3.0;
pub const TALENTS: f64 = 1.0;

/// The values of the screen for creature `id`: its record tokens, the chains under `GUI.SelectedChar` and the page.
fn values_of(
    game: &GameScreens,
    world: &mut World,
    id: ObjectId,
    page: f64,
) -> Vec<(String, HostValue)> {
    let mut values = charrecord::values(world, id, &|text| game.talk_text(text));
    let class = world.creature_property(id, 27, 1) as i32;
    let owned = world.creature_ability_list(id);
    let humanoid = world.creature_is_humanoid(id);
    for list in chains::ability_chains(
        world,
        charrecord::SUBJECT,
        class,
        &owned,
        humanoid,
        None,
        |text| game.talk_text(text),
    ) {
        values.extend(list.values);
    }
    // The book's own quickbar (`Quickbar_mc`, `m_sPlayerToken` `GUI.SelectedChar`) shows the subject's slots
    values.push((
        "GUI.SelectedChar.Stats.QuickbarLocked".into(),
        HostValue::Boolean(false),
    ));
    values.extend(hud_backend::quickslot_values(world, id));
    values.push(("GUI.AbilityScene".into(), HostValue::Number(page)));
    values.push((
        "GUI.SelectedChar.Tag".into(),
        HostValue::String(world.object(id).map_or("", |o| o.tag.as_str()).into()),
    ));
    values
}

/// Open the abilities screen on `page` (`SKILLS` or `TALENTS`) for `subject`.
pub fn open(game: &mut GameScreens, world: &mut World, subject: ObjectId, page: f64) -> Result<()> {
    let values = values_of(game, world, subject, page);
    game.open_with(SCREEN, &values)?;
    game.set_subject(Some(subject));
    Ok(())
}

/// Show the abilities of `subject` in the open screen (the character arrows): the values are set and the movie
/// loads the creature again (`AbilityScene.LoadNewCharacter`).
pub fn switch_to(game: &mut GameScreens, world: &mut World, subject: ObjectId, page: f64) {
    let values = values_of(game, world, subject, page);
    game.feed(&values);
    game.set_subject(Some(subject));
    game.call_screen(SCREEN, "AbilityScene.LoadNewCharacter");
}
