//! The stack of GUI screens the play view opens over the world: the in-game menu (`mainmenu.gfx`, Escape)
//! and the screens the scripts' UI routines open. While a screen is open it takes the input (keys and
//! clicks), and the world is steered as the game steers it:
//!
//! - the game mode is `GM_GUI` while a screen is open and `GM_EXPLORE` when none is (the movies' constants;
//!   the switch is the port's own, see `dragonage::screens_backend`);
//! - the in-game menu pauses the world: no world tick while it is open, and the floaty layer shows its PAUSED
//!   border. Other screens do not pause (unverified: no other screen is opened yet);
//! - Escape closes the top screen, and with none open it opens the menu.
//!
//! Requests the screens make go through `GuiManager`, as the conversation and the popups do. Two are answered
//! here: a push of a screen whose data the port does not read is refused (the online and DLC screens are out of
//! scope), and the menu then shows its buttons again. The save screen is not refused: its list is read from the
//! saves folder (`GuiManager::set_save_list`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use aurora::resman::ResMan;
use dragonage::guibackend::Message;
use dragonage::screens_backend::{menu, GM_EXPLORE, GM_GUI};
use flash::avm::HostValue;
use nwscript::ObjectId;
use viewer::gpu::Gpu;
use viewer::gui::{GuiRenderer, ImageSource};
use winit::keyboard::KeyCode;

use crate::frontend::flash_key;
use crate::gui_manager::{screen_movie, GuiManager, Requests};
use crate::screens::death::DEATH;

/// The in-game menu's movie. The port opens it by this name.
pub const MENU: &str = "mainmenu";

/// The tooltip movie, which shows the tooltips of the screens (see `GameScreens::update_tooltips`).
const TOOLTIPS: &str = "tooltips";

/// The attributes the tooltip movie reads (see `dragonage::screens_backend::tooltips`).
fn tooltip_values() -> impl Iterator<Item = &'static str> {
    dragonage::screens_backend::tooltips::VALUES.into_iter()
}

/// The screens whose data the port does not read: a push of one of them is refused.
const REFUSED: [&str; 5] = [
    "guicommunityfeatures",
    "prccontentmanager",
    "purchaseconfirm",
    "purchasingcontent",
    "contentinstalling",
];

/// The length of a frame the movies start with, in milliseconds (the play view's frame).
const FRAME_MS: u32 = 17;

/// The screens on display over the world, and the requests they made.
pub struct GameScreens {
    screens: GuiManager,
    requests: Rc<RefCell<Requests>>,
    /// The window pixel of a scripted press, whose release is the next frame's (see [`GameScreens::press`]).
    release: Option<(f64, f64)>,
    /// Set when the menu asked to go back to the start menu (`ExitToStartMenuMessage`). Taken by the front end.
    back_to_menu: bool,
    /// Set when the death screen resumed the party. Taken by the play view.
    resurrect: bool,
    /// The journal's conversation history, set by the play view before it opens the journal (see `screens::journal`).
    pub journal_history: Vec<(String, Option<flash::avm::HostValue>)>,
    /// The function the last button of a script's dialog box called (see `GuiManager::popup_answer`). Taken by the play view.
    popup_answer: Option<dragonage::screens_backend::popup::Answer>,
    /// The creature the open screens are about (the character record's, the level-up's), whose tokens
    /// the window feeds every frame (see `screens::charrecord`). None when no screen asked for one.
    subject: Option<ObjectId>,
    /// The creature whose level-up screen is open (see `screens::levelup`). Taken when the level-up is
    /// finished, by its CharGenEnd message or by the screen's closing.
    pub level_up_of: Option<ObjectId>,
    /// The values the tactics screen was last fed (see `screens::tactics::feed`). A feed that brings the same values
    /// is skipped, so the screen's own writes (its list's rows) survive until the answer reads them.
    pub tactics_fed: Option<Vec<(String, HostValue)>>,
    pub(crate) saving_enabled: bool,
    /// The tooltip movie (`tooltips.gfx`) over the screens, and what it needs to start: the screens' hover tooltips are
    /// shown by it, as the HUD's are (see `update_tooltips`).
    tooltips: Option<GuiManager>,
    /// The training hint is drawn over the game and its screens without taking input.
    training: Option<GuiManager>,
    training_visible: bool,
    rm: Arc<ResMan>,
    names: Vec<(String, u16)>,
}

