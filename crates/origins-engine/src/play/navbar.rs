//! The navbar's buttons (`navbar.gfx`, the row across the top of the HUD): each sends
//! `GUI.ToggleFullScreenGUI <screen>` with the name of its screen, and its right click sends
//! `GUI.HideFullScreenGUI`. The HUD's own GUI manager has no screen stack for them (its pushes are never read),
//! so the play view takes the messages (`hud_messages`) and opens the screens over the world.

use flash::avm::HostValue;
use nwscript::ObjectId;
use winit::keyboard::KeyCode;

use crate::screens::{abilities, tactics};

use super::Play;

/// The navbar's screen a key names (`I` inventory, `J` journal, `K` skills, `P` spells and talents, `C` character record,
/// `M` area map, `N` world map): the keys of the screens the bar opens (the bindings `ToggleSkills`, `ToggleSpellsTalents` and so on).
/// While a book is on display they act as the bar's buttons do.
pub(super) fn book_key(code: KeyCode) -> Option<&'static str> {
    BOOK_KEYS
        .iter()
        .find(|(label, _, default)| crate::options_file::is_bound(code, label, *default))
        .map(|(_, screen, _)| *screen)
}

/// The bindings of the book keys: the binding's label, the screen it opens, and its default key.
const BOOK_KEYS: &[(&str, &str, KeyCode)] = &[
    ("ToggleInventory", "Inventory", KeyCode::KeyI),
    ("ToggleJournal", "Journal", KeyCode::KeyJ),
    ("ToggleSkills", "Skills", KeyCode::KeyK),
    ("ToggleSpellsTalents", "SpellsTalents", KeyCode::KeyP),
    ("ToggleCharacterRecord", "CharacterRecord", KeyCode::KeyC),
    ("ToggleMap", "Map", KeyCode::KeyM),
    ("ToggleWorldMap", "WorldMap", KeyCode::KeyN),
];

/// The navbar's movie.
pub(super) const NAVBAR: &str = "navbar";

/// The full-screen GUIs the navbar opens: the names of the exe's `ToggleFullScreenGUIMessage <name>` strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BarScreen {
    CharacterRecord,
    SpellsTalents,
    Skills,
    Inventory,
    Journal,
    Map,
    WorldMap,
    Tactics,
    Options,
    MainMenu,
}

impl BarScreen {
    const ALL: [BarScreen; 10] = [
        BarScreen::CharacterRecord,
        BarScreen::SpellsTalents,
        BarScreen::Skills,
        BarScreen::Inventory,
        BarScreen::Journal,
        BarScreen::Map,
        BarScreen::WorldMap,
        BarScreen::Tactics,
        BarScreen::Options,
        BarScreen::MainMenu,
    ];

    /// The screen a button names (`GUI_SKILLS` and `Skills` are the same one).
    pub(super) fn named(name: &str) -> Option<BarScreen> {
        let key = name.to_ascii_lowercase();
        let key = key.trim_start_matches("gui_").replace('_', "");
        Some(match key.as_str() {
            "characterrecord" => BarScreen::CharacterRecord,
            "spellstalents" => BarScreen::SpellsTalents,
            "skills" => BarScreen::Skills,
            "inventory" => BarScreen::Inventory,
            "journal" => BarScreen::Journal,
            "map" => BarScreen::Map,
            "worldmap" => BarScreen::WorldMap,
            "tactics" => BarScreen::Tactics,
            "options" => BarScreen::Options,
            "mainmenu" => BarScreen::MainMenu,
            _ => return None,
        })
    }

    /// The movie the screen is on display as.
    pub(super) fn movie(self) -> &'static str {
        match self {
            BarScreen::CharacterRecord => "characterrecord",
            BarScreen::SpellsTalents | BarScreen::Skills => abilities::SCREEN,
            BarScreen::Inventory => "inventory",
            BarScreen::Journal => "journal",
            BarScreen::Map => "map",
            BarScreen::WorldMap => "worldmap",
            BarScreen::Tactics => tactics::SCREEN,
            BarScreen::Options => "optionsmenu",
            BarScreen::MainMenu => "mainmenu",
        }
    }

    /// The page of the abilities screen the button shows.
    fn abilities_page(self) -> Option<f64> {
        match self {
            BarScreen::Skills => Some(abilities::SKILLS),
            BarScreen::SpellsTalents => Some(abilities::TALENTS),
            _ => None,
        }
    }
}

