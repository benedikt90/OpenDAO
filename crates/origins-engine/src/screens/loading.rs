//! The loading screen between two areas (`load_town.gfx`). A script sets the hint with `SetLoadHint(row, _)`, where
//! the row is a row of `loadhints.gda` (verified: the routine's handler shows the hint, ROUTINES 322); the row's
//! `StrRef` is the tip's text. The screen is opened when an area transition is asked for, and closed once the new
//! area is built, so it is on display while the area loads (the window keeps the last frame it showed).
//!
//! The level hints are the same call: `UT_DoAreaTransition` (in `placeable_core` and its copies) picks the sheet of the
//! hero's level band and a random row, and passes the sheet as `SetLoadHint`'s second argument. `SetLoadImage` is a
//! no-op in the exe (handler 0x64e450 pops its string and destroys it), so there is no picture to draw. The movie's
//! other two pictures (`load_light`, `load_fade`) are black frames: a transition into or out of a Fade area or the camp
//! takes them (`screen_for`, GUESSED).

use dragonage::script::funcs_m2da::m2da_int_by_hash;
use dragonage::world::World;
use flash::avm::HostValue;

use super::game::GameScreens;

/// The loading screen, by the name the screens use (`Loading` in `gui_manager::screen_movie`, the movie `load_town`).
pub const MOVIE: &str = "Loading";
/// The attribute the movie shows its tip in.
pub const TEXT: &str = "GUILoading.LoadingText";
/// The column the handler reads the tip from: `StrRef`, by its hash (`SetLoadHint`, `DAOrigins.exe` 0x660ee0).
const STRREF_HASH: u32 = 0x4063_41be;

/// The talk-table reference of the tip in row `hint` of M2DA sheet `table`, if the row exists. `SetLoadHint(hint,
/// table)` reads the row of the sheet the script names (verified, handler 0x660ee0: the second argument defaults to
/// 206, `loadhints`; `UT_DoAreaTransition` passes 284, 277, 275 or 276 for the hero's level, the sheets of the level
/// bands, with a random row of `GetM2DARows`). A row without a text shows nothing, as the handler's `StrRef` test does.
pub fn hint_strref(world: &mut World, table: i32, hint: i32) -> Option<u32> {
    let strref = m2da_int_by_hash(world, table, STRREF_HASH, hint)?;
    (strref > 0).then_some(strref as u32)
}

/// The light load screen (`GUILoadScreenLight`, the movie `load_light`) and the fade-to-black one
/// (`GUIFadeToBlackLoading`, `load_fade`), by the names the screens use (`gui_manager::screen_movie`). Both draw black
/// with no tip (pass 731, headless frames of both).
pub const LIGHT: &str = "lightloading";
pub const FADE: &str = "fadetoblackloading";

/// The load screen a transition from `from` to `to` pushes (area resrefs). GUESSED, nothing in the exe's callers
/// names the rule (passes 662, 670, 685): a transition into or out of a Fade area (`cir3..ar_fade...`, the dream
/// world) fades to black (`load_fade`, the dream's cut), one into or out of the party camp (`cam...`, a small area that
/// loads fast) takes the light screen, every other load is the town screen with its tip.
pub fn screen_for(from: &str, to: &str) -> &'static str {
    let fade = |a: &str| a.contains("_fade") || a.starts_with("cir3");
    let camp = |a: &str| a.starts_with("cam");
    if fade(from) || fade(to) {
        FADE
    } else if camp(from) || camp(to) {
        LIGHT
    } else {
        MOVIE
    }
}

/// Open the load screen `movie` ([`MOVIE`], [`LIGHT`] or [`FADE`]) with the tip `text` (empty for none; only the town
/// screen shows it). The attribute is a default for the movie being opened, as the journal's values are.
pub fn open_as(game: &mut GameScreens, movie: &str, text: &str) -> anyhow::Result<()> {
    game.set_default(TEXT, HostValue::String(text.into()));
    let result = game.open(movie);
    game.remove_default(TEXT);
    result
}

/// Close the loading screen (any of the three), if it is the screen on top.
pub fn close(game: &mut GameScreens) {
    for movie in [MOVIE, LIGHT, FADE] {
        game.close_top(movie);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Fade area fades, the camp takes the light screen, the rest the town screen.
    #[test]
    fn the_fade_and_the_camp_pick_their_own_load_screen() {
        assert_eq!(
            screen_for("cir300ar_fade", "cir310ar_fade_burning_tower"),
            FADE
        );
        assert_eq!(screen_for("cir000ar_main", "cir300ar_fade"), FADE);
        assert_eq!(screen_for("den200ar_estate", "cam100ar_camp_plains"), LIGHT);
        assert_eq!(screen_for("cam100ar_camp_plains", "den200ar_estate"), LIGHT);
        assert_eq!(screen_for("den200ar_estate", "den210ar_alley"), MOVIE);
    }

    /// Real data: the default sheet 206 (`loadhints`) gives row 1 its tip, row 0 none, and a level-band sheet
    /// (275, `HighLeveLoadHints`) gives its own row 1 text, not `loadhints`' row 1. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_hint_row_is_read_from_the_sheet_the_script_names() {
        let dir = std::env::var_os("DAO_PATH").expect("set DAO_PATH");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        assert_eq!(hint_strref(&mut world, 206, 1), Some(375182));
        assert_eq!(
            hint_strref(&mut world, 206, 0),
            None,
            "row 0 is the invalid hint"
        );
        assert_eq!(
            hint_strref(&mut world, 206, 999),
            None,
            "a missing row gives no tip"
        );
        assert_eq!(hint_strref(&mut world, 275, 1), Some(378875));
        assert_eq!(
            hint_strref(&mut world, 277, 68),
            Some(404375),
            "the low band's last row"
        );
        assert_eq!(
            hint_strref(&mut world, 276, 91),
            Some(404375),
            "the mid band's last row"
        );
    }

    /// Real data: the very-low band's tip (`SetLoadHint(3, 284)`, strref 396009) names the inventory key by the key
    /// the player has bound, not by its tag (pass 627). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_level_tip_names_the_inventory_key() {
        let dir = std::env::var_os("DAO_PATH").expect("set DAO_PATH");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let strref = hint_strref(&mut world, 284, 3).expect("the tip");
        assert_eq!(strref, 396009);
        let talk = aurora::tlk::GffTalkTable::parse(
            aurora::dao::index_dao(std::path::Path::new(&dir))
                .unwrap()
                .get(
                    "core_en-us",
                    aurora::filetype::from_extension("tlk").unwrap(),
                )
                .unwrap(),
        )
        .unwrap();
        let text = talk.get(strref).expect("the tip's text");
        assert!(
            text.contains("<InventoryKey/>"),
            "the tip keeps its tag in the table"
        );
        let shown = dragonage::gui_options::replace_key_tags(
            &text,
            |label| {
                (label == "ToggleInventory").then_some(dragonage::gui_options::Input::Key(0x17, 0))
            },
            |id| talk.get(id),
        );
        assert!(
            shown.contains("(I)"),
            "the tip names the bound key: {shown}"
        );
        assert!(!shown.contains("<InventoryKey/>"));
    }
}