impl GameScreens {
    /// The stack for the play view. Its movies resolve names and tables as the HUD's do.
    pub fn new(rm: Arc<ResMan>, names: &[(String, u16)]) -> Result<GameScreens> {
        // The saved subtitle level starts the game's requests (the Options screen changes it later)
        let requests = Rc::new(RefCell::new(Requests {
            subtitles: crate::options_file::saved_subtitles(),
            ..Requests::default()
        }));
        let mut screens = GuiManager::new(Arc::clone(&rm), names, Rc::clone(&requests))?;
        screens.set_default(
            "GameModeController.CurrentGameMode",
            HostValue::Number(GM_EXPLORE),
        );
        Ok(GameScreens {
            screens,
            requests,
            release: None,
            saving_enabled: true,
            back_to_menu: false,
            resurrect: false,
            journal_history: Vec::new(),
            popup_answer: None,
            subject: None,
            level_up_of: None,
            tactics_fed: None,
            tooltips: None,
            training: None,
            training_visible: false,
            rm,
            names: names.to_vec(),
        })
    }

    /// Whether a screen is open over the world, and takes the input.
    pub fn modal(&self) -> bool {
        self.screens.has_open()
    }

    /// Answer the script's dialog box with its button `button`, as pressing that button does: the callback is the
    /// answer (see `take_popup_answer`) and the box closes. False when no box is on screen.
    pub fn answer_dialog(&mut self, button: usize) -> bool {
        let layer = crate::gui_manager::POPUP_LAYER;
        if self.screens.top_name() != Some(layer) {
            return false;
        }
        // The text-field movie validates the entry and publishes InputText on Enter.
        if self
            .screens
            .top_value(dragonage::screens_backend::popup::INPUT_BOX)
            == HostValue::Boolean(true)
        {
            return false;
        }
        use dragonage::screens_backend::popup;
        let HostValue::String(command) = self
            .screens
            .top_value(&format!("GUIPopupLayer.Callback{button}"))
        else {
            return false;
        };
        let mut args = command.split_whitespace();
        match (
            args.next(),
            args.next(),
            args.next(),
            args.next(),
            args.next(),
        ) {
            (Some(popup::SCRIPT_RESULT), Some(kind), Some(button), Some(owner), None) => {
                self.popup_answer = popup::Answer::parse(kind, button, owner);
            }
            (Some(popup::DISMISS), None, None, None, None) => {}
            _ => return false,
        }
        self.screens.hide_top();
        self.set_mode();
        true
    }

    /// For the development log: a variable of the open screen `movie` (see `GuiManager::eval_screen`).
    pub fn eval_screen(&mut self, movie: &str, path: &str) -> String {
        self.screens.eval_screen(movie, path)
    }

    /// Call the global `function` of the open screen `movie` (a dotted path, as the movie names it), if it is on
    /// display. Used when the game changed what the screen shows and the screen must rebuild it.
    pub fn call_screen(&mut self, movie: &str, function: &str) {
        self.screens.invoke(movie, function);
    }

    /// The area the game is in (the save screen's name prompt starts with it, see `GuiManager::set_area_name`).
    pub fn set_area_name(&mut self, name: &str) {
        self.screens.set_area_name(name);
    }

    /// Whether the screen `name` (a name for `gui_manager::screen_movie`) is on display.
    pub fn shows(&self, name: &str) -> bool {
        self.screens.has_screen(&screen_movie(name))
    }

    /// The subtitles the player chose in the Options screen (0 none, 1 dialogue only, 2 dialogue and
    /// ambient). 0 until the player changes it in a game.
    pub fn subtitles_level(&self) -> i32 {
        self.requests.borrow().subtitles
    }

    /// The difficulty the player committed in the Options screen since the last call (see
    /// `Requests::live_difficulty`); the play view sets it on the running world.
    pub fn take_live_difficulty(&mut self) -> Option<i32> {
        self.requests.borrow_mut().live_difficulty.take()
    }

    pub fn take_live_special_move_floaties(&mut self) -> Option<bool> {
        self.requests.borrow_mut().live_special_move_floaties.take()
    }

    pub fn take_live_graphics_detail(&mut self) -> Option<i32> {
        self.requests.borrow_mut().live_graphics_detail.take()
    }

    /// The creature the open screens are about, if any.
    pub fn subject(&self) -> Option<ObjectId> {
        self.subject
    }