impl Play {
    /// The navbar's `GUI.ToggleFullScreenGUI <screen>`: the screen opens, and closes when it is the one on display.
    /// Another screen of the bar on display is closed first. The abilities screen is both Skills and SpellsTalents:
    /// the button of its other page switches the page instead of closing it.
    pub(super) fn toggle_full_screen(&mut self, name: &str) {
        let Some(screen) = BarScreen::named(name) else {
            self.log(format_args!(
                "ToggleFullScreenGUI {name}: not a screen of the bar"
            ));
            return;
        };
        if self.game_screens().is_none() {
            return;
        }
        // The HUD (exe 0x6bbcb0) refuses the inventory and character screens while the leader's lock mask has bit 9
        // (effects.gda `Flags` 0x200: fear, sleep, stun ... see `rules::effects::LOCK_INVENTORY`). Closing is always allowed.
        let open = self.bar_screen_open();
        if open != Some(screen.movie())
            && matches!(screen, BarScreen::Inventory | BarScreen::CharacterRecord)
            && self.world.party_leader().is_some_and(|l| {
                self.world.lock_mask(l) & dragonage::rules::effects::LOCK_INVENTORY != 0
            })
        {
            return;
        }
        if open == Some(screen.movie()) {
            if let Some(page) = screen.abilities_page() {
                if self.switch_abilities_page(page) {
                    return;
                }
            }
            self.close_bar_screen();
            return;
        }
        if open.is_some() {
            self.close_bar_screen();
        }
        match screen {
            BarScreen::CharacterRecord => self.open_character_record(),
            BarScreen::SpellsTalents => self.open_abilities(abilities::TALENTS),
            BarScreen::Skills => self.open_abilities(abilities::SKILLS),
            BarScreen::Inventory => self.show_inventory(ObjectId::INVALID, ObjectId::INVALID),
            BarScreen::Journal => self.open_journal(),
            BarScreen::Map => self.toggle_area_map(),
            BarScreen::WorldMap => self.open_world_map(),
            BarScreen::Tactics => self.open_tactics(),
            BarScreen::Options => self.open_plain_screen("Options"),
            BarScreen::MainMenu => self.open_plain_screen(crate::screens::game::MENU),
        }
    }

    /// `GUI.SetFullScreenGUI <screen>` (the world map's area map button, `worldmap.gfx`): the screen is the one on
    /// display, not toggled; the screen that is open is closed first.
    pub(super) fn set_full_screen(&mut self, name: &str) {
        if BarScreen::named(name).is_some_and(|s| self.bar_screen_open() == Some(s.movie())) {
            return;
        }
        self.toggle_full_screen(name);
    }

    /// `GUI.GoToGuiWithFollowerMessage <screen> <member>` (a notification of a level-up, a tactic or a point to spend,
    /// `notifications.gfx`: the entry's `.ObjectID`): the member is selected and the screen opens on them.
    pub(super) fn go_to_gui_with_follower(&mut self, args: &[String]) {
        let [screen, member, ..] = args else {
            self.log(format_args!(
                "GoToGuiWithFollowerMessage needs a screen and a member"
            ));
            return;
        };
        if let Ok(id) = member.parse::<f64>() {
            self.select_member(ObjectId(id as u32));
        }
        self.set_full_screen(screen);
    }

    /// `GUI.GoToItem <item>` (a click on an item or money notification): the inventory opens on the party member that
    /// carries the item, else on the leader.
    pub(super) fn go_to_item(&mut self, args: &[String]) {
        let item = args
            .first()
            .and_then(|a| a.parse::<f64>().ok())
            .map_or(ObjectId::INVALID, |id| ObjectId(id as u32));
        let owner = self
            .world
            .owner_of(item)
            .filter(|o| self.world.party().contains(o))
            .unwrap_or(ObjectId::INVALID);
        if let Some(open) = self.bar_screen_open() {
            if open == "inventory" {
                return;
            }
            self.close_bar_screen();
        }
        self.show_inventory(owner, ObjectId::INVALID);
    }

