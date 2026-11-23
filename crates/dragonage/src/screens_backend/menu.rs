//! The in-game menu (`mainmenu.gfx`, the Escape menu), and what the game gives it.
//!
//! The menu's buttons (verified in its constant pool and bytecode): Resume Game (`GameModeController.
//! HideGUIScreen`), Save Game and Load Game (`SaveLoad.SetSaveLoadMode` 1 or 2, then `PushGUIScreen
//! SaveLoad`), Options (`PushGUIScreen Options`), and Exit Game, which asks for confirmation and then
//! sends `GameModeController.ExitToStartMenuMessage`.
//!
//! Save is enabled only while `SaveLoad.SavingEnabled` is 1 (the movie reads it with `GetValue` when it
//! starts). The world provides this from the active game mode. The
//! start menu's Load Game is enabled while the saves folder holds a save (its `SaveLoad.HeroList` has a member,
//! see `start_menu_values`); the save list itself is `saveload`.

use flash::avm::HostValue;

use super::saveload;

/// Value the in-game menu reads on its first frame.
pub fn save_token(enabled: bool) -> (&'static str, HostValue) {
    (
        "SaveLoad.SavingEnabled",
        HostValue::Number(u8::from(enabled) as f64),
    )
}

/// The start menu (`startmenu2`) reads the heroes with saves when it starts.
/// Its Load Game button is enabled by `UpdateLoadButtons`, which runs from an observer of
/// the token `SaveLoad.HeroList`; the observer is told of the token's value once it is set, and the button is
/// enabled while the list has a member, so Load Game follows the saves folder.
pub fn start_menu_values() -> Vec<(String, HostValue)> {
    let slots = saveload::slot_views(&saveload::saves_folder());
    saveload::hero_values(&slots)
}

/// State read by the shared login widget in both the start and in-game menus.
pub fn logged_out_values() -> [(&'static str, HostValue); 2] {
    [
        ("OnlineFeatures.LoggedIn", HostValue::Number(0.0)),
        ("OnlineFeatures.AccountName", HostValue::String("".into())),
    ]
}