    /// Set the creature the open screens are about (see [`GameScreens::subject`]).
    pub fn set_subject(&mut self, subject: Option<ObjectId>) {
        self.subject = subject;
    }

    /// The TLK text of string `id`, for the values a screen shows that the world has only as a string
    /// reference (the approval band's name).
    pub fn talk_text(&self, id: u32) -> Option<String> {
        self.screens.talk_text(id)
    }

    /// Set the values the screens on display read, every frame they change (a screen's tokens: the
    /// creature's attributes, the party).
    /// An attribute of the screen `movie` (what its movie wrote with SetValue): Null when it is not on display or not set.
    pub fn screen_value(&self, movie: &str, name: &str) -> HostValue {
        self.screens.value_of(movie, name)
    }

    pub fn feed(&mut self, values: &[(String, HostValue)]) {
        for (name, value) in values {
            self.screens.set_value(name, value.clone());
        }
    }

    /// Open the screen `name` with `values` already set, as the game has them when it opens a screen
    /// (a screen reads some attributes while it starts): they are the defaults of the screens opened
    /// from now on.
    pub fn open_with(&mut self, name: &str, values: &[(String, HostValue)]) -> Result<()> {
        for (key, value) in values {
            self.screens.set_default(key, value.clone());
        }
        self.open(name)
    }

    /// Whether a screen over the in-game menu covers the HUD's PAUSED title: Options, Load, Save and the other screens
    /// the menu opens are drawn over the world (and the HUD), and the title showed faintly through their headers.
    pub fn covers_pause_title(&self) -> bool {
        self.screens.has_open() && self.screens.top_name() != Some(MENU)
    }

    /// Whether the world is paused: the in-game menu or the death screen is open.
    pub fn paused(&self) -> bool {
        self.screens.has_screen(MENU) || self.screens.has_screen(DEATH)
    }

    /// Whether the death screen resumed the party. Taken once.
    pub fn take_resurrect(&mut self) -> bool {
        std::mem::take(&mut self.resurrect)
    }

    /// The save screen's commands (`SaveLoad.LoadGame`, `SaveGame`, `DeleteSaveGame`, with their arguments) since the
    /// last call. The front end carries them out, as it does for the start menu's save screen: this stack has its own
    /// requests, so the in-game menu's Load Game and Save Game reached nobody (pass 203).
    pub fn take_save_commands(&mut self) -> Vec<(String, Vec<String>)> {
        std::mem::take(&mut self.requests.borrow_mut().save_commands)
    }

    /// HARNESS ONLY: a message from a screen's movie (see `GuiManager::send_to`).
    pub fn send_to(&mut self, movie: Option<&str>, name: &str, args: &[String]) -> Option<String> {
        self.screens.send_to(movie, name, args)
    }

    /// Close the top screen (the save screen after its save).
    pub fn hide_top(&mut self) {
        self.screens.hide_top();
        self.set_mode();
    }

    /// Re-read the saves folder into the save screen on display (see `GuiManager::refresh_save_list`).
    pub fn refresh_save_list(&mut self) {
        self.screens.refresh_save_list();
    }

    /// Show a script's dialog box over the screens, with the `GUIPopupLayer.*` attributes `values`.
    pub fn show_dialog_box(&mut self, values: Vec<(String, HostValue)>) {
        self.screens.show_dialog_box(values);
        self.set_mode();
    }

    /// The clips of screen `movie` under the path `under` (the development log's dump, see `areamap::feed`).
    pub fn dump_screen(&self, movie: &str, under: &str) -> Vec<String> {
        self.screens.dump_screen(movie, under)
    }

    /// The stack of screens, for the host code that feeds one of them directly (the area map's creatures).
    pub(crate) fn screens_mut(&mut self) -> &mut GuiManager {
        &mut self.screens
    }

    /// The key the Controls tab of an open Options screen waits for, if this press is it (see `GuiManager::take_remap`).
    pub fn take_remap(&mut self, code: KeyCode) -> bool {
        self.screens.take_remap(code)
    }

    /// The text the top screen shows (for tests).
    #[cfg(test)]
    pub fn top_texts(&self) -> Vec<String> {
        self.screens.top_texts()
    }

    /// The function of the button a script's dialog box was answered with, taken once (see `show_dialog_box`).
    pub fn take_popup_answer(&mut self) -> Option<dragonage::screens_backend::popup::Answer> {
        self.popup_answer.take()
    }

