//! The death screen over the world: opened when the whole party is dead (`GameScreens` pauses the world while
//! it is open), or when a script asks for it (`ShowDeathScreen`). Its resume and quit buttons are answered
//! by the play view (`GameScreens::take_resurrect`, the start menu). Its data is `dragonage::screens_backend::death`.

use anyhow::Result;
use dragonage::screens_backend::{death, saveload};

use super::game::GameScreens;

/// The death screen's movie, by the name the scripts give it (`GUI_DEATH_SCREEN`).
pub const DEATH: &str = "deathscreen";

/// Open the death screen. `captured` selects the captured text rather than the killed one.
pub fn open(game: &mut GameScreens, captured: bool) -> Result<()> {
    let saves = saveload::slot_views(&saveload::saves_folder());
    // The values are the screen's defaults (`open_with`): its buttons read the save list while the movie starts (Load Last
    // Save and Load Game disable themselves on an empty list), and a value set before the screen is on display reaches
    // no screen. `open_changed` set them that way, so both buttons were off whatever the folder held (pass 590).
    let values: Vec<_> = death::values(captured, "", &saves)
        .into_iter()
        .filter_map(|(name, value)| value.map(|v| (name, v)))
        .collect();
    game.open_with(DEATH, &values)
}
