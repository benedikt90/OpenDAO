//! The token feeds and request decoding of the in-game screens (`origins_engine::screens`): the floaty text,
//! the in-game menu and the tooltip channel. The screens themselves are movies; this module says what
//! the game gives them, and nothing here draws or knows about the window.
//!
//! The game modes are the values of `GameModeController.CurrentGameMode`. The constants are defined in
//! the movies (`GM_EXPLORE` and the others are set by the GUI's own code, verified in the constant pools
//! of the install's movies); the port uses them as the movies do.

pub mod areamap;
pub mod armycontrol;
pub mod chanters;
pub mod charrecord;
pub mod codex;
pub mod crafting;
pub mod death;
pub mod floaty;
pub mod inventory;
pub mod itemupgrade;
pub mod journal;
pub mod levelup;
pub mod menu;
pub mod party;
pub mod popup;
pub mod portrait_text;
pub mod saveload;
pub mod screenshots;
pub mod stats_floaty;
pub mod store;
pub mod tactics;
pub mod tooltips;

/// `GM_EXPLORE`: the world is played.
pub const GM_EXPLORE: f64 = 0.0;
/// `GM_GUI`: a GUI screen that takes the input is open.
pub const GM_GUI: f64 = 3.0;
/// `GM_DIALOG`: a conversation.
pub const GM_DIALOG: f64 = 4.0;