    /// Open the screen `name` (a name for `gui_manager::screen_movie`) over the others. A refused screen
    /// is not opened.
    pub fn open(&mut self, name: &str) -> Result<()> {
        self.open_with_start_values(name, &[])
    }

    /// Open a screen with its own initial attributes without retaining them for later screens.
    pub fn open_with_start_values(&mut self, name: &str, values: &[(String, HostValue)]) -> Result<()> {
        if is_refused(name) {
            return Ok(());
        }
        if screen_movie(name) == MENU {
            let (name, value) = menu::save_token(self.saving_enabled);
            self.screens.set_default(name, value);
        }
        self.screens.push_with(name, values)?;
        // The root frame of a movie sets its scene class, and the scene starts after that frame
        self.screens.update(FRAME_MS);
        self.screens.restart_top_scene();
        self.set_mode();
        Ok(())
    }

    /// Escape: close the top screen if one is open, else open the in-game menu.
    pub fn escape(&mut self) {
        if self.modal() {
            self.screens.hide_top();
            self.set_mode();
        } else if let Err(e) = self.open(MENU) {
            eprintln!("error: the in-game menu: {e:#}");
        }
    }

    /// Close the top screen if it is the movie `movie` (the loading screen, closed by the play view once the area
    /// is built). Nothing happens when another screen is on top.
    pub fn close_top(&mut self, movie: &str) {
        if self.screens.top_name() == Some(screen_movie(movie).as_str()) {
            self.screens.hide_top();
            self.set_mode();
        }
    }

    /// The movie of the top screen (the one that takes the keys), if a screen is open.
    /// The cursor the open screen's movie shows over its buttons (`SetCursor`), if a screen is open.
    pub fn cursor(&self) -> Option<String> {
        self.screens.top_cursor()
    }

    /// Whether the book is still playing its outro after the last page closed.
    pub fn book_leaving(&self) -> bool {
        self.screens.book_leaving()
    }

    pub fn top_movie(&self) -> Option<&str> {
        self.screens.top_name()
    }

    /// Whether the screen `movie` is on display.
    pub fn has_screen(&self, movie: &str) -> bool {
        self.screens.has_screen(movie)
    }

    /// The size of a clip of `movie` placed from `character` (see [`GuiManager::clip_size`]).
    pub fn clip_size(&self, movie: &str, character: u16) -> Option<(u32, u32)> {
        self.screens.clip_size(movie, character)
    }

    /// Show the picture `name` in a clip of `movie` (see [`GuiManager::show_image_in_clip`]).
    pub fn show_image_in_clip(
        &mut self,
        movie: &str,
        character: u16,
        name: &str,
        size: (u32, u32),
    ) -> bool {
        self.screens
            .show_image_in_clip(movie, character, name, size)
    }

    /// The item whose stack a screen's split dialog is waiting for (see `GuiManager::pending_split`).
    pub fn pending_split(&self) -> Option<u32> {
        self.screens.pending_split()
    }

    /// Set an attribute on every screen on display: the game's state for them (see `GuiManager::set_value`).
    pub fn set_value(&mut self, name: &str, value: HostValue) {
        self.screens.set_value(name, value);
    }

    /// Unset an attribute on every screen on display.
    pub fn remove_value(&mut self, name: &str) {
        self.screens.remove_value(name);
    }

    /// Set an attribute that the screens opened from now on start with (see `GuiManager::set_default`).
    pub fn set_default(&mut self, name: &str, value: HostValue) {
        self.screens.set_default(name, value);
    }

    /// Forget a default (see `GuiManager::remove_default`).
    pub fn remove_default(&mut self, name: &str) {
        self.screens.remove_default(name);
    }

    /// Whether the menu asked to return to the start menu. Taken once.
    pub fn take_back_to_menu(&mut self) -> bool {
        std::mem::take(&mut self.back_to_menu)
    }

    pub fn type_text(&mut self, text: &str) -> bool {
        self.screens
            .top()
            .is_some_and(|movie| movie.type_text(text))
    }

    /// A key pressed or released goes to the top screen, which uses it for its focus (arrows, Enter).
    pub fn key(&mut self, code: KeyCode, pressed: bool) {
        let (Some(key), Some(player)) = (flash_key(code), self.screens.top()) else {
            return;
        };
        if pressed {
            player.key_down(key, 0);
        } else {
            player.key_up(key, 0);
        }
    }