    /// Show the other page of the open abilities screen. False when it already shows `page`.
    fn switch_abilities_page(&mut self, page: f64) -> bool {
        let Some(game) = self.game_screens.as_mut() else {
            return false;
        };
        if game.screen_value(abilities::SCREEN, "GUI.AbilityScene") == HostValue::Number(page) {
            return false;
        }
        let Some(subject) = game.subject() else {
            return false;
        };
        abilities::switch_to(game, &mut self.world, subject, page);
        true
    }

    /// The movie of the bar's screen on display over the world, if one is.
    pub(super) fn bar_screen_open(&self) -> Option<&'static str> {
        let game = self.game_screens.as_ref()?;
        BarScreen::ALL
            .iter()
            .map(|s| s.movie())
            .find(|movie| game.has_screen(movie))
    }

    /// The book screen on top of the stack (a bar screen other than the in-game menu and Options), if one is. Its keys
    /// are the bar's (`book_key`).
    pub(super) fn top_book(&self) -> Option<&'static str> {
        let top = self.game_screens.as_ref()?.top_movie()?;
        BarScreen::ALL
            .iter()
            .map(|s| s.movie())
            .find(|movie| *movie == top && !matches!(*movie, "mainmenu" | "optionsmenu"))
    }

    /// Whether the navbar is on top of a book screen: the pages observe `GUI.SelectedBookPage` to light the button of the
    /// page on display, so the bar is shown with them. The main menu and options have no book navigation.
    pub(super) fn bar_over_book(&self) -> bool {
        self.hud_shown
            && self.hud.is_some()
            && self
                .bar_screen_open()
                .is_some_and(|movie| !matches!(movie, "mainmenu" | "optionsmenu"))
    }

    /// Hand the navbar the page on display (`GUI.SelectedBookPage`, which the book screens set in their own attributes),
    /// and -1 when none is. The bar lights its button by it. Changed values only.
    pub(super) fn feed_bar_page(&mut self) {
        let page = match (self.bar_screen_open(), self.game_screens.as_ref()) {
            (Some(movie), Some(game)) => game.screen_value(movie, "GUI.SelectedBookPage"),
            _ => HostValue::Number(-1.0),
        };
        let page = if matches!(page, HostValue::Number(_)) {
            page
        } else {
            HostValue::Number(-1.0)
        };
        if let Some(hud) = self.hud.as_mut() {
            if hud.value_of(NAVBAR, "GUI.SelectedBookPage") != page {
                hud.set_value_of(NAVBAR, "GUI.SelectedBookPage", page);
            }
        }
    }

    /// Close the screen on display (the top one), as the close button of a full-screen GUI does.
    pub(super) fn close_bar_screen(&mut self) {
        if let Some(game) = self.game_screens.as_mut() {
            game.hide_top();
        }
    }

    /// Open the screenshots gallery (F11; its list is read from the screenshots folder as the screen opens).
    pub fn open_screenshots(&mut self) {
        self.open_plain_screen("screenshots");
    }

    /// Open a screen that needs no values of its own (`Options`, the in-game menu).
    pub(super) fn open_plain_screen(&mut self, name: &str) {
        let result = self.game_screens().map(|game| game.open(name));
        if let Some(Err(e)) = result {
            self.log(format_args!("{name} not shown: {e:#}"));
        }
    }

    /// Open the tactics screen on the player's lead (`play tactics open`, the bar's Tactics button).
    pub(super) fn open_tactics(&mut self) {
        let lead = self.lead();
        let result = self.game_screens().map(|game| {
            game.set_subject(Some(lead));
            game.open(tactics::SCREEN)
        });
        match result {
            Some(Ok(())) => self.log(format_args!("tactics open for {lead:?}")),
            Some(Err(e)) => self.log(format_args!("tactics: {e:#}")),
            None => self.log(format_args!("tactics: no screens")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every name the navbar movie sends (`SceneName` of its buttons) is a screen of the bar, by the exe's names.
    #[test]
    fn the_names_the_buttons_send_are_bar_screens() {
        for name in [
            "CharacterRecord",
            "SpellsTalents",
            "Skills",
            "Inventory",
            "Journal",
            "Options",
            "Tactics",
            "Map",
            "MainMenu",
            "WorldMap",
        ] {
            assert!(BarScreen::named(name).is_some(), "{name}");
        }
        assert_eq!(BarScreen::named("GUI_SKILLS"), Some(BarScreen::Skills));
        assert_eq!(BarScreen::named("Nonsense"), None);
    }
}
