//! The journal screen over the world (`journal.gfx`, the J key). Its quests come from the plots
//! (`World::journal_quests`), and its data is `dragonage::screens_backend::journal`. The codex is a scene of
//! the same movie (see `screens::codex`), opened with the same values.

use anyhow::Result;
use dragonage::plot::{CodexEntry, JournalQuest};
use dragonage::screens_backend::{codex, journal};
use flash::avm::HostValue;

use super::game::GameScreens;

/// The journal's movie, by the name the scripts give it (`GUI_JOURNAL`).
pub const JOURNAL: &str = "journal";

/// Open the journal with `quests` as its lists and `codex` as its codex groups (the codex tab). The values are
/// defaults for the movie being opened: the movie reads its lists and its notification values while it starts,
/// and `open_changed` would set them only on the screens already on display (the journal is not one yet). The
/// defaults are dropped after the movie has started; it keeps its own copies.
pub fn open(game: &mut GameScreens, quests: &[JournalQuest], codex: &[CodexEntry]) -> Result<()> {
    let mut values = journal::values(quests);
    values.extend(codex::values(codex));
    open_with(game, values)
}

/// Reflect the journal movie's SetValue calls when the player expands or collapses a group.
pub fn read_group_expansion(game: &GameScreens, world: &mut dragonage::world::World) {
    if !game.shows(JOURNAL) {
        return;
    }
    let enabled = |value| match value {
        HostValue::Boolean(v) => Some(v),
        HostValue::Number(v) => Some(v != 0.0),
        _ => None,
    };
    for i in 0..world.game().journal.groups.len() {
        let at = format!("Journal.PlotGroups.{i}");
        let HostValue::String(name) = game.screen_value(JOURNAL, &format!("{at}.ResRef")) else {
            break;
        };
        if let (Some(current), Some(completed)) = (
            enabled(game.screen_value(JOURNAL, &format!("{at}.ExpandedInCurrentQuests"))),
            enabled(game.screen_value(JOURNAL, &format!("{at}.ExpandedInCompletedQuests"))),
        ) {
            world.set_journal_group_expansion(&name, current, completed);
        }
    }
}

/// Open the journal on the quest a notification named (`GUI.GoToQuest`; see `journal::values_at_quest`).
pub fn open_at_quest(
    game: &mut GameScreens,
    quests: &[JournalQuest],
    codex: &[CodexEntry],
    resref: &str,
    completed: bool,
) -> Result<()> {
    let mut values = journal::values_at_quest(quests, resref, completed);
    values.extend(codex::values(codex));
    open_with(game, values)
}

/// Open the journal movie with `values` as its defaults (see [`open`]). The codex screen uses this with the
/// codex's selection added.
pub fn open_with(
    game: &mut GameScreens,
    mut values: Vec<(String, Option<HostValue>)>,
) -> Result<()> {
    values.extend(std::mem::take(&mut game.journal_history));
    for (name, value) in &values {
        match value {
            Some(value) => game.set_default(name, value.clone()),
            None => game.remove_default(name),
        }
    }
    let result = game.open(JOURNAL);
    for (name, _) in &values {
        game.remove_default(name);
    }
    result
}