    /// The mouse wheel at window pixel `at` of a window of `size`, `notches` up for positive (see `GuiManager::wheel`):
    /// the list under the pointer on the top screen scrolls.
    pub fn wheel(&mut self, at: (f64, f64), size: (u32, u32), notches: i32) {
        self.screens.wheel(at, size, notches);
    }

    /// Escape: end the drag a screen handed the game without a drop (see `GuiManager::abort_drag`).
    pub fn abort_drag(&mut self) -> bool {
        self.screens.abort_drag()
    }

    /// Whether a screen handed the game a drag (see `GuiManager::is_dragging`).
    pub fn is_dragging(&self) -> bool {
        self.screens.is_dragging()
    }

    /// The attributes of the drag a screen handed the game (see `GuiManager::drag_values`).
    pub fn drag_values(&self) -> Vec<(String, HostValue)> {
        self.screens.drag_values()
    }

    /// End the drag the game holds, with or without the source's own drop (see `GuiManager::end_drag`).
    pub fn end_drag(&mut self, stop: bool) {
        self.screens.end_drag(stop);
    }

    /// Run the callback a drag named on the screen that started it (see `GuiManager::run_drag_callback`).
    pub fn run_drag_callback(&mut self, movie: &str, function: &str) {
        self.screens.run_drag_callback(movie, function);
    }

    /// A left button press (true) or release (false) at window pixel `at` of a window of `size`. True when a button
    /// of a screen is under the pointer (the screens' event; else it is for what shows through them).
    pub fn button(&mut self, at: (f64, f64), size: (u32, u32), pressed: bool) -> bool {
        self.screens.pointer(at, size, Some(pressed))
    }

    /// The right button pressed or released at window pixel `at` (see `GuiManager::pointer_button`): true when a
    /// screen's button took the press.
    pub fn button_right(&mut self, at: (f64, f64), size: (u32, u32), pressed: bool) -> bool {
        self.screens.pointer_button(at, size, 2, pressed)
    }

    /// A press whose release is the next frame's: a scripted click, which the movies act on at the release.
    pub fn press(&mut self, at: (f64, f64), size: (u32, u32)) {
        self.button(at, size, true);
        self.release = Some(at);
    }

    /// The pointer moved to window pixel `at`.
    pub fn move_to(&mut self, at: (f64, f64), size: (u32, u32)) {
        self.screens.pointer(at, size, None);
    }

    /// Answer the requests the screens made, run them for `ms` milliseconds and deliver their tokens.
    /// Returns the messages they sent since the last call, for the play view to log.
    pub fn update(&mut self, ms: u32, size: (u32, u32)) -> Vec<Message> {
        if let Some(at) = self.release.take() {
            self.button(at, size, false);
        }
        self.refuse_pushes();
        self.screens.apply_requests();
        // Full-screen screen backgrounds and anchored controls use Stage dimensions in
        // their authored layout; keep them in sync with the actual display.
        self.screens.set_viewport(size);
        if std::mem::take(&mut self.requests.borrow_mut().back_to_menu) {
            self.back_to_menu = true;
        }
        if std::mem::take(&mut self.requests.borrow_mut().resurrect) {
            self.resurrect = true;
        }
        if let Some(mut answer) = self.requests.borrow_mut().popup_answer.take() {
            if let HostValue::String(text) = self.screens.value_of(
                crate::gui_manager::POPUP_LAYER,
                dragonage::screens_backend::popup::INPUT_TEXT,
            ) {
                answer.text = text.to_string();
            }
            self.popup_answer = Some(answer);
        }
        self.set_mode();
        // The screens that closed (their last messages were sent while they finished) are read first: when the
        // last one closed, nothing is open below and the update stops here
        let mut messages = self.screens.take_closed_messages();
        if !self.screens.has_open() {
            // The book's outro runs on after its last page has closed
            if self.screens.book_leaving() {
                self.screens.update(ms);
                self.screens.deliver_tokens();
            }
            return messages;
        }
        self.screens.update(ms);
        self.screens.deliver_tokens();
        self.screens.show_ability_description_icon();
        self.update_tooltips(ms, size);
        messages.extend(self.screens.take_new_messages());
        messages
    }

