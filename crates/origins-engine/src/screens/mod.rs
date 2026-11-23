//! The in-game screens of the play view: the stack of GUI screens over the world (the Escape menu, the
//! screens the scripts' UI routines open) and the floaty text the scripts show over the objects. The
//! movies are `GuiManager` screens; the game's data for them is `dragonage::screens_backend`.
//!
//! The dispatch of the world's requests to these is `play::Play::open_request`.

pub mod abilities;
pub mod areamap;
pub mod chains;
pub mod chanters;
pub mod charrecord;
pub mod codex;
pub mod crafting;
pub mod death;
pub mod floaty;
pub mod game;
pub mod inventory;
pub mod itemupgrade;
pub mod journal;
pub mod levelup;
pub mod loading;
pub(crate) mod map_images;
pub mod party;
pub mod popup;
pub mod store;
pub mod subtitles;
pub mod tactics;
pub mod worldmap;

pub use floaty::Floaties;
pub use game::GameScreens;
