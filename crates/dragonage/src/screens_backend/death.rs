//! The death screen's data (`deathscreen.gfx`). The screen reads whether the party was captured or
//! killed (`Party.CapturedOnDeath`, which selects its text) and the death hint (`GUIDeath.DeathHint`).
//! Its Load buttons (Load Last Save, Load Game) are disabled while the save list (`SaveLoad.SaveFileList`)
//! has no member (the movie's `GetNumMembers() == 0` test, verified in its `deathscreen` script at
//! `LoadGame_mc_init` and the resume init). An unset token counts as neither, so the buttons stay enabled:
//! the list is set from the saves folder, as the save screen sets it. Its buttons send
//! `GameModeController.DeathResurrectPartyMessage` (resume), `SaveLoad.ResumeGame` (Load Last Save),
//! `SaveLoad.SetSaveLoadMode` and `GameModeController.PushGUIScreen` (Load Game) and
//! `GameModeController.ShutDownToStartMenuMessage` (quit).

use flash::avm::HostValue;

use super::saveload::{self, SlotView};

/// `Party.CapturedOnDeath`.
pub const CAPTURED: &str = "Party.CapturedOnDeath";
/// `GUIDeath.DeathHint`.
pub const HINT: &str = "GUIDeath.DeathHint";

/// The attribute values of the death screen. `captured` selects the captured text; `hint` is the death
/// hint shown under it (empty for none); `saves` is the saves folder's list (the Load buttons' test).
pub fn values(captured: bool, hint: &str, saves: &[SlotView]) -> Vec<(String, Option<HostValue>)> {
    let mut values = vec![
        (
            CAPTURED.to_string(),
            Some(HostValue::Number(if captured { 1.0 } else { 0.0 })),
        ),
        (HINT.to_string(), Some(HostValue::String(hint.into()))),
    ];
    // The save list only: its members and token (the screen's own area and hero values are not its to set)
    values.extend(
        saveload::values(saveload::LOAD_MODE, saves, "", "")
            .into_iter()
            .filter(|(name, _)| name.starts_with(saveload::LIST))
            .map(|(name, value)| (name, Some(value))),
    );
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_party_is_captured_or_killed() {
        let captured = values(true, "", &[]);
        assert_eq!(
            captured[0],
            (CAPTURED.to_string(), Some(HostValue::Number(1.0)))
        );
        assert_eq!(values(false, "x", &[])[0].1, Some(HostValue::Number(0.0)));
    }

    #[test]
    fn the_load_buttons_follow_the_save_list() {
        // An empty folder gives an empty token (the buttons' zero-member test), a save gives a member
        let none = values(true, "", &[]);
        assert!(none.contains(&(
            saveload::LIST.to_string(),
            Some(HostValue::String("".into()))
        )));
        let slot = SlotView {
            number: 2,
            kind: 0,
            name: "Hero".into(),
            area: String::new(),
            time_played: String::new(),
            last_played: "2026-11-01 12:00".into(),
            screenshot: None,
            level: 5,
            class: 1,
            story: String::new(),
        };
        let some = values(true, "", &[slot]);
        assert!(some
            .iter()
            .any(|(name, _)| name == &format!("{}.0.Name", saveload::LIST)));
        assert!(some.iter().all(|(name, _)| !name.starts_with("Area.")));
    }
}