    /// The tooltip channel of the screens: the tooltip attributes a screen sets while the pointer rests on one of its
    /// elements (`DisplayTooltip` writes `GUI.TooltipText` and `GUITooltips.*` into the screen's own attributes) are
    /// copied to the tooltip movie, which draws the tooltip over the screens. The HUD does the same for its movies
    /// (`hud::copy_tooltips`); the screens had no tooltip movie, so no inventory item, category tab or button showed one.
    fn update_tooltips(&mut self, ms: u32, size: (u32, u32)) {
        if self.tooltips.is_none() {
            let mut tooltips = match GuiManager::new(
                Arc::clone(&self.rm),
                &self.names,
                Rc::new(RefCell::new(Requests::default())),
            ) {
                Ok(tooltips) => tooltips,
                Err(e) => {
                    eprintln!("error: the tooltips of the screens: {e:#}");
                    return;
                }
            };
            if let Err(e) = tooltips.push(TOOLTIPS) {
                eprintln!("error: the tooltips of the screens: {e:#}");
                return;
            }
            // The root frame sets the scene class, and the scene starts after it (as `open` does for a screen)
            tooltips.update(FRAME_MS);
            tooltips.restart_top_scene();
            self.tooltips = Some(tooltips);
        }
        let Some(tooltips) = self.tooltips.as_mut() else {
            return;
        };
        tooltips.set_viewport(size);
        // A drag hides the tooltips until it ends: the row under the pointer is the drag's, not a tooltip to read
        // (`GUI.Dragging` is set on the source screen; the exe re-enables the tooltips in StopDraggingMessage, pass 597)
        let dragging = matches!(
            self.screens.foreground_value("GUI.Dragging"),
            HostValue::Number(v) if v != 0.0
        );
        for name in tooltip_values() {
            match self.screens.foreground_value(name) {
                HostValue::Null => tooltips.remove_value_of(TOOLTIPS, name),
                _ if dragging => tooltips.remove_value_of(TOOLTIPS, name),
                value => tooltips.set_value_of(TOOLTIPS, name, value),
            }
        }
        tooltips.update(ms);
        tooltips.deliver_tokens();
    }

    pub fn showing_training(&self) -> bool {
        self.training_visible
    }

    /// The shipped popup movie reads the current step and lays out its own training hint.
    /// Keep its movie out of the modal screen stack so the input that advances the step still reaches the game.
    pub fn update_training(&mut self, step: Option<i32>, ms: u32, size: (u32, u32)) {
        const STEP: &str = "Tutorials.TrainingStep";
        use crate::gui_manager::POPUP_LAYER;
        self.training_visible = false;
        if self.training.is_none() && step.is_some() {
            let setup = (|| -> Result<GuiManager> {
                let mut layer = GuiManager::new(
                    Arc::clone(&self.rm),
                    &self.names,
                    Rc::new(RefCell::new(Requests::default())),
                )?;
                layer.set_default("Tutorials.Enabled", HostValue::Number(1.0));
                layer.set_default(STEP, HostValue::Number(0.0));
                layer.push(POPUP_LAYER)?;
                layer.set_viewport(size);
                for _ in 0..3 {
                    layer.update(FRAME_MS);
                }
                layer.restart_top_scene();
                Ok(layer)
            })();
            match setup {
                Ok(layer) => self.training = Some(layer),
                Err(error) => {
                    eprintln!("error: the training tutorial: {error:#}");
                    return;
                }
            }
        }
        if let Some(layer) = self.training.as_mut() {
            layer.set_viewport(size);
            layer.set_value(STEP, HostValue::Number(f64::from(step.unwrap_or(0))));
            layer.update(ms);
            layer.deliver_tokens();
            self.training_visible = step.is_some();
        }
    }

    /// Draw the screens over the frame.
    pub fn draw(
        &self,
        gui: &mut GuiRenderer,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        size: (u32, u32),
        images: &mut dyn ImageSource,
    ) {
        self.screens.draw(gui, gpu, target, size, images, None);
        if let Some(training) = self.training.as_ref().filter(|_| self.training_visible) {
            training.draw(gui, gpu, target, size, images, None);
        }
        if let Some(tooltips) = self.tooltips.as_ref().filter(|_| self.modal()) {
            tooltips.draw(gui, gpu, target, size, images, None);
        }
    }

