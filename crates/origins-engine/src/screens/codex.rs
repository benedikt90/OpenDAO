//! The codex. The game has no codex movie: the codex is a scene of `journal.gfx` (`SCENE_CODEX`), and its entries are
//! the `cod_*` plots (`dragonage::plot::codex_entries`), unlocked by their flags. The journal screen is fed with them
//! (`screens::journal::open` adds `codex::values`), so the codex tab lists the groups and entries.
//!
//! Not done: opening the journal at its codex scene. The scene is chosen by a non-empty `GUIJournal.NotificationCodex`
//! (the movie copies it to `Journal.AlertSelectCodex`, and `initialScene` takes the codex scene when it has a length).
//! With that value set the movie does not finish starting the scene in the port, even with no codex data (the headless
//! `--play` run times out). So the codex opens as the journal, on its quests tab, and the codex tab is one click away.
//! See NOTES "Codex".

use anyhow::Result;
use dragonage::plot::{CodexEntry, JournalQuest};

use super::game::GameScreens;
use super::journal;

/// The entry a codex would open on: the first unlocked one, if any.
pub fn first_unlocked(entries: &[CodexEntry]) -> Option<&CodexEntry> {
    entries.iter().find(|entry| !entry.locked)
}

/// Open the codex over the world: the journal with its codex groups fed (see the module note).
pub fn open(game: &mut GameScreens, quests: &[JournalQuest], entries: &[CodexEntry]) -> Result<()> {
    journal::open(game, quests, entries)
}

/// Open the journal on the codex entry a "Codex updated" alert named (`GUI.GoToCodex <resref>`).
pub fn open_at_entry(
    game: &mut GameScreens,
    quests: &[JournalQuest],
    entries: &[CodexEntry],
    resref: &str,
) -> Result<()> {
    let mut values = dragonage::screens_backend::journal::values(quests);
    values.extend(dragonage::screens_backend::codex::values_at_entry(
        entries, resref,
    ));
    journal::open_with(game, values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_unlocked_entry_is_the_one_a_codex_would_open_on() {
        let entries = [
            CodexEntry {
                resref: "cod_hidden".into(),
                locked: true,
                ..Default::default()
            },
            CodexEntry {
                resref: "cod_open".into(),
                locked: false,
                ..Default::default()
            },
        ];
        assert_eq!(
            first_unlocked(&entries).map(|e| e.resref.as_str()),
            Some("cod_open")
        );
        assert!(first_unlocked(&entries[..1]).is_none());
    }
}