    /// Drop the pushes of the refused screens. The menu hid its buttons to open them, so it shows them again.
    fn refuse_pushes(&mut self) {
        let refused = {
            let mut requests = self.requests.borrow_mut();
            let (refused, allowed): (Vec<String>, Vec<String>) = std::mem::take(&mut requests.push)
                .into_iter()
                .partition(|name| is_refused(name));
            requests.push = allowed;
            refused.len()
        };
        if refused > 0 {
            eprintln!("gui: {refused} screen(s) refused, their data is not read by the port");
            self.screens.call_top("MainMenu.ShowContents", &[]);
        }
    }

    /// The game mode follows the screens: GM_GUI while one is open, GM_EXPLORE when none is.
    fn set_mode(&mut self) {
        let mode = if self.screens.has_open() {
            GM_GUI
        } else {
            GM_EXPLORE
        };
        self.screens.set_value(
            "GameModeController.CurrentGameMode",
            HostValue::Number(mode),
        );
    }
}

fn is_refused(name: &str) -> bool {
    let movie = screen_movie(name);
    REFUSED.contains(&movie.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Escape opens the in-game menu, which pauses the world, and Escape again closes it.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn escape_opens_and_closes_the_in_game_menu() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut game = GameScreens::new(Arc::new(rm), &names).unwrap();
        assert!(!game.modal() && !game.paused());
        game.escape();
        assert!(game.modal() && game.paused());
        // The menu itself shows the PAUSED title; a screen the menu opens (Options) covers it
        assert!(!game.covers_pause_title());
        game.open("optionsmenu").unwrap();
        assert!(game.covers_pause_title());
        game.escape();
        assert!(!game.covers_pause_title() && game.paused());
        for _ in 0..30 {
            game.update(FRAME_MS, (1024, 768));
        }
        assert!(game.modal(), "the menu stays open while nothing closes it");
        game.escape();
        assert!(!game.modal() && !game.paused());
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_authored_training_hint_does_not_take_input() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut game = GameScreens::new(Arc::new(rm), &names).unwrap();
        for _ in 0..45 {
            game.update_training(Some(1), FRAME_MS, (1280, 800));
        }
        assert!(game.showing_training());
        assert!(!game.modal() && !game.paused());
        let training = game.training.as_ref().unwrap();
        let text = training.top_texts().join(" ");
        assert!(text.contains("Tactical View"), "{text}");
        assert!(text.contains("Scroll forward"), "{text}");
        assert!(!text.contains("Show Tutorials"), "{text}");

        game.update_training(None, FRAME_MS, (1280, 800));
        assert!(!game.showing_training());
        assert!(!game.modal());
        for _ in 0..45 {
            game.update_training(Some(2), FRAME_MS, (1280, 800));
        }
        let text = game.training.as_ref().unwrap().top_texts().join(" ");
        assert!(!text.contains("Tactical View"), "{text}");
        assert!(!text.is_empty());
    }

    /// A script's dialog box answers through its OK button's callback, which the stack takes once.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_script_popup_answer_is_taken_once() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut game = GameScreens::new(Arc::new(rm), &names).unwrap();
        game.show_dialog_box(dragonage::screens_backend::popup::values(
            "Okay?",
            &[],
            3,
            Some(ObjectId(29)),
        ));
        assert!(game.modal());
        assert!(game.answer_dialog(0));
        let answer = game.take_popup_answer().unwrap();
        assert_eq!(
            (answer.owner, answer.kind, answer.button),
            (ObjectId(29), 3, 1)
        );
        assert_eq!(game.take_popup_answer(), None);
    }

    /// The death screen's Load Last Save (pass 590): with a save in the folder the button is on, and a press and its
    /// release send `SaveLoad.ResumeGame`, which the front end carries out (`save_load_command`). Needs DAO_PATH and
    /// DAO_SAVES (a folder with a save).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install and DAO_SAVES"]
    fn the_death_screens_load_last_save_sends_its_command() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut game = GameScreens::new(Arc::new(rm), &names).unwrap();
        crate::screens::death::open(&mut game, false).unwrap();
        for _ in 0..150 {
            game.update(FRAME_MS, (1024, 768));
        }
        assert!(game.modal() && game.paused());
        game.press((520.0, 342.0), (1024, 768));
        for _ in 0..10 {
            game.update(FRAME_MS, (1024, 768));
        }
        let commands = game.take_save_commands();
        eprintln!("commands: {commands:?}");
        assert!(
            commands.iter().any(|(c, _)| c == "SaveLoad.ResumeGame"),
            "{commands:?}"
        );
    }
}
