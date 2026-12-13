//! The stack of GUI screens. Each screen is a Scaleform movie. The base (the start menu) is at the
//! bottom, and the screens the GUI pushes go on top, as the game does: `GameModeController.
//! PushGUIScreen <screen>` opens a screen, and `GameModeController.HideGUIScreen` closes the top
//! one. Input goes to the top screen only, and the screens below are drawn under it.

use dragonage::det::{HashMap, HashSet};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use aurora::filetype;
use aurora::resman::ResMan;
use dragonage::gui_options;
use dragonage::guibackend::{
    load_talk_table, start_scene, GameCallbacks, GameTwoDas, GuiBackend, ImageSizes, Message,
    SharedGui, TalkLookup, TwoDaLookup,
};
use flash::avm::{HostValue, Value};
use flash::gfx::Movie;
use flash::movie::Player;
use viewer::gpu::Gpu;
use viewer::gui::{Fit, GuiRenderer, ImageSource};
use winit::keyboard::KeyCode;

/// The movie of the dialog boxes (`GUI.ShowDialogBox`).
pub(crate) const POPUP_LAYER: &str = "popuplayer";

/// Screens that cover the ones below them (the engine shows its own 3D view behind them, which the
/// screens under them must not shine through).
const OPAQUE: [&str; 1] = ["chargen"];

/// The movie of the book the full-screen screens are pages of (`bookback.gfx`): the open book's picture on a black
/// backdrop. The screens' own art is multiplied over its parchment (the blood, the backpack sketch, the quill), so
/// without it that art shows only as a faint shade over the 3D world.
pub(crate) const BOOK_BACK: &str = "bookback";

/// The screens that are pages of the book: those of the movies that start their contents through the
/// `BookContents` library (`SetupShowContents`, with an intro the book's opening starts).
const BOOK_SCREENS: [&str; 9] = [
    "inventory",
    "journal",
    "characterrecord",
    "map",
    "levelup",
    "abilities",
    "store",
    "crafting",
    "tactics",
];

/// The font movie of the Russian locale: the Cyrillic glyphs the English movies' fonts lack (see `start_movie`).
const FALLBACK_FONTS: &str = "fonts_ru-ru";

/// The side, in stage pixels, of the picture held at the mouse while the game holds a drag (the movies' icons are 32 to 48).
const DRAG_ICON: f64 = 40.0;

/// The callbacks a drag names (`GUI.DragData.OnValidDropCallback` and the others): the functions of `DragAndDropable`.
const DRAG_CALLBACKS: &str = "Behaviour.DragAndDropable.";

/// The most passes [`GuiManager::apply_requests`] makes in one call.
const MAX_PASSES: usize = 8;

/// Whether to print each request the GUI makes to stderr: set ORIGINS_GUI_LOG to enable it.
pub fn trace_enabled() -> bool {
    std::env::var_os("ORIGINS_GUI_LOG").is_some()
}

/// What the GUI asked the game to do, collected by [`Callbacks`] for the front end to handle.
#[derive(Debug, Default)]
pub struct Requests {
    /// The module to play (the `LoadModule` fscommand), and the movie that asked.
    pub load: Option<String>,
    pub load_from: String,
    pub new_game: bool,
    pub quit: bool,
    pub back_to_menu: bool,
    /// The death screen resumed the party (`GameModeController.DeathResurrectPartyMessage`).
    pub resurrect: bool,
    /// Screens to open, in order (`GameModeController.PushGUIScreen`).
    pub push: Vec<String>,
    /// How many screens to close (`GameModeController.HideGUIScreen`).
    pub hide: usize,
    /// Functions to call on a screen on display, as (screen, function): the
    /// `GameModeController.InvokeCallbackMessage` of a closing screen, for example
    /// `startmenu2 StartMenu.ShowContents`, which brings the start menu's buttons back.
    pub invoke: Vec<(String, String)>,
    /// A screen asked for a dialog box (`GUI.ShowDialogBox`): the movie that asked.
    pub dialog: Vec<String>,
    /// A screen asked for the item split dialog, the slider of a stack (`GUI.ShowItemSplitDialog`): the movie that asked.
    pub split: Vec<String>,
    /// The Controls tab waits for a key for this binding (`InputMappings.EnableKeyRemappingMessage <label> <n>`, n 1
    /// for the secondary input): its label, and whether it is the secondary input. See [`GuiManager::take_remap`].
    pub remap: Option<(String, bool)>,
    /// Screens that handed a drag to the game (`GUI.StartDragging`): the movie that asked. See [`GuiManager::start_drag`].
    pub drags: Vec<String>,
    /// A dialog box button was pressed (`GUI.InvokeCallback <movie> <function>`), as (movie, function).
    pub callbacks: Vec<(String, String)>,
    /// The button a script's dialog box (`ShowPopup`) was answered with: the function it named
    /// (`DialogBoxCallback0`, ...). Set when the callback names no screen on display.
    pub popup_answer: Option<dragonage::screens_backend::popup::Answer>,
    /// The difficulty the player set in the character creation's dialog (`GameOptions.DifficultyLevel`,
    /// a `difficulty.gda` row). Kept until the new game starts.
    pub difficulty: Option<i32>,
    /// The difficulty the player committed in the Options screen (OK), for the game that is running: the
    /// world's difficulty is set to it at once, as the combat rules read it on every attack. Taken by the play view.
    pub live_difficulty: Option<i32>,
    pub live_graphics_detail: Option<i32>,
    pub special_move_floaties: Option<bool>,
    pub live_special_move_floaties: Option<bool>,
    /// The subtitles the player chose (`GameOptions.SubtitlesLevel`: 0 none, 1 dialogue only, 2 dialogue
    /// and ambient). Kept for the cutscenes, which read it when they start.
    pub subtitles: i32,
    /// The autosave option (`GameOptions.AutoSave`), read by the front end when a script asks for an autosave.
    /// None until the player has chosen, which is the option's default (on).
    pub autosave: Option<bool>,
    /// The pause at the start of a fight (`GameOptions.AutoPauseCombat`), read by the play view each frame.
    pub auto_pause_combat: bool,
    /// Quest destination visibility, shared with the GetGamePlotAssist script routine.
    pub plot_assist: Option<i32>,
    /// The window's mode and size, from the Options screen's video choices (`VideoOptions.FullScreen` and
    /// `ScreenResIndex`). The window applies them when they change. None for the size keeps the window's own.
    pub fullscreen: bool,
    pub window_size: Option<(u32, u32)>,
    /// The gamma the Options screen stores (`VideoOptions.Gamma`, 0 to 1), applied to the main view (see
    /// `viewer::gamma`). None until it is set, which is the stored default (0.5, the identity).
    pub gamma: Option<f32>,
    /// The multisample count the Options screen's anti-aliasing choice asks for (`AntialiasIndex`, see
    /// `gui_options::antialias_samples`). None until it is set. The main renderer takes it when the window is made:
    /// its pipelines are built for one count and the uploaded scenes hold no CPU copy to upload again (pass 641).
    pub antialias: Option<u32>,
    /// `VideoOptions.UseVSync`: None until it is set (the original's ini default, off). The window's present mode follows it.
    pub vsync: Option<bool>,
    /// The save screen's mode (`SaveLoad.SetSaveLoadMode`): 1 saves, 2 loads.
    pub save_mode: f64,
    /// The save screen's commands since the front end last took them: the command and its arguments.
    pub save_commands: Vec<(String, Vec<String>)>,
    /// The book has opened (`GUIBookback.ShowBookContents`): the pages start their contents.
    pub book_opened: bool,
}

/// The game's side of the GUI protocol, writing into [`Requests`].
pub struct Callbacks {
    pub requests: Rc<RefCell<Requests>>,
    /// The movie these callbacks serve, for the requests that depend on who asks.
    pub movie: String,
}

impl Callbacks {
    fn requests(&self) -> std::cell::RefMut<'_, Requests> {
        self.requests.borrow_mut()
    }
}

impl GameCallbacks for Callbacks {
    fn start_new_game(&mut self) {
        self.requests().new_game = true;
    }

    fn load_module(&mut self, module: &str) {
        let from = self.movie.clone();
        let mut requests = self.requests();
        requests.load = Some(module.to_string());
        requests.load_from = from;
    }

    fn quit(&mut self) {
        self.requests().quit = true;
    }

    fn exit_to_start_menu(&mut self) {
        self.requests().back_to_menu = true;
    }

    fn resurrect_party(&mut self) {
        self.requests().resurrect = true;
    }

    fn show_options(&mut self) {
        self.requests().push.push("Options".to_string());
    }

    fn push_screen(&mut self, screen: &str) {
        self.requests().push.push(screen.to_string());
    }

    fn hide_screen(&mut self) {
        // A screen closed without OK (Cancel, or Revert) drops the changes it did not commit. OK commits
        // before it closes, so nothing is pending then.
        crate::options_file::discard();
        self.requests().hide += 1;
    }

    fn set_option(&mut self, name: &str, value: &str) {
        crate::options_file::stage(name, value);
    }

    fn commit_options(&mut self) {
        if let Err(e) = crate::options_file::commit(&mut self.requests()) {
            eprintln!("options: writing the config file failed: {e}");
        }
    }

    fn restore_options(&mut self) {
        for (name, default) in dragonage::gui_options::DEFAULTS {
            crate::options_file::stage(name, &default.to_string());
        }
    }

    fn play_gui_sound(&mut self, sound_type: i32, event: &str) {
        crate::audio::queue_gui_sound(sound_type, event);
    }

    fn stop_gui_sound(&mut self, sound_type: i32) {
        crate::audio::queue_gui_sound_stop(sound_type);
    }

    fn save_load(&mut self, command: &str, args: &[String]) {
        let mut requests = self.requests();
        if command == "SaveLoad.SetSaveLoadMode" {
            requests.save_mode = args
                .first()
                .and_then(|a| a.trim().parse::<f64>().ok())
                .unwrap_or(0.0);
        } else {
            requests
                .save_commands
                .push((command.to_string(), args.to_vec()));
        }
    }
}

/// The movie file (without `.gfx`) of a GUI screen, by the name the scripts give it: `Options`,
/// `GUI_OPTIONS`, `CharacterRecord` and `GUI_CHARACTER_RECORD` are all the same screen. The
/// screens are named by their Flash class, and the class's movie is its name in lower case, with
/// a few that differ (the options screen is `optionsmenu`). A name that is in none of those is
/// taken as the movie's own name.
pub fn screen_movie(screen: &str) -> String {
    let key: String = screen
        .to_ascii_lowercase()
        .trim_start_matches("gui_")
        .chars()
        .filter(|c| *c != '_')
        .collect();
    let movie = match key.as_str() {
        "options" => "optionsmenu",
        "credits" => "credits",
        "characterrecord" => "characterrecord",
        "chargen" | "creation" => "chargen",
        "inventory" | "containerinventory" => "inventory",
        "journal" => "journal",
        "map" => "map",
        "worldmap" => "worldmap",
        "tactics" => "tactics",
        "spellstalents" | "spells" | "talents" | "skills" => "abilities",
        "chanters" => "chanters",
        "saveload" => "saveload",
        "saving" => "savescreen",
        "deathscreen" => "deathscreen",
        "partypicker" => "partypicker",
        "armycontrol" => "armycontrol",
        "debugoptions" => "debugoptions",
        "debug" => "debug",
        "fademap" => "fademap",
        "itemupgrade" => "itemupgrade",
        "itemexamine" => "itemexamine",
        "crafting" => "crafting",
        "login" => "login",
        "loginconnecting" => "loginconnecting",
        "loginnewaccount" => "loginnewaccount",
        "logintos" => "loginviewtos",
        "levelup" => "levelup",
        "floatylayer" => "floatylayer",
        "slideshow" => "slideshow",
        "conversation" => "conversation",
        "cutscene" => "cutscene",
        "bookfront" => "bookfront",
        "bookback" => "bookback",
        "navbar" => "navbar",
        "quickbar" => "quickbar",
        "minimap" => "minimap",
        "portraits" => "portraits",
        "notifications" => "notifications",
        "tooltips" => "tooltips",
        "store" => "store",
        "loading" | "customloading" => "load_town",
        "lightloading" => "load_light",
        "fadetoblackloading" => "load_fade",
        "contentmanager" => "prccontentmanager",
        "purchaseconfirm" => "purchaseconfirm",
        "purchasingcontent" => "purchasingcontent",
        "contentinstalling" => "contentinstalling",
        "screenshots" => "guiscreenshots",
        "communityfeatures" => "guicommunityfeatures",
        "achievementunlocked" => "guiachievementunlocked",
        "mainmenu" => "mainmenu",
        "startmenu" | "startmenu2" => "startmenu2",
        _ => return key,
    };
    movie.to_string()
}

/// The credits roll reads its text from `GUICredits.CreditsText` and the number of its lines from
/// `GUICredits.CreditsNewlines`. The text is the install's English credits file.
fn set_credits(backend: &mut GuiBackend, rm: &ResMan) {
    let Some(txt) = filetype::from_extension("txt") else {
        return;
    };
    let Ok(data) = rm.get("credits_core_pc_en-us", txt) else {
        eprintln!("warning: the credits text credits_core_pc_en-us.txt is missing");
        return;
    };
    let text = String::from_utf8_lossy(&data).into_owned();
    backend.set_value(
        "GUICredits.CreditsNewlines",
        HostValue::Number(text.lines().count() as f64),
    );
    backend.set_value("GUICredits.CreditsText", HostValue::String(text.into()));
}

/// The sizes of the images a screen loads by name (`loadMovie("img://...")`). The atlases are read
/// when the first size is asked for.
struct GameImageSizes {
    rm: Arc<ResMan>,
    images: RefCell<Option<crate::frontend::GameImages>>,
    cache: RefCell<HashMap<String, Option<(u32, u32)>>>,
}

impl ImageSizes for GameImageSizes {
    fn size(&self, name: &str) -> Option<(u32, u32)> {
        let key = name.to_ascii_lowercase();
        if let Some(size) = self.cache.borrow().get(&key) {
            return *size;
        }
        let size = self
            .images
            .borrow_mut()
            .get_or_insert_with(|| crate::frontend::GameImages::new(Arc::clone(&self.rm)))
            .size(name);
        if std::env::var_os("ORIGINS_IMG_LOG").is_some() {
            eprintln!("image size asked: {name} -> {size:?}");
        }
        self.cache.borrow_mut().insert(key, size);
        size
    }
}

/// The game talk table as shared between the screens.
struct SharedTalk {
    source: Rc<dyn TalkLookup>,
    resolve_controls: bool,
}

impl TalkLookup for SharedTalk {
    fn text(&self, id: u32) -> Option<String> {
        let text = self.source.text(id)?;
        if !self.resolve_controls || !text.contains("/>") {
            return Some(text);
        }
        let saved = crate::options_file::saved();
        Some(gui_options::replace_key_tags(
            &text,
            |label| gui_options::primary_input(label, &saved),
            |id| self.source.text(id),
        ))
    }
}

/// A GFX movie running under the game's GUI backend.
pub struct Movie2d {
    /// The movie's name, as a `.gfx` resource.
    pub name: String,
    pub player: Player,
    pub backend: Rc<RefCell<GuiBackend>>,
    /// How many of the backend's messages [`GuiManager::take_messages`] has handed out.
    seen: usize,
    /// The token observers the movie registered (see [`TokenWatches`]).
    watches: TokenWatches,
}

/// The token observers one movie registered with `TokenManager.AddTokenObserverWithID`, as the game delivers them.
///
/// The movie appends each registration to `TokenManager.AddTokenObserverBatchData` (three entries: the id, the token,
/// the delay) and each removal to `TokenManager.RemoveTokenObserverBatchData` (the id). Neither array is emptied, so the
/// game reads each entry once, from the place it last stopped (`adds_read`, `removes_read`). A registration is kept by
/// its id, and a later one under the same id takes its place (the movie's `cm_mapCallbacks.<id>` is overwritten the
/// same way). Reading the arrays from the start every frame, as the game did, kept a registration the movie had
/// removed: a list that re-pointed its observer (`GUICrafting.Recipes.N.Ingredients`, after a tab switch) had two
/// tokens under one id, and was delivered both values every frame, so its rows were rebuilt every frame with no text.
#[derive(Debug, Default)]
pub struct TokenWatches {
    adds_read: usize,
    removes_read: usize,
    watches: BTreeMap<u32, Watch>,
}

#[derive(Debug)]
struct Watch {
    token: String,
    /// The value last delivered to the callback; None until the first delivery.
    delivered: Option<HostValue>,
}

impl TokenWatches {
    /// How many registrations have been read: the index of the next one in the batch array (three entries each).
    pub fn adds_read(&self) -> usize {
        self.adds_read
    }

    /// How many removals have been read: the index of the next one in the removal array.
    pub fn removes_read(&self) -> usize {
        self.removes_read
    }

    /// Apply the registrations and removals the movie appended since the last call, the removals first (a list
    /// removes its observer and then registers the new one, in that order, in each refresh).
    pub fn apply(&mut self, adds: &[(u32, String)], removes: &[u32]) {
        self.adds_read += adds.len();
        self.removes_read += removes.len();
        for id in removes {
            self.watches.remove(id);
        }
        for (id, token) in adds {
            if self.watches.get(id).is_some_and(|w| &w.token == token) {
                continue;
            }
            self.watches.insert(
                *id,
                Watch {
                    token: token.clone(),
                    delivered: None,
                },
            );
        }
    }

    /// The callbacks to call: the observers whose token's value (`notify`) changed since they were last called, with
    /// the value. An unset token is delivered once, when it stops having a value: the movie then hides what showed it
    /// (an empty party slot's portrait is hidden by its null token). A token never delivered and still unset is no change.
    pub fn pending(&mut self, notify: impl Fn(&str) -> HostValue) -> Vec<(u32, HostValue)> {
        let mut calls = Vec::new();
        for (&id, watch) in &mut self.watches {
            let value = notify(&watch.token);
            let changed = match (&value, &watch.delivered) {
                (HostValue::Null, Some(previous)) => !matches!(previous, HostValue::Null),
                (HostValue::Null, None) => false,
                (_, previous) => previous.as_ref() != Some(&value),
            };
            if changed {
                watch.delivered = Some(value.clone());
                calls.push((id, value));
            }
        }
        calls
    }
}

/// The entries of the movie's token batch array `array` from index `from` on, as the movie holds them.
fn batch_entries(player: &mut Player, array: &str, from: usize) -> Vec<Value> {
    let Ok(Value::Object(batch)) = player.vm().get_variable(array) else {
        return Vec::new();
    };
    let length = match player.vm().get_member(batch, "length") {
        Ok(Value::Number(n)) => n as usize,
        _ => 0,
    };
    (from..length)
        .filter_map(|at| player.vm().get_member(batch, &at.to_string()).ok())
        .collect()
}

/// Load the movie `name` (a `.gfx` resource) and start it as the game does. Its messages go to
/// `requests`, and its talk strings come from `talk`.
pub fn start_movie(
    rm: &ResMan,
    name: &str,
    requests: &Rc<RefCell<Requests>>,
    talk: &Rc<dyn TalkLookup>,
    twodas: &Rc<dyn TwoDaLookup>,
    sizes: &Rc<dyn ImageSizes>,
    defaults: &HashMap<String, HostValue>,
) -> Result<Movie2d> {
    let gfx =
        filetype::from_extension("gfx").ok_or_else(|| anyhow!("the gfx file type is unknown"))?;
    let data = rm
        .get(name, gfx)
        .with_context(|| format!("reading {name}.gfx"))?;
    let mut movie = Movie::parse_with_resolver(&data, &mut |import: &str| rm.get(import, gfx).ok())
        .map_err(|e| anyhow!("parsing {name}.gfx: {e:?}"))?;
    // The movies' fonts have no Cyrillic: the save names and areas are written in Cyrillic when the game
    // is played in Russian, so the Russian locale's font movie supplies the glyphs the fonts lack.
    if let Ok(font_data) = rm.get(FALLBACK_FONTS, gfx) {
        match Movie::parse_with_resolver(&font_data, &mut |import: &str| rm.get(import, gfx).ok()) {
            Ok(fallback) => movie.add_fallback_glyphs(&fallback),
            Err(e) => eprintln!("warning: {FALLBACK_FONTS}.gfx has no fallback glyphs: {e:?}"),
        }
    }

    let mut backend = GuiBackend::new(Box::new(Callbacks {
        requests: Rc::clone(requests),
        movie: name.to_string(),
    }));
    backend.set_talk_table(Box::new(SharedTalk {
        source: Rc::clone(talk),
        resolve_controls: name == POPUP_LAYER,
    }));
    backend.set_twodas(Rc::clone(twodas));
    backend.set_image_sizes(Rc::clone(sizes));
    // What the game tells every screen before it starts (the module's name, the campaigns' names)
    for (name, value) in defaults {
        backend.set_value(name, value.clone());
    }
    if name == "credits" {
        set_credits(&mut backend, rm);
    }
    if matches!(name, "startmenu2" | "mainmenu") {
        for (token, value) in dragonage::screens_backend::menu::logged_out_values() {
            backend.set_value(token, value);
        }
    }
    if name == "startmenu2" {
        for (name, value) in dragonage::screens_backend::menu::start_menu_values() {
            backend.set_value(&name, value);
        }
    }
    // The Controls rows, and the HUD's key labels (the quickslot keys read InputMappings too)
    if matches!(name, "optionsmenu" | "portraits" | "quickbar" | "minimap") {
        gui_options::apply_key_bindings(&mut backend);
    }
    // The Options screen shows the settings the config file holds (see `options_file`), and the keys it rebound
    if name == "optionsmenu" {
        let show = requests
            .borrow()
            .special_move_floaties
            .unwrap_or_else(|| dragonage::gui_options::installed_special_move_floaties(rm.root()));
        gui_options::set_option(
            &mut backend,
            "GameOptions.ShowSpecialMoveFloaties",
            if show { "1" } else { "0" },
        );
        for (option, value) in crate::options_file::saved() {
            if gui_options::key_option(&option).is_some() {
                gui_options::set_key_option(&mut backend, &option, &value);
            } else {
                gui_options::set_option(&mut backend, &option, &value);
            }
        }
    }
    // A closing screen calls back into the screen below it, which is on display in the same stack
    let invoke = Rc::clone(requests);
    backend.on_message("GameModeController.InvokeCallbackMessage", move |args| {
        if let [screen, function] = args {
            invoke
                .borrow_mut()
                .invoke
                .push((screen.clone(), function.clone()));
        }
    });
    // The dialog boxes: a screen sets the GUIPopupLayer attributes and asks for one, and the popup
    // layer's buttons name the function of the screen to call (see `GuiManager::apply_requests`)
    let dialog = Rc::clone(requests);
    let from = name.to_string();
    let split = Rc::clone(requests);
    let split_from = from.clone();
    backend.on_message("GUI.ShowDialogBox", move |_| {
        dialog.borrow_mut().dialog.push(from.clone())
    });
    backend.on_message("GUI.ShowItemSplitDialog", move |_| {
        split.borrow_mut().split.push(split_from.clone())
    });
    let drag = Rc::clone(requests);
    let drag_from = name.to_string();
    backend.on_message("GUI.StartDragging", move |_| {
        drag.borrow_mut().drags.push(drag_from.clone())
    });
    let remap = Rc::clone(requests);
    backend.on_message("InputMappings.EnableKeyRemappingMessage", move |args| {
        if let [label, secondary] = args {
            remap.borrow_mut().remap = Some((label.clone(), secondary.trim() != "0"));
        }
    });
    let callback = Rc::clone(requests);
    backend.on_message("GUI.InvokeCallback", move |args| {
        if let [movie, function] = args {
            callback
                .borrow_mut()
                .callbacks
                .push((movie.clone(), function.clone()));
        }
    });
    let result = Rc::clone(requests);
    backend.on_message(
        dragonage::screens_backend::popup::SCRIPT_RESULT,
        move |args| {
            if let [kind, button, owner] = args {
                result.borrow_mut().popup_answer =
                    dragonage::screens_backend::popup::Answer::parse(kind, button, owner);
            }
        },
    );
    // What the game tells the GUI: its contents are shown, and the welcome message is done
    backend.set_value("GameMode.ShowStartMenuContents", HostValue::Number(1.0));
    // The start menu's version line (`Client.VersionString`, `Version_init`) and the Controls tab's message line
    // (`InputMappings.RemappingError`, empty until a key is refused). The exe's version text is unread: the install's
    // patch level and the port's name (GUESSED).
    backend.set_value(
        "Client.VersionString",
        HostValue::String(format!("Version 1.05 (OpenDAO {})", env!("CARGO_PKG_VERSION")).into()),
    );
    backend.set_value("InputMappings.RemappingError", HostValue::String("".into()));
    backend.set_value(
        "ClientOptions.GameOptions.SkipWelcomeMessage",
        HostValue::Number(1.0),
    );
    let backend = Rc::new(RefCell::new(backend));
    let mut player = Player::named(name, movie, Box::new(SharedGui(Rc::clone(&backend))));
    // A screen names itself by its resource name, without the extension: the dialog boxes call back into it by
    // `_root.Filename`, and the item radial tests it for "store" and "inventory" (pass 339)
    let _ = player
        .vm()
        .set_variable("Filename", Value::String(name.to_string().into()));
    start_scene(&mut player);
    Ok(Movie2d {
        name: name.to_string(),
        player,
        backend,
        seen: 0,
        watches: TokenWatches::default(),
    })
}

/// The talk table, loaded once for every screen.
pub fn talk_table(rm: &ResMan) -> Result<Rc<dyn TalkLookup>> {
    let table = load_talk_table(rm).map_err(|e| anyhow!(e))?;
    Ok(Rc::from(table))
}

/// The screens on display, bottom first. `floor` is how many of them are not closed by a hide:
/// the base, when there is one.
pub struct GuiManager {
    rm: Arc<ResMan>,
    requests: Rc<RefCell<Requests>>,
    talk: Rc<dyn TalkLookup>,
    twodas: Rc<dyn TwoDaLookup>,
    sizes: Rc<dyn ImageSizes>,
    /// Attributes every screen starts with (see [`GuiManager::set_default`]).
    defaults: HashMap<String, HostValue>,
    screens: Vec<Movie2d>,
    /// Independent HUD movies share input. Stacked screens give it to the foreground movie.
    pointer_passthrough: bool,
    floor: usize,
    /// The file named by ORIGINS_GUI_LOG, which gets every request the screens make that the
    /// backend cannot answer.
    log: Option<std::fs::File>,
    logged: HashSet<String>,
    /// The messages a closed screen sent while it finished, by movie name (see `take_messages`).
    closed: Vec<(String, Message)>,
    /// The attribute stores of the screens closed since the messages above were last taken, by movie name: the
    /// chargen's Play sends its name (`SetValueUnicode`), `CharGenSelectName` and `CharGenEnd` in one frame, and the
    /// screen is gone when the game reads the name (see `value_of`).
    closed_backends: HashMap<String, Rc<RefCell<GuiBackend>>>,
    /// The frame has a 3D view drawn behind the screens (see [`GuiManager::set_underlay`]).
    underlay: bool,
    /// The area the game is in, the save screen's name prompt starts with it (see [`GuiManager::set_area_name`]).
    area_name: String,
    /// The screen whose drag the game holds (`GUI.StartDragging`, see [`GuiManager::start_drag`]).
    dragging: Option<String>,
    /// The screens that asked for the item split dialog and wait one frame for the host to feed the stack's fields
    /// (`GUIPopupLayer.ItemStack.*`, which the dialog reads once, as it starts; see [`GuiManager::pending_split`]).
    split_wait: Vec<String>,
    /// The book behind the pages while it plays its outro (see [`GuiManager::hide_top`]): off the stack, so the screens
    /// count as closed at once, and dropped when the movie says it is done (`GUIBookback.HideBookBack`).
    leaving_book: Option<Movie2d>,
    /// How long the book has been leaving (milliseconds).
    leaving_ms: u32,
}

/// The longest the book's outro is waited for (the movie's own is 20 frames).
const BOOK_OUTRO_LIMIT_MS: u32 = 3000;

impl GuiManager {
    /// The screens of the install whose GDA names are `names` (the 2DA tables the GUI reads).
    pub fn new(
        rm: Arc<ResMan>,
        names: &[(String, u16)],
        requests: Rc<RefCell<Requests>>,
    ) -> Result<GuiManager> {
        let talk = talk_table(&rm)?;
        let twodas: Rc<dyn TwoDaLookup> = Rc::new(GameTwoDas::new(Arc::clone(&rm), names));
        let sizes: Rc<dyn ImageSizes> = Rc::new(GameImageSizes {
            rm: Arc::clone(&rm),
            images: RefCell::new(None),
            cache: RefCell::new(HashMap::default()),
        });
        let log = std::env::var_os("ORIGINS_GUI_LOG").map(|path| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap_or_else(|e| panic!("opening ORIGINS_GUI_LOG {path:?}: {e}"))
        });
        Ok(GuiManager {
            rm,
            requests,
            talk,
            twodas,
            sizes,
            defaults: HashMap::default(),
            screens: Vec::new(),
            pointer_passthrough: false,
            floor: 0,
            log,
            logged: HashSet::default(),
            closed: Vec::new(),
            closed_backends: HashMap::default(),
            underlay: false,
            area_name: String::new(),
            dragging: None,
            split_wait: Vec::new(),
            leaving_book: None,
            leaving_ms: 0,
        })
    }

    /// Append the requests no screen could answer, each once, to the log.
    /// Report what the screens did wrong: each script error of a screen once, on stderr (a silent
    /// failure of a screen's script left its lists empty), and each request the backend cannot
    /// answer once in the ORIGINS_GUI_LOG file.
    fn write_log(&mut self) {
        for screen in &self.screens {
            for error in screen.player.errors() {
                let line = format!("{}: script error: {error}", screen.name);
                if self.logged.insert(line.clone()) {
                    eprintln!("{line}");
                }
            }
        }
        let Some(log) = self.log.as_mut() else {
            return;
        };
        for screen in &self.screens {
            for method in screen.player.missing_methods() {
                let line = format!("{}: missing method {method}", screen.name);
                if self.logged.insert(line.clone()) {
                    let _ = writeln!(log, "{line}");
                }
            }
            for request in screen.backend.borrow().unknown() {
                let line = format!("{}: {request}", screen.name);
                if self.logged.insert(line.clone()) {
                    // A log that cannot be written is not worth stopping the game for
                    let _ = writeln!(log, "{line}");
                }
            }
        }
    }

    /// Replace every screen with the base movie `name` (a `.gfx` resource), which cannot be hidden.
    pub fn set_base(&mut self, name: &str) -> Result<()> {
        self.screens.clear();
        self.floor = 0;
        let base = start_movie(
            &self.rm,
            name,
            &self.requests,
            &self.talk,
            &self.twodas,
            &self.sizes,
            &self.defaults,
        )?;
        self.screens.push(base);
        self.floor = 1;
        Ok(())
    }

    /// Remove every screen, the base included.
    pub fn clear(&mut self) {
        self.screens.clear();
        self.floor = 0;
    }

    /// Set the save screen's mode as the game's `SaveLoad.SetSaveLoadMode` does (1 saves, 2 loads).
    pub fn set_save_mode(&mut self, mode: f64) {
        self.requests.borrow_mut().save_mode = mode;
    }

    /// Open the screen `screen` on top of the others.
    pub fn push(&mut self, screen: &str) -> Result<()> {
        self.push_with(screen, &[])
    }

    /// Set attributes for this opening only, before the movie runs its first frame.
    pub fn push_with(&mut self, screen: &str, values: &[(String, HostValue)]) -> Result<()> {
        let movie = screen_movie(screen);
        if movie == "saveload" {
            self.set_save_list();
        }
        if movie == "guiscreenshots" {
            self.set_screenshot_list();
        }
        let local_defaults;
        let defaults = if values.is_empty() {
            &self.defaults
        } else {
            local_defaults = self.defaults.iter().map(|(key, value)| (key.clone(), value.clone()))
                .chain(values.iter().cloned()).collect();
            &local_defaults
        };
        let screen = start_movie(
            &self.rm,
            &movie,
            &self.requests,
            &self.talk,
            &self.twodas,
            &self.sizes,
            defaults,
        )
        .with_context(|| format!("opening the GUI screen {screen:?}"))?;
        if BOOK_SCREENS.contains(&movie.as_str()) {
            self.open_book()?;
        }
        if !self.pointer_passthrough {
            self.abort_drag();
            if let Some(previous) = self.screens.last_mut() {
                previous.player.cancel_pointer();
            }
        }
        self.screens.push(screen);
        Ok(())
    }

    /// Put the book under the screens (`bookback.gfx`), if it is not there: the pages are drawn over it. It shows
    /// its black backdrop (`GUIBookback.ShowBlack`) and opens (`GUI.ShowBookBack`); when it has opened it
    /// tells the game (`GUIBookback.ShowBookContents`), and the pages start their contents (see `apply_requests`).
    fn open_book(&mut self) -> Result<()> {
        if self.has_screen(BOOK_BACK) {
            return Ok(());
        }
        self.leaving_book = None;
        let mut book = start_movie(
            &self.rm,
            BOOK_BACK,
            &self.requests,
            &self.talk,
            &self.twodas,
            &self.sizes,
            &self.defaults,
        )
        .context("opening the book behind the screens")?;
        {
            let mut backend = book.backend.borrow_mut();
            backend.set_value("GUI.ShowBookBack", HostValue::Number(1.0));
            // Pass 770: the black backdrop is off, so the world shows behind the book's rim, blurred and desaturated
            // (`da_blurdesaturate`, see `viewer::panel_blur`); GUESSED that the original's ShowBlack is that switch
            backend.set_value("GUIBookback.ShowBlack", HostValue::Number(0.0));
            let opened = Rc::clone(&self.requests);
            backend.on_message("GUIBookback.ShowBookContents", move |_| {
                opened.borrow_mut().book_opened = true
            });
        }
        // The root frame sets the scene class, and the scene starts after it
        book.player.update(17);
        start_scene(&mut book.player);
        self.screens.push(book);
        Ok(())
    }

    /// Set the save screen's list and mode from the saves folder, before it opens. The members of an
    /// earlier list that this one lacks are removed.
    fn set_save_list(&mut self) {
        use dragonage::screens_backend::saveload;
        let mode = if self.requests.borrow().save_mode == saveload::SAVE_MODE {
            saveload::SAVE_MODE
        } else {
            saveload::LOAD_MODE
        };
        let slots = saveload::slot_views(&saveload::saves_folder());
        let values = saveload::values(mode, &slots, &self.new_save_text(), &self.area_name);
        let fresh: dragonage::det::HashSet<&str> =
            values.iter().map(|(name, _)| name.as_str()).collect();
        let stale: Vec<String> = self
            .defaults
            .keys()
            .filter(|k| k.starts_with(saveload::LIST) && !fresh.contains(k.as_str()))
            .cloned()
            .collect();
        for name in stale {
            self.defaults.remove(&name);
        }
        for (name, value) in values {
            self.defaults.insert(name, value);
        }
    }

    /// Set the gallery's pictures from the screenshots folder, before it opens (pass 641). The members of an earlier
    /// list that this one lacks are removed.
    fn set_screenshot_list(&mut self) {
        use dragonage::screens_backend::screenshots;
        let files = screenshots::folder().map_or_else(Vec::new, |dir| screenshots::files(&dir));
        let values = screenshots::values(&files);
        self.defaults.retain(|name, _| {
            !(name.starts_with("GUIScreenshots.Screenshots.")
                || name.starts_with("GUIScreenshots.Selected.")
                || name.starts_with("GUIScreenshots.Online.")
                || name.starts_with("GUIScreenshots.Descriptions."))
        });
        for (name, value) in values {
            self.defaults.insert(name, value);
        }
    }

    /// Re-read the saves folder into the save screen on display (after a save or a delete). The list token
    /// changes with the members, so the screen's observer re-synchronises the list. The members past the
    /// new count are removed. Nothing happens when the save screen is not on display.
    pub fn refresh_save_list(&mut self) {
        use dragonage::screens_backend::saveload;
        if !self.has_screen("saveload") {
            return;
        }
        let mode = if self.requests.borrow().save_mode == saveload::SAVE_MODE {
            saveload::SAVE_MODE
        } else {
            saveload::LOAD_MODE
        };
        let slots = saveload::slot_views(&saveload::saves_folder());
        for (name, value) in saveload::values(mode, &slots, &self.new_save_text(), &self.area_name)
        {
            self.set_value_of("saveload", &name, value);
        }
        // The members the shorter list no longer has (each member's fields are removed with it)
        for index in saveload::member_count(mode, &slots)..saveload::MAX_MEMBERS {
            for name in saveload::member_attributes(index) {
                self.remove_value_of("saveload", &name);
            }
        }
    }

    /// Close the top screen, unless it is the base. Returns whether one was closed. The screen
    /// finishes first (`GUISystem.FinishSceneFromGame`), as the game closes it: the finish is
    /// where a screen tells the one below it to show its contents again.
    pub fn hide_top(&mut self) -> bool {
        if self.screens.len() > self.floor {
            if trace_enabled() {
                if let Some(top) = self.screens.last() {
                    eprintln!("gui: closing {}", top.name);
                }
            }
            if let Some(top) = self.screens.last_mut() {
                // A screen without a finish is not an error, as in start_scene
                let _ = top
                    .player
                    .vm()
                    .call_global("GUISystem.FinishSceneFromGame", &[]);
            }
            // What the screen said while it finished (the chargen's CharGenEnd) outlives it
            if let Some(top) = self.screens.last() {
                let sent = top.backend.borrow().messages_from(top.seen).to_vec();
                let name = top.name.clone();
                if !sent.is_empty() {
                    self.closed_backends
                        .insert(name.clone(), Rc::clone(&top.backend));
                }
                self.closed
                    .extend(sent.into_iter().map(|m| (name.clone(), m)));
            }
            self.screens.pop();
            // The book goes with its last page
            if self.screens.len() > self.floor
                && self.screens.last().is_some_and(|s| s.name == BOOK_BACK)
            {
                if let Some(book) = self.screens.pop() {
                    self.leave_book(book);
                }
                self.requests.borrow_mut().book_opened = false;
                self.defaults.remove("GUIBookback.ShowContents");
            }
            true
        } else {
            false
        }
    }

    /// The last page is gone: the book plays its outro. `GUI.ShowBookBack` set to 0 is what starts it (its observer in
    /// `bookback.gfx` sends `GUIBookback.HideBookFrontMessage` and plays the "outro" frames, which end by sending
    /// `GUIBookback.HideBookBack`); the book is drawn until then, and the black backdrop goes with it
    /// (`GUIBookback.ShowBlack`). That the exe sets the tokens when the last page closes is read from the movie, not
    /// traced in the exe. A book whose outro never ends is dropped after [`BOOK_OUTRO_LIMIT_MS`].
    fn leave_book(&mut self, book: Movie2d) {
        {
            let mut backend = book.backend.borrow_mut();
            backend.set_value("GUI.ShowBookBack", HostValue::Number(0.0));
            backend.set_value("GUIBookback.ShowBlack", HostValue::Number(0.0));
        }
        self.leaving_ms = 0;
        self.leaving_book = Some(book);
    }

    /// Open and close the screens the GUI asked for since the last call: the closes first, then
    /// the opens, in the order they were sent. A close makes the screen finish, and its finish
    /// calls back into the screen below (`invoke`), so the requests a pass makes are applied by
    /// the next pass, until none are left.
    pub fn apply_requests(&mut self) {
        // The row that waits for a key shows its selection (the movie's `RemappingPrimary` or `RemappingSecondary`)
        let remap = self.requests.borrow().remap.clone();
        if let Some((label, secondary)) = remap {
            let side = if secondary { "Secondary" } else { "Primary" };
            let name = format!("InputMappings.Mappings.{label}.Remapping{side}");
            self.set_value_of("optionsmenu", &name, HostValue::Number(1.0));
        }
        // The book has opened: the pages start their contents (`BookContents.SetupShowContents` waits for this)
        if std::mem::take(&mut self.requests.borrow_mut().book_opened) {
            self.set_default("GUIBookback.ShowContents", HostValue::Number(1.0));
            self.set_value("GUIBookback.ShowContents", HostValue::Number(1.0));
        }
        // The split dialogs the last frame's requests asked for open now: the host fed their stack's fields since
        for from in std::mem::take(&mut self.split_wait) {
            self.show_split_dialog(&from);
        }
        for _ in 0..MAX_PASSES {
            let (push, hide, invoke, dialogs, splits, callbacks, drags) = {
                let mut requests = self.requests.borrow_mut();
                (
                    std::mem::take(&mut requests.push),
                    std::mem::take(&mut requests.hide),
                    std::mem::take(&mut requests.invoke),
                    std::mem::take(&mut requests.dialog),
                    std::mem::take(&mut requests.split),
                    std::mem::take(&mut requests.callbacks),
                    std::mem::take(&mut requests.drags),
                )
            };
            if push.is_empty()
                && hide == 0
                && invoke.is_empty()
                && dialogs.is_empty()
                && splits.is_empty()
                && callbacks.is_empty()
                && drags.is_empty()
            {
                break;
            }
            for from in drags {
                self.start_drag(&from);
            }
            for from in dialogs {
                self.show_dialog(&from);
            }
            for from in splits {
                self.split_wait.push(from);
            }
            for (movie, function) in callbacks {
                self.dialog_callback(&movie, &function);
            }
            if trace_enabled() {
                eprintln!("gui request: {hide} hide, push {push:?}, invoke {invoke:?}");
            }
            for _ in 0..hide {
                self.hide_top();
            }
            for screen in push {
                if let Err(e) = self.push(&screen) {
                    eprintln!("error: {e:#}");
                }
            }
            for (screen, function) in invoke {
                self.invoke(&screen, &function);
            }
        }
        self.write_log();
    }

    /// A screen handed a drag to the game (`GUI.StartDragging`, sent by `Behaviour.DragAndDropable.StartExternalDrag`
    /// when the item or ability dragged has somewhere else to go than its own list). The game holds the drag: it
    /// sets `GUI.Dragging` (what the drop targets' roll-overs read), draws the picture the movie named
    /// (`GUI.DragData.DragImage`) at the mouse, and calls the movie's pick-up callback. The release ends it (see
    /// [`GuiManager::stop_drag`]). Pass 593; the exe's handler of `StartDraggingMessage` is the vtable method behind 0x60a193.
    fn start_drag(&mut self, from: &str) {
        let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name == from) else {
            return;
        };
        let image = match screen.backend.borrow().value("GUI.DragData.DragImage") {
            HostValue::String(name) => name.to_string(),
            _ => String::new(),
        };
        screen
            .backend
            .borrow_mut()
            .set_value("GUI.Dragging", HostValue::Number(1.0));
        if trace_enabled() {
            eprintln!("gui: {from} drags {image:?}");
        }
        match screen
            .player
            .vm()
            .call_global("Behaviour.DragAndDropable.OnPickupExternal", &[])
        {
            Ok(_) | Err(flash::avm::Error::NotFound(_)) => {}
            Err(e) => eprintln!("error: {from}: OnPickupExternal: {e:?}"),
        }
        self.dragging = Some(from.to_string());
    }

    /// Whether the game holds a drag a screen handed it.
    pub fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    /// The `GUI.DragData.*` attributes of the screen whose drag the game holds (what the drop targets of other movies read
    /// through `IsExternalDropAcceptable`), empty when none is held.
    pub fn drag_values(&self) -> Vec<(String, HostValue)> {
        let Some(from) = &self.dragging else {
            return Vec::new();
        };
        match self.screens.iter().rev().find(|s| &s.name == from) {
            Some(screen) => screen.backend.borrow().values_with_prefix("GUI.DragData."),
            None => Vec::new(),
        }
    }

    /// The drag another manager's screen holds is over a screen of this one: the screen `movie` is given the drag's attributes
    /// (`GUI.Dragging` and `GUI.DragData.*`, what its drop targets read) and runs `StopExternalDrag`, as the exe has every
    /// movie do on the release (0x60f5e0). The drag's callbacks that it asks for are returned as (movie, function), not run:
    /// `OnValidDropExternal` when a target of the movie took the drop, `OnInvalidDropExternal` when none did.
    pub fn drop_external(
        &mut self,
        movie: &str,
        values: Vec<(String, HostValue)>,
    ) -> Vec<(String, String)> {
        let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name == movie) else {
            return Vec::new();
        };
        {
            let mut backend = screen.backend.borrow_mut();
            for (name, value) in values {
                backend.set_value(&name, value);
            }
            backend.set_value("GUI.Dragging", HostValue::Number(1.0));
        }
        let result = screen.player.vm().call_global(
            "Behaviour.DragAndDropable.StopExternalDrag",
            &[Value::Boolean(false)],
        );
        if let Err(e) = result {
            eprintln!("error: {movie}: StopExternalDrag: {e:?}");
        }
        screen
            .backend
            .borrow_mut()
            .set_value("GUI.Dragging", HostValue::Number(0.0));
        let mut requests = self.requests.borrow_mut();
        let (ours, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut requests.callbacks)
            .into_iter()
            .partition(|(_, function)| function.starts_with(DRAG_CALLBACKS));
        requests.callbacks = rest;
        ours
    }

    /// Tell the screen `movie` a drag of another manager's screen is on (`values` are its `GUI.Dragging` and
    /// `GUI.DragData.*`) or over (`values` empty): its drop targets light up while the mouse is over one that accepts
    /// the drag (`DropTarget.onMouseMove` reads `GUI.Dragging`).
    pub fn set_drag_on(&mut self, movie: &str, on: bool, values: Vec<(String, HostValue)>) {
        let Some(screen) = self.screens.iter().rev().find(|s| s.name == movie) else {
            return;
        };
        let mut backend = screen.backend.borrow_mut();
        for (name, value) in values {
            backend.set_value(&name, value);
        }
        backend.set_value("GUI.Dragging", HostValue::Number(f64::from(u8::from(on))));
    }

    /// Whether the screen `movie` holds an internal drag: an impostor clip follows the mouse (`StartInternalDrag`, which a drop
    /// on an occupied quickslot starts for the ability it displaces: that one is carried until the next release).
    pub fn holds_internal_drag(&mut self, movie: &str) -> bool {
        let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name == movie) else {
            return false;
        };
        matches!(
            screen
                .player
                .vm()
                .call_global("Behaviour.DragAndDropable.InternalDragAndDropActive", &[]),
            Ok(Value::Object(_))
        )
    }

    /// Show the picture `image` (an icon's name, without the extension) at the mouse in the screen `movie`, or take it away
    /// (None): the picture of the item or ability a drag holds. The engine draws it, and over everything, so it is held in
    /// the movie drawn last.
    pub fn set_drag_icon(&mut self, movie: &str, image: Option<&str>) {
        let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name == movie) else {
            return;
        };
        match image {
            // An ability's icon is named without its extension (the movies add `.dds` when they load it,
            // `MovieUtils.LoadImageFixedSize`), an item's with it
            Some(image) if !image.is_empty() => {
                let file = if image.contains('.') {
                    image.to_string()
                } else {
                    format!("{image}.dds")
                };
                screen.player.show_drag_icon(&file, DRAG_ICON, DRAG_ICON)
            }
            _ => screen.player.hide_drag_icon(),
        }
    }

    /// Run the callback `function` the drag named (`Behaviour.DragAndDropable.OnValidDropExternal`, sent as
    /// `GUI.InvokeCallback <movie> <function>`) on the screen `movie` that started it.
    pub fn run_drag_callback(&mut self, movie: &str, function: &str) {
        let Some(screen) = self
            .screens
            .iter_mut()
            .rev()
            .find(|s| s.name.eq_ignore_ascii_case(movie))
        else {
            return;
        };
        if let Err(e) = screen.player.vm().call_global(function.trim(), &[]) {
            eprintln!("error: {movie}: {function}: {e:?}");
        }
    }

    /// The release of the button ends the drag the game holds: the movie that started it runs
    /// `Behaviour.DragAndDropable.StopExternalDrag(false)` (the exe's `StopDraggingMessage` handler, 0x60f5e0, calls
    /// that function by name), which looks for a drop target under the mouse and answers with `AcceptExternalDrop`
    /// there, and with the callback the drag named (`OnValidDropExternal` or `OnInvalidDropExternal`, sent as
    /// `GUI.InvokeCallback` and answered by [`GuiManager::apply_requests`]). With `stop` false the drag ends without
    /// that call: a target of another manager took the drop (see [`GuiManager::drop_external`]).
    pub fn end_drag(&mut self, stop: bool) {
        let Some(from) = self.dragging.take() else {
            return;
        };
        let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name == from) else {
            return;
        };
        screen
            .backend
            .borrow_mut()
            .set_value("GUI.Dragging", HostValue::Number(0.0));
        if !stop {
            return;
        }
        if let Err(e) = screen.player.vm().call_global(
            "Behaviour.DragAndDropable.StopExternalDrag",
            &[Value::Boolean(false)],
        ) {
            eprintln!("error: {from}: StopExternalDrag: {e:?}");
        }
    }

    /// Escape ends the drag the game holds without a drop: the movie that started it runs
    /// `Behaviour.DragAndDropable.StopExternalDrag(true)` (`a_bDragAborted`, which skips the drop targets and both drop
    /// callbacks). GUESSED that the original's Escape does this: the movie's own abort is an attribute change
    /// (`GUI.DragData.DragAbortAttribute`, observed by `s_nInternalAbortObserverID`) and the key that changes it is
    /// unread. Returns whether a drag was held.
    pub fn abort_drag(&mut self) -> bool {
        let Some(from) = self.dragging.take() else {
            return false;
        };
        if let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name == from) {
            screen
                .backend
                .borrow_mut()
                .set_value("GUI.Dragging", HostValue::Number(0.0));
            if let Err(e) = screen.player.vm().call_global(
                "Behaviour.DragAndDropable.StopExternalDrag",
                &[Value::Boolean(true)],
            ) {
                eprintln!("error: {from}: StopExternalDrag(abort): {e:?}");
            }
        }
        true
    }

    /// Open the popup layer over the screens and show the dialog box that `from` asked for. The
    /// attributes of the dialog (`GUIPopupLayer.*`) are the screen's; the popup layer reads them
    /// from its own, so they are copied over.
    fn show_dialog(&mut self, from: &str) {
        if !self.open_popup_layer() {
            return;
        }
        self.copy_popup_values(from, POPUP_LAYER);
        self.call_popup_layer("PopupLayer.ShowDialogBoxFromGame");
    }

    /// The item whose stack the waiting split dialog is for (the screen sets `GUIPopupLayer.ItemStack` to its id). The
    /// dialog opens at the next `apply_requests`; the host feeds the item's fields (`GUIPopupLayer.ItemStack.Icon`,
    /// `.Cost`, `.StoreFlag`) to the screens before that, because the dialog reads them only as it starts.
    pub fn pending_split(&self) -> Option<u32> {
        self.split_wait.iter().find_map(|from| {
            match self.value_of(from, "GUIPopupLayer.ItemStack") {
                HostValue::Number(id) if id > 0.0 => Some(id as u32),
                _ => None,
            }
        })
    }

    /// Show the item split dialog that `from` asked for (`PopupLayer.ShowItemSplitDialogFromGame` lays out its slider
    /// from the `GUIPopupLayer.*` attributes). Its buttons answer as a dialog box's do.
    fn show_split_dialog(&mut self, from: &str) {
        if !self.open_popup_layer() {
            return;
        }
        self.copy_popup_values(from, POPUP_LAYER);
        // The sale value it shows is the stack's cost with the store's mark-down, and what the party holds
        self.copy_values(from, POPUP_LAYER, &["Store.Mark", "Party.Money."]);
        self.call_popup_layer("PopupLayer.ShowItemSplitDialogFromGame");
    }

    /// Show a dialog box whose `GUIPopupLayer.*` attributes are `values`, for a dialog that no screen
    /// asked for (a script's `ShowPopup`). Its buttons answer through `Requests::popup_answer`.
    pub fn show_dialog_box(&mut self, values: Vec<(String, HostValue)>) {
        if !self.open_popup_layer() {
            return;
        }
        for (name, value) in values {
            self.set_value_of(POPUP_LAYER, &name, value);
        }
        self.call_popup_layer("PopupLayer.ShowDialogBoxFromGame");
    }

    /// Push the popup layer if it is not on display. Returns false when it cannot be pushed.
    fn open_popup_layer(&mut self) -> bool {
        if self.has_screen(POPUP_LAYER) {
            return true;
        }
        // The tutorials are off: the layer shows its tutorial text unless it is told so
        self.defaults
            .insert("Tutorials.Enabled".to_string(), HostValue::Number(0.0));
        if let Err(e) = self.push(POPUP_LAYER) {
            eprintln!("error: {e:#}");
            return false;
        }
        // The root frame sets the scene class and the stage size the layer lays out with, so
        // the scene starts again after it has run (as `restart_top_scene`)
        for _ in 0..3 {
            self.update(17);
        }
        self.restart_top_scene();
        true
    }

    /// Run one of the layer's `*FromGame` functions (`ShowDialogBoxFromGame`), which lays out the box the
    /// `GUIPopupLayer.*` attributes give.
    fn call_popup_layer(&mut self, function: &str) {
        if let Some(popup) = self
            .screens
            .iter_mut()
            .rev()
            .find(|s| s.name == POPUP_LAYER)
        {
            // The layout of the box reads the stage size from the root and `_global`, which
            // `StartSceneFromFlash` sets and the game-run scene start (which this is) does not
            let (width, height) = popup.player.stage_size();
            let vm = popup.player.vm();
            let _ = vm.set_global("OriginalStageWidth", Value::Number(f64::from(width)));
            let _ = vm.set_global("OriginalStageHeight", Value::Number(f64::from(height)));
            let _ = vm.set_variable("OriginalStageWidth", Value::Number(f64::from(width)));
            let _ = vm.set_variable("OriginalStageHeight", Value::Number(f64::from(height)));
            if let Err(e) = popup.player.vm().call_global(function, &[]) {
                eprintln!("error: {POPUP_LAYER} {function}: {e:?}");
            }
        }
    }

    /// Copy the dialog attributes (`GUIPopupLayer.*`) from the screen `from` to the screen `to`.
    fn copy_popup_values(&mut self, from: &str, to: &str) {
        self.copy_values(from, to, &["GUIPopupLayer."]);
    }

    /// Copy the attributes of the screen `from` whose names start with one of `prefixes` to the screen `to`.
    fn copy_values(&mut self, from: &str, to: &str, prefixes: &[&str]) {
        let values: Vec<(String, HostValue)> =
            match self.screens.iter().rev().find(|s| s.name == from) {
                Some(screen) => prefixes
                    .iter()
                    .flat_map(|prefix| screen.backend.borrow().values_with_prefix(prefix))
                    .collect(),
                None => return,
            };
        if let Some(screen) = self.screens.iter().rev().find(|s| s.name == to) {
            let mut backend = screen.backend.borrow_mut();
            for (name, value) in values {
                backend.set_value(&name, value);
            }
        }
    }

    /// A dialog box button was pressed: close the popup layer, give the screen the dialog's
    /// attributes back (the picker's result) and call the function the button names. `movie` is
    /// the name the button gives (the screen's `Filename`).
    fn dialog_callback(&mut self, movie: &str, function: &str) {
        let target = movie.rsplit(['/', '\\']).next().unwrap_or(movie);
        let target = target
            .strip_suffix(".gfx")
            .unwrap_or(target)
            .to_ascii_lowercase();
        let Some(name) = self
            .screens
            .iter()
            .rev()
            .find(|s| s.name != POPUP_LAYER && s.name.to_ascii_lowercase() == target)
            .map(|s| s.name.clone())
        else {
            eprintln!("warning: dialog callback {function} for {movie}: no such screen");
            return;
        };
        self.copy_popup_values(POPUP_LAYER, &name);
        // The popup layer closes its box itself, and itself with it (its `PopContext "GUIPopup"`)
        let function = function.trim().trim_start_matches("_root.");
        if let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name == name) {
            // A button without a callback (the Close of a message) names a null one: nothing to call
            match screen.player.vm().call_global(function, &[]) {
                Ok(_) | Err(flash::avm::Error::NotFound(_)) => {}
                Err(e) => eprintln!("error: {name}: {function}: {e:?}"),
            }
        }
    }

    /// The VM of the screen named `screen` on display, for the host code that pushes data into a
    /// movie directly (the minimap's creature batch).
    pub fn vm_of(&mut self, screen: &str) -> Option<&mut flash::avm::Vm> {
        self.screens
            .iter_mut()
            .rev()
            .find(|s| s.name.eq_ignore_ascii_case(screen))
            .map(|s| s.player.vm())
    }

    /// Call `function` (a global of the top screen's movie, such as `Conversation.ContinueButtonAction`)
    /// with string arguments. An error is printed, as the screen's own script error would be.
    pub fn call_top(&mut self, function: &str, args: &[&str]) {
        let Some(top) = self.screens.last_mut() else {
            return;
        };
        let args: Vec<Value> = args.iter().map(|a| Value::String((*a).into())).collect();
        if let Err(e) = top.player.vm().call_global(function, &args) {
            eprintln!("error: {}: {function}: {e:?}", top.name);
        }
    }

    /// Call `function` (a global of the screen's movie, such as `StartMenu.ShowContents`) on the
    /// screen named `screen`, if that screen is on display.
    pub fn invoke(&mut self, screen: &str, function: &str) {
        let Some(movie) = self
            .screens
            .iter_mut()
            .rev()
            .find(|s| s.name.eq_ignore_ascii_case(screen))
        else {
            return;
        };
        if let Err(e) = movie.player.vm().call_global(function, &[]) {
            eprintln!("error: {screen} {function}: {e:?}");
        }
    }

    /// The abilities book's description box: `UpdateAbilityDescription` loads the ability's icon into `Icon_mc` and
    /// shows only `IconBack_mc`, while `ClearAbilityDescription` hid `Icon_mc` and nothing shows it again, so the
    /// movie leaves the box empty. GUESSED: the original draws the icon (it loads it for nothing otherwise), so
    /// the icon is shown whenever the box's back is (pass 738).
    pub fn show_ability_description_icon(&mut self) {
        let Some(screen) = self
            .screens
            .iter_mut()
            .rev()
            .find(|s| s.name.eq_ignore_ascii_case("abilities"))
        else {
            return;
        };
        let vm = screen.player.vm();
        let (Ok(Value::Object(back)), Ok(Value::Object(icon))) = (
            vm.get_variable("ability_description_mc.IconBack_mc"),
            vm.get_variable("ability_description_mc.Icon_mc"),
        ) else {
            return;
        };
        if matches!(vm.get_member(back, "_visible"), Ok(Value::Boolean(true))) {
            let _ = vm.set_member(icon, "_visible", Value::Boolean(true));
        }
    }

    /// Every script error of the screens, and every message they sent, for the headless preview.
    pub fn errors(&self) -> Vec<String> {
        self.screens
            .iter()
            .flat_map(|s| s.player.errors().to_vec())
            .collect()
    }

    /// Tell the top screen again that the game runs it (`GUISystem.StartSceneFromGame`). A screen
    /// whose root frame sets its scene class (`GUISystem.InitMovie`) can only start after its first
    /// frame, so the scene is started again once that frame has run.
    pub fn restart_top_scene(&mut self) {
        if let Some(top) = self.screens.last_mut() {
            start_scene(&mut top.player);
        }
    }

    /// Deliver the token values the top screen's movie observes. Its `AddTokenObserverWithID` stores
    /// each callback in `TokenManager.cm_mapCallbacks` and pushes `[id, token, delay]` triples into
    /// `TokenManager.AddTokenObserverBatchData`; the game reads those and calls each callback when
    /// the token's value changes. The backend's own observers (`AddTokenObserver`) are delivered by
    /// the movie's frame calls and are not used by these movies.
    pub fn deliver_tokens(&mut self) {
        // Each screen has its own observers and its own read position in the movie's batch arrays
        for screen in self.screens.iter_mut().chain(self.leaving_book.as_mut()) {
            let adds = batch_entries(
                &mut screen.player,
                "TokenManager.AddTokenObserverBatchData",
                screen.watches.adds_read() * 3,
            );
            let removes = batch_entries(
                &mut screen.player,
                "TokenManager.RemoveTokenObserverBatchData",
                screen.watches.removes_read(),
            );
            // Only whole registrations are read: one the movie is still writing waits for the next frame
            let adds: Vec<(u32, String)> = adds
                .as_chunks::<3>()
                .0
                .iter()
                .map(|entry| {
                    let id = match entry[0] {
                        Value::Number(n) => n as u32,
                        _ => 0,
                    };
                    let token = match &entry[1] {
                        Value::String(s) => s.to_string(),
                        _ => String::new(),
                    };
                    (id, token)
                })
                .collect();
            let removes: Vec<u32> = removes
                .iter()
                .map(|entry| match entry {
                    Value::Number(n) => *n as u32,
                    _ => 0,
                })
                .collect();
            if trace_enabled() && (!adds.is_empty() || !removes.is_empty()) {
                eprintln!(
                    "gui tokens on {}: {} registered, {} removed",
                    screen.name,
                    adds.len(),
                    removes.len()
                );
            }
            screen.watches.apply(&adds, &removes);
            // The values are read before any callback runs (a callback may set values of its own)
            let calls = {
                let backend = screen.backend.borrow();
                screen.watches.pending(|token| backend.notify_value(token))
            };
            for (id, value) in calls {
                let arg = match value {
                    HostValue::Number(n) => Value::Number(n),
                    HostValue::String(s) => Value::String(s),
                    HostValue::Boolean(b) => Value::Boolean(b),
                    _ => Value::Undefined,
                };
                let result = screen.player.vm().call_global(
                    &format!("TokenManager.cm_mapCallbacks.{id}"),
                    std::slice::from_ref(&arg),
                );
                if trace_enabled() {
                    eprintln!(
                        "gui token call on {}: observer {id} with {arg:?}: {result:?}",
                        screen.name
                    );
                }
                match result {
                    Err(flash::avm::Error::NotFound(_)) | Ok(_) => {}
                    Err(e) => eprintln!("error: token {id}: {e:?}"),
                }
            }
        }
    }

    /// Set an attribute on every screen on display, for the game to tell the screens its state
    /// (the conversation's lines and responses, for example).
    pub fn set_value(&mut self, name: &str, value: HostValue) {
        for screen in &self.screens {
            screen.backend.borrow_mut().set_value(name, value.clone());
        }
    }

    /// Unset an attribute on every screen on display (see [`GuiBackend::remove_value`]).
    pub fn remove_value(&mut self, name: &str) {
        for screen in &self.screens {
            screen.backend.borrow_mut().remove_value(name);
        }
    }

    /// Unset matching attributes already present on each displayed screen.
    pub(crate) fn remove_values_matching(&mut self, matches: impl Fn(&str) -> bool) {
        for screen in &self.screens {
            screen.backend.borrow_mut().remove_values_matching(&matches);
        }
    }

    /// Set an attribute that every screen opened from now on starts with. A screen reads some
    /// attributes while it starts, before the game could set them on it.
    pub fn set_default(&mut self, name: &str, value: HostValue) {
        self.defaults.insert(name.to_string(), value);
    }

    /// Forget a default set by [`GuiManager::set_default`]: the screens opened from now on do not start with it.
    pub fn remove_default(&mut self, name: &str) {
        self.defaults.remove(name);
    }

    /// The text of a talk table string.
    pub fn talk_text(&self, id: u32) -> Option<String> {
        self.talk.text(id).filter(|t| !t.is_empty())
    }

    /// The area the game is in: the save screen's name prompt starts with its name (`Area.Name`). Set by the
    /// play view with the area it loads.
    pub fn set_area_name(&mut self, name: &str) {
        self.area_name = name.to_string();
    }

    /// The save list's New Save row text (the talk table's "New Save").
    fn new_save_text(&self) -> String {
        self.talk_text(dragonage::screens_backend::saveload::NEW_SAVE_TALK)
            .unwrap_or_else(|| "New Save".to_string())
    }

    /// The messages the screen `movie` sent since the last call, and those a screen of that name
    /// sent while it closed. The first of those on display is read.
    pub fn take_messages(&mut self, movie: &str) -> Vec<Message> {
        let mut out = Vec::new();
        let mut kept = Vec::new();
        for (name, message) in std::mem::take(&mut self.closed) {
            if name == movie {
                out.push(message);
            } else {
                kept.push((name, message));
            }
        }
        self.closed = kept;
        if self.closed.iter().all(|(n, _)| n != movie) && out.is_empty() {
            self.closed_backends.remove(movie);
        }
        if let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name == movie) {
            let backend = screen.backend.borrow();
            out.extend(backend.messages_from(screen.seen).iter().cloned());
            screen.seen = backend.message_count();
        }
        out
    }

    /// Publish a dialogue page to the movie. Clear trailing tokens when the new page is shorter.
    pub(crate) fn set_conversation_responses(
        &mut self,
        responses: &[(String, i32)],
        previous: usize,
        serial: u32,
        ready: bool,
    ) {
        for (i, (text, icon)) in responses.iter().enumerate() {
            let value = HostValue::String(text.as_str().into());
            self.set_value(&format!("Conversation.Responses.{i}"), value.clone());
            self.set_value(&format!("Conversation.Responses.{i}.Text"), value);
            self.set_value(
                &format!("Conversation.Responses.{i}.Icon"),
                HostValue::Number(f64::from(*icon)),
            );
        }
        // The list counts its members from index 0 up, so the responses of the line before, past
        // this line's, are unset.
        for i in responses.len()..previous {
            self.remove_value(&format!("Conversation.Responses.{i}"));
            self.remove_value(&format!("Conversation.Responses.{i}.Text"));
            self.remove_value(&format!("Conversation.Responses.{i}.Icon"));
        }
        self.set_value(
            "Conversation.Responses",
            HostValue::Number(f64::from(serial)),
        );
        self.set_value("Conversation.ResponsesReady", HostValue::Boolean(ready));
    }

    /// Use the conversation movie's visible refresh frame when a spoken line completes.
    /// Its intro has clickable buttons while the authored fade still makes them transparent.
    pub(crate) fn reveal_finished_conversation_responses(&mut self) {
        const FLAG: &str = "m_bShowResponsesImmediately";
        let conversation = self.vm_of("conversation").and_then(|vm| {
            let Value::Object(conversation) = vm.get_variable("Conversation").ok()? else {
                return None;
            };
            let previous = vm.get_member(conversation, FLAG).ok()?;
            vm.set_member(conversation, FLAG, Value::Boolean(true)).ok()?;
            Some((conversation, previous))
        });
        self.deliver_tokens();
        if let Some((conversation, previous)) = conversation {
            if let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name == "conversation") {
                // Refresh enters the first frame of the authored sequence. Its next frame fills
                // the buttons. Run it before drawing or accepting input on the new page.
                screen.player.advance_frame();
                let _ = screen.player.vm().set_member(conversation, FLAG, previous);
            }
        }
    }

    /// The value of an attribute of the screen `movie`, Null if it is not on display or not set.
    pub fn value_of(&self, movie: &str, name: &str) -> HostValue {
        self.screens
            .iter()
            .rev()
            .find(|s| s.name == movie)
            .map(|s| &s.backend)
            .or_else(|| self.closed_backends.get(movie))
            .map_or(HostValue::Null, |b| b.borrow().value(name))
    }

    /// The value of an attribute the screens on display have set: the top screen's if it has it, else the next one's.
    /// Null when none has it.
    pub fn top_value(&self, name: &str) -> HostValue {
        self.screens
            .iter()
            .rev()
            .map(|s| s.backend.borrow().value(name))
            .find(|value| !matches!(value, HostValue::Null))
            .unwrap_or(HostValue::Null)
    }

    /// Set an attribute on the screen `movie` only.
    /// The key the Controls tab waits for (`Requests::remap`): the next window key press is the row's new input, and
    /// Escape cancels. The new input is staged (`options_file`), so OK keeps it. Returns true when the press is the
    /// rebinding's, so the screen does not take it. A key the table does not list is not bound: the row keeps waiting.
    pub fn take_remap(&mut self, code: KeyCode) -> bool {
        let Some((label, secondary)) = self.requests.borrow().remap.clone() else {
            return false;
        };
        let side = if secondary { "Secondary" } else { "Primary" };
        let row = format!("InputMappings.Mappings.{label}");
        let Some(screen) = self.screens.iter().rev().find(|s| s.name == "optionsmenu") else {
            self.requests.borrow_mut().remap = None;
            return false;
        };
        let mut backend = screen.backend.borrow_mut();
        if code == KeyCode::Escape {
            backend.set_value(&format!("{row}.Remapping{side}"), HostValue::Number(0.0));
            backend.set_value("InputMappings.RemappingError", HostValue::String("".into()));
            self.requests.borrow_mut().remap = None;
            return true;
        }
        let Some(scan) = crate::keymap::scan_code(code) else {
            return true;
        };
        let name = format!("{row}.{side}MappedKey");
        let value = scan.to_string();
        // A key another input holds is refused, with the movie's message line (`InputMappings.RemappingError`), and the
        // row keeps its key
        if let Some(input) = gui_options::parse_key_input(&value) {
            if let Some(refusal) = gui_options::key_conflict(&backend, &label, secondary, input) {
                backend.set_value(
                    "InputMappings.RemappingError",
                    HostValue::String(refusal.into()),
                );
                backend.set_value(&format!("{row}.Remapping{side}"), HostValue::Number(0.0));
                self.requests.borrow_mut().remap = None;
                return true;
            }
        }
        backend.set_value("InputMappings.RemappingError", HostValue::String("".into()));
        crate::options_file::stage(&name, &value);
        gui_options::set_key_option(&mut backend, &name, &value);
        backend.set_value(&format!("{row}.Remapping{side}"), HostValue::Number(0.0));
        self.requests.borrow_mut().remap = None;
        true
    }

    pub fn set_value_of(&mut self, movie: &str, name: &str, value: HostValue) {
        if let Some(screen) = self.screens.iter().rev().find(|s| s.name == movie) {
            screen.backend.borrow_mut().set_value(name, value);
        }
    }

    /// A movie can request a fresh result for a list it already observes. Its row callbacks
    /// then run again even when the saved row fields happen to have the same values.
    pub fn refresh_observers(&mut self, movie: &str, prefix: &str) {
        if let Some(screen) = self
            .screens
            .iter_mut()
            .rev()
            .find(|screen| screen.name == movie)
        {
            for watch in screen.watches.watches.values_mut() {
                if watch.token.starts_with(prefix) {
                    watch.delivered = None;
                }
            }
        }
    }

    /// Unset an attribute of the screen `movie`.
    pub fn remove_value_of(&mut self, movie: &str, name: &str) {
        if let Some(screen) = self.screens.iter().rev().find(|s| s.name == movie) {
            screen.backend.borrow_mut().remove_value(name);
        }
    }

    /// Whether the screen `movie` is on display.
    pub fn has_screen(&self, movie: &str) -> bool {
        self.screens.iter().any(|s| s.name == movie)
    }

    /// The size, in pixels, of the clip of screen `movie` that is placed from character `character` (its stage
    /// bounds): the window a picture the engine draws goes in. None if the screen or the clip is not there.
    pub fn clip_size(&self, movie: &str, character: u16) -> Option<(u32, u32)> {
        let screen = self
            .screens
            .iter()
            .rev()
            .find(|s| s.name.eq_ignore_ascii_case(movie))?;
        let clip = *screen.player.find_by_character(character).first()?;
        let [x0, y0, x1, y1] = screen.player.stage_bounds(clip)?;
        Some((
            (x1 - x0).round().max(1.0) as u32,
            (y1 - y0).round().max(1.0) as u32,
        ))
    }

    /// Make the clip of screen `movie` placed from character `character` show the image `name` in its place, `size`
    /// pixels (what the movie's own `loadMovie` of an image does). False if the screen or the clip is not there.
    pub fn show_image_in_clip(
        &mut self,
        movie: &str,
        character: u16,
        name: &str,
        size: (u32, u32),
    ) -> bool {
        let Some(screen) = self
            .screens
            .iter_mut()
            .rev()
            .find(|s| s.name.eq_ignore_ascii_case(movie))
        else {
            return false;
        };
        let Some(&clip) = screen.player.find_by_character(character).first() else {
            return false;
        };
        screen
            .player
            .set_clip_image(clip, name, f64::from(size.0), f64::from(size.1));
        true
    }

    /// Apply the original PC viewport to the scenes already on display. DAOrigins.exe 0x5111b0
    /// scales down below 1024 × 768 and keeps one device pixel per stage pixel above it.
    /// 0x511d20 then invokes the authored layout pass on each scene.
    pub fn set_viewport(&mut self, size: (u32, u32)) {
        self.set_viewport_scale(size, 1.0);
    }

    /// Lay out the HUD in logical pixels, scaling it up on high-resolution displays as well.
    /// Drawing and input continue to use the same device-pixel fit.
    pub fn set_viewport_scale(&mut self, size: (u32, u32), display_scale: f64) {
        let width = size.0.max(1) as f64;
        let height = size.1.max(1) as f64;
        let desired = display_scale.max(1.0).max(height / 1080.0)
            * crate::options_file::value("GameOptions.InterfaceScale")
                .unwrap_or(1.)
                .clamp(0.65, 2.);
        let dialogue = crate::options_file::value("GameOptions.SubtitleScale")
            .unwrap_or(1.)
            .clamp(0.75, 2.);
        for screen in self.screens.iter_mut().chain(self.leaving_book.as_mut()) {
            let desired = if matches!(screen.name.as_str(), "conversation" | "cutscene") { desired * dialogue } else { desired };
        let scale = (width / 1024.0).min(height / 768.0).min(desired);
        let visible = (
            (width / scale).round() as u32,
            (height / scale).round() as u32,
        );
            if screen.player.visible_stage_size() != visible {
                let vm = screen.player.vm();
                vm.set_stage_size(visible.0, visible.1);
                let _ = vm.call_global("MovieUtils.UpdateAllLayouts", &[]);
            }
        }
    }

    /// Extend the conversation movie's background strips to the viewport without changing
    /// the movie's text scale. The installed movie authors 1024-wide opaque strips; the
    /// native PC view draws translucent strips across the entire display.
    pub fn fit_conversation_backdrops(&mut self, size: (u32, u32)) {
        let Some(screen) = self
            .screens
            .iter_mut()
            .rev()
            .find(|s| s.name.eq_ignore_ascii_case("conversation"))
        else {
            return;
        };
        let fit = Fit::for_player(&screen.player, size);
        let scale = f64::from(fit.scale).max(1e-9);
        let x = -f64::from(fit.offset.0) / scale;
        let width = f64::from(size.0) / scale;
        for name in ["LetterboxTop_mc", "LetterboxBottom_mc"] {
            for clip in screen.player.find_by_name(name) {
                use flash::avm::{ClipProperty, HostValue};
                screen
                    .player
                    .set_clip_property(clip, ClipProperty::X, HostValue::Number(x));
                screen.player.set_clip_property(
                    clip,
                    ClipProperty::Width,
                    HostValue::Number(width),
                );
                screen
                    .player
                    .set_clip_property(clip, ClipProperty::Alpha, HostValue::Number(crate::options_file::value("GameOptions.SubtitleBackground").unwrap_or(if crate::options_file::flag("GameOptions.HighContrast",false){90.}else{55.}).clamp(0.,100.)));
            }
        }
    }

    /// The cutscene movie sizes its bars when it starts, before the viewport is known. Extend
    /// their horizontal bounds to the viewport without scaling the subtitle text.
    pub fn fit_cutscene_bars(&mut self, size: (u32, u32)) {
        let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name.eq_ignore_ascii_case("cutscene")) else {
            return;
        };
        let fit = Fit::for_player(&screen.player, size);
        let scale = f64::from(fit.scale).max(1e-9);
        let x = -f64::from(fit.offset.0) / scale;
        let width = f64::from(size.0) / scale;
        // Cutscene.StartScene uses the cinematic aspect of 16:9. Fit the
        // vertical bounds on resize too, since the movie starts before layout.
        let viewport_height = f64::from(size.1) / scale;
        let bar_height = (viewport_height - width * 9.0 / 16.0).max(0.0) / 2.0;
        let top = -f64::from(fit.offset.1) / scale;
        for (name, y) in [
            ("LetterboxTop_mc", top),
            ("LetterboxBottom_mc", top + viewport_height - bar_height),
        ] {
            for clip in screen.player.find_by_name(name) {
                use flash::avm::ClipProperty;
                for (property, value) in [
                    (ClipProperty::X, x),
                    (ClipProperty::Width, width),
                    (ClipProperty::Y, y),
                    (ClipProperty::Height, bar_height),
                ] {
                    screen.player.set_clip_property(clip, property, HostValue::Number(value));
                }
            }
        }
    }

    /// The transform also used to draw and hit test the movie.
    pub fn fit_of(&self, movie: &str, size: (u32, u32)) -> Option<Fit> {
        let screen = self.screens.iter().rev().find(|s| s.name == movie)?;
        Some(Fit::for_player(&screen.player, size))
    }

    /// The stage size of the screen `movie`, if it is on display.
    pub fn stage_of(&self, movie: &str) -> Option<(u32, u32)> {
        self.screens
            .iter()
            .rev()
            .find(|s| s.name == movie)
            .map(|s| s.player.stage_size())
    }

    /// Call the method `method` of the object `object` (a global such as `FloatyLayer`) of the screen
    /// `movie`, with the object as `this`. An error if the screen is not on display or the call fails.
    pub fn call_object(
        &mut self,
        movie: &str,
        object: &str,
        method: &str,
        args: &[Value],
    ) -> Result<Value> {
        let screen = self
            .screens
            .iter_mut()
            .rev()
            .find(|s| s.name == movie)
            .ok_or_else(|| anyhow!("{movie} is not on display"))?;
        let vm = screen.player.vm();
        let found = vm
            .get_variable(object)
            .map_err(|e| anyhow!("{object}: {e}"))?;
        if found.as_object().is_none() {
            return Err(anyhow!("{movie}: {object} is not an object"));
        }
        vm.call_path(object, method, args)
            .map_err(|e| anyhow!("{movie}: {object}.{method}: {e}"))
    }

    /// Every message the screens on display sent since the last call, bottom first.
    /// The messages of the screens that closed since the last call, in the order they were sent. A screen closes
    /// itself in the frame it sends its last message (the bag's Take All), so these are the messages that the open
    /// screens' list does not have. The play view reads them with the others.
    pub fn take_closed_messages(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.closed)
            .into_iter()
            .map(|(_, message)| message)
            .collect()
    }

    pub fn take_new_messages(&mut self) -> Vec<Message> {
        let mut out = Vec::new();
        for screen in &mut self.screens {
            let backend = screen.backend.borrow();
            out.extend(backend.messages_from(screen.seen).iter().cloned());
            screen.seen = backend.message_count();
        }
        out
    }

    pub fn messages(&self) -> Vec<Message> {
        self.screens
            .iter()
            .flat_map(|s| s.backend.borrow().messages().to_vec())
            .collect()
    }

    /// How many screens are on display, the base included.
    pub fn depth(&self) -> usize {
        self.screens.len()
    }

    /// Each screen on display, bottom first, with its name and how many draw items it has.
    pub fn draw_items(&self) -> Vec<(String, usize)> {
        self.screens
            .iter()
            .map(|s| (s.name.clone(), s.player.draw_list().len()))
            .collect()
    }

    /// The objects of the top screen under the instance `under` (see `Player::dump_clips`).
    pub fn dump_top(&self, under: &str) -> Vec<String> {
        self.screens
            .last()
            .map(|s| s.player.dump_clips(under))
            .unwrap_or_default()
    }

    /// The objects of the screen `movie` under the instance `under`, for the development log.
    pub fn dump_screen(&self, movie: &str, under: &str) -> Vec<String> {
        self.screens
            .iter()
            .rev()
            .find(|s| s.name == movie)
            .map(|s| s.player.dump_clips(under))
            .unwrap_or_default()
    }

    /// The value of the variable `path` of the movie of screen `movie`, for the development log.
    pub fn eval_screen(&mut self, movie: &str, path: &str) -> String {
        match self.screens.iter_mut().rev().find(|s| s.name == movie) {
            Some(screen) => format!("{:?}", screen.player.vm().get_variable(path)),
            None => "no screen".to_string(),
        }
    }

    /// The value of the variable `path` of the top screen's movie, for the development log.
    pub fn eval_top(&mut self, path: &str) -> String {
        match self.screens.last_mut() {
            Some(top) => format!("{:?}", top.player.vm().get_variable(path)),
            None => "no screen".to_string(),
        }
    }

    /// The text of every text field the top screen draws, for the development log.
    pub fn top_texts(&self) -> Vec<String> {
        let Some(top) = self.screens.last() else {
            return Vec::new();
        };
        top.player
            .draw_list()
            .iter()
            .filter_map(|item| match &item.content {
                flash::movie::Content::Text(t) if !t.text.is_empty() => Some(t.text.clone()),
                _ => None,
            })
            .collect()
    }

    /// Whether a page of the book is open or the book is closing: the 3D view behind is blurred and desaturated
    /// (`da_blurdesaturate`, "when the in game GUI panel is brought up (inventory, character, journal, etc)").
    pub fn book_open(&self) -> bool {
        self.has_screen(BOOK_BACK)
    }

    /// Whether the book plays its outro behind no page (see [`GuiManager::hide_top`]).
    pub fn book_leaving(&self) -> bool {
        self.leaving_book.is_some()
    }

    /// The cursor the top screen asked for last (`SetCursor`), if a screen is open above the base and has asked.
    pub fn top_cursor(&self) -> Option<String> {
        let top = self.screens.last().filter(|_| self.has_open())?;
        let backend = top.backend.borrow();
        Some(backend.cursor().to_string()).filter(|c| !c.is_empty())
    }

    /// Whether any screen is open above the base.
    pub fn has_open(&self) -> bool {
        self.screens.len() > self.floor
    }

    /// The movie name of the top screen, if one is open above the base.
    pub fn top_name(&self) -> Option<&str> {
        if self.has_open() {
            self.screens.last().map(|s| s.name.as_str())
        } else {
            None
        }
    }

    /// HARNESS ONLY (`play gui send`): send a message to the engine as a screen's movie would, through its backend: the
    /// screen `movie` (the top one when `None`). The message reaches the same handlers a movie's send does (they poll
    /// the backend's log). Returns the name of the screen it went to.
    pub fn send_to(&mut self, movie: Option<&str>, name: &str, args: &[String]) -> Option<String> {
        let screen = match movie {
            Some(movie) => self.screens.iter().rev().find(|s| s.name == movie)?,
            None => self.screens.last()?,
        };
        screen.backend.borrow_mut().send_message(name, args);
        Some(screen.name.clone())
    }

    /// The top screen, which takes the input.
    pub fn top(&mut self) -> Option<&mut Player> {
        self.screens.last_mut().map(|s| &mut s.player)
    }

    /// The stage size of the top screen.
    pub fn top_stage(&self) -> Option<(u32, u32)> {
        self.screens.last().map(|s| s.player.stage_size())
    }

    /// A pointer event for the screen `movie` alone (the navbar drawn over a book screen): as [`GuiManager::pointer`]
    /// for that one screen. Returns whether one of its buttons is under the pointer; a screen not on display takes none.
    pub fn pointer_on(
        &mut self,
        movie: &str,
        at: (f64, f64),
        size: (u32, u32),
        press: Option<bool>,
    ) -> bool {
        let Some(screen) = self.screens.iter_mut().rev().find(|s| s.name == movie) else {
            return false;
        };
        let (x, y) = Fit::for_player(&screen.player, size).to_stage(at.0, at.1);
        let here = screen.player.is_over_button(x, y);
        match press {
            Some(true) if here => screen.player.mouse_down(x, y),
            Some(false) => screen.player.mouse_up(x, y),
            None => screen.player.mouse_move(x, y),
            _ => {}
        }
        here
    }

    /// Draw the screen `movie` alone, over what is on the target.
    pub fn draw_movie(
        &self,
        movie: &str,
        gui: &mut GuiRenderer,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        size: (u32, u32),
        images: &mut dyn ImageSource,
    ) {
        if let Some(screen) = self.screens.iter().rev().find(|s| s.name == movie) {
            gui.draw(gpu, target, size, &screen.player, images, None);
        }
    }

    /// The HUD uses separate movies for controls that are all active at the same time.
    pub fn share_pointer_between_movies(&mut self) {
        self.pointer_passthrough = true;
    }

    fn pointer_movies(&mut self) -> impl Iterator<Item = &mut Movie2d> {
        let count = if self.pointer_passthrough { self.screens.len() } else { 1 };
        self.screens.iter_mut().rev().take(count)
    }

    /// An attribute of the foreground movie, even if lower movies also set it.
    pub fn foreground_value(&self, name: &str) -> HostValue {
        self.screens.last().map_or(HostValue::Null, |screen| screen.backend.borrow().value(name))
    }

    /// Route a pointer event at window pixel `at` to the input movies, front to back.
    /// A press is Some(true), a release Some(false), and movement None. Returns whether an
    /// eligible movie has a button under the pointer.
    pub fn pointer(&mut self, at: (f64, f64), size: (u32, u32), press: Option<bool>) -> bool {
        let mut over = false;
        for screen in self.pointer_movies() {
            let (x, y) = Fit::for_player(&screen.player, size).to_stage(at.0, at.1);
            let here = screen.player.is_over_button(x, y);
            if trace_enabled() && press.is_some() {
                let target = screen.player.hit_path(x, y).unwrap_or_default();
                eprintln!(
                    "gui pointer {press:?} on {}: stage ({x:.1}, {y:.1}), over a button {here} ({target})",
                    screen.name
                );
            }
            match press {
                Some(true) if here && !over => screen.player.mouse_down(x, y),
                Some(false) => screen.player.mouse_up(x, y),
                None => screen.player.mouse_move(x, y),
                _ => {}
            }
            over |= here;
        }
        if press == Some(false) {
            self.end_drag(true);
        }
        over
    }

    /// The mouse wheel at window pixel `at` of a window of `size`, `notches` (positive is up): the top screen gets it at
    /// that point, as Flash's `onMouseWheel` does, and the list under the pointer scrolls (the movie's `Scrollable`
    /// behaviour, which tests the pointer against its clip). Nothing when no screen is open.
    pub fn wheel(&mut self, at: (f64, f64), size: (u32, u32), notches: i32) {
        let Some(screen) = self.screens.last_mut() else {
            return;
        };
        let (x, y) = Fit::for_player(&screen.player, size).to_stage(at.0, at.1);
        screen.player.mouse_wheel(x, y, notches);
    }

    /// The right (2) or middle (3) button pressed or released at window pixel `at`: the top screen with a button under
    /// the pointer gets it (`Player::mouse_down_button`). True when a screen took the press, and for a release when the
    /// press had been taken. The movies' buttons tell the secondary action (a right click) by the button argument.
    pub fn pointer_button(
        &mut self,
        at: (f64, f64),
        size: (u32, u32),
        button: u32,
        pressed: bool,
    ) -> bool {
        for screen in self.pointer_movies() {
            let (x, y) = Fit::for_player(&screen.player, size).to_stage(at.0, at.1);
            if pressed {
                let took = screen.player.mouse_down_button(x, y, button);
                if trace_enabled() {
                    eprintln!(
                        "gui button {button} down on {}: stage ({x:.1}, {y:.1}) took {took}",
                        screen.name
                    );
                }
                if took {
                    return true;
                }
            } else {
                screen.player.mouse_up_button(x, y, button);
            }
        }
        false
    }

    /// Whether a 3D view is drawn behind the screens this frame (the character creation's
    /// paperdoll): the first screen then does not paint over the target.
    pub fn set_underlay(&mut self, on: bool) {
        self.underlay = on;
    }

    pub fn update(&mut self, milliseconds: u32) {
        for screen in self.screens.iter_mut().chain(self.leaving_book.as_mut()) {
            screen.player.update(milliseconds);
        }
        // The outro's last frame says the book is done
        self.leaving_ms = self.leaving_ms.saturating_add(milliseconds);
        if self.leaving_book.as_ref().is_some_and(|book| {
            self.leaving_ms > BOOK_OUTRO_LIMIT_MS
                || book
                    .backend
                    .borrow()
                    .messages()
                    .iter()
                    .any(|m| m.name == "GUIBookback.HideBookBack")
        }) {
            self.leaving_book = None;
        }
        self.write_log();
    }

    /// Draw the screens bottom first. The first screen clears the target to `clear`, if given.
    pub fn draw(
        &self,
        gui: &mut GuiRenderer,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        size: (u32, u32),
        images: &mut dyn ImageSource,
        clear: Option<[f64; 4]>,
    ) {
        // The screens below an opaque one are not drawn
        let first = self
            .screens
            .iter()
            .rposition(|s| OPAQUE.contains(&s.name.as_str()))
            .unwrap_or(0);
        let clear = if self.underlay {
            None
        } else if first > 0 {
            Some([0.0, 0.0, 0.0, 1.0])
        } else {
            clear
        };
        // A book playing its outro has no page above it
        if let Some(book) = &self.leaving_book {
            gui.draw(gpu, target, size, &book.player, images, clear);
        }
        for (i, screen) in self.screens.iter().enumerate().skip(first) {
            let clear = if i == first && self.leaving_book.is_none() {
                clear
            } else {
                None
            };
            gui.draw(gpu, target, size, &screen.player, images, clear);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The responses a conversation screen is given reach its movie: the movie counts them from
    /// the `Conversation.Responses.<i>` values, and the values a line leaves unset are not counted.
    /// A token that is set and then unset reaches its observer, which hides what showed it: the portrait of an
    /// empty party slot (`Party.Members.<n>` unset) is hidden. Without the unset delivery it stayed visible
    /// (with its authored skull).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_unset_token_hides_the_portrait_it_showed() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let requests = Rc::new(RefCell::new(Requests::default()));
        let mut screens = GuiManager::new(Arc::new(rm), &names, requests).unwrap();
        screens.push("portraits").unwrap();
        screens.update(17);
        let shown = |screens: &GuiManager| {
            screens
                .dump_screen("portraits", "Portrait3_mc")
                .iter()
                .any(|line| line.contains("Portrait3_mc clip visible true"))
        };
        screens.set_value("Party.Members.2", HostValue::Number(0.0));
        screens.update(17);
        screens.deliver_tokens();
        assert!(shown(&screens), "a set slot shows its portrait");
        screens.remove_value("Party.Members.2");
        screens.update(17);
        screens.deliver_tokens();
        assert!(!shown(&screens), "an unset slot hides its portrait");
    }

    /// Pass 339: a screen's `_root.Filename` is its resource name without the extension. The item radial branches on
    /// `Filename.toLowerCase()` (`inv_as`, `onRightPressHitArea`: "store" and "inventory"), so with "inventory.gfx" it
    /// took neither branch and showed Inspect and Cancel only: no Destroy, no Gift.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_screen_names_itself_by_its_resource_name_without_the_extension() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let requests = Rc::new(RefCell::new(Requests::default()));
        let mut screens = GuiManager::new(Arc::new(rm), &names, requests).unwrap();
        screens.push("inventory").unwrap();
        screens.update(17);
        let filename = screens.eval_screen("inventory", "Filename");
        assert!(
            filename.contains("\"inventory\"") && !filename.contains(".gfx"),
            "the screen's Filename is its resource name: {filename}"
        );
    }

    /// The examine page shows the item whose token it was opened with, not its placeholders ("Lorem ipsum", "Item
    /// examine text"): the fields are start values, as the game has them when it opens the screen.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_examine_page_shows_the_item_it_was_opened_with() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let requests = Rc::new(RefCell::new(Requests::default()));
        let mut screens = GuiManager::new(Arc::new(rm), &names, requests).unwrap();
        let token = "GUIInventory.PartyBackpackView.3.Item";
        let values = [
            ("GUIItemExamine.CheckRequirements", HostValue::Number(0.0)),
            ("GUIItemExamine.RightSide", HostValue::Number(0.0)),
            ("GUIItemExamine.ItemToken", HostValue::String(token.into())),
            (
                &format!("{token}.Name"),
                HostValue::String("Sword of Tests".into()),
            ),
            (
                &format!("{token}.Description"),
                HostValue::String("A blade forged for the examine page.".into()),
            ),
            (&format!("{token}.BaseItemID"), HostValue::Number(2.0)),
            (
                &format!("{token}.Icon"),
                HostValue::String("iit_sword".into()),
            ),
            (&format!("{token}.StackSize"), HostValue::Number(1.0)),
            (&format!("{token}.Cost"), HostValue::Number(250.0)),
            (&format!("{token}.RuneSlots"), HostValue::Number(0.0)),
        ].map(|(key, value)| (key.to_owned(), value));
        screens.push("inventory").unwrap();
        screens.set_value_of("inventory", "GUI.TooltipText", HostValue::String("inventory tooltip".into()));
        screens.push_with("itemexamine", &values).unwrap();
        assert_eq!(screens.pointer_movies().map(|movie| movie.name.as_str()).collect::<Vec<_>>(), ["itemexamine"]);
        assert_eq!(screens.foreground_value("GUI.TooltipText"), HostValue::Null);
        for _ in 0..6 {
            screens.update(17);
        }
        let texts = screens.top_texts();
        assert!(
            texts.iter().any(|t| t.contains("Sword of Tests")),
            "the name: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("A blade forged")),
            "the description"
        );
        assert!(
            !texts.iter().any(|t| t.contains("Lorem ipsum")),
            "no placeholder text: {texts:?}"
        );
        assert!(screens.hide_top());
        assert_eq!(screens.pointer_movies().next().map(|movie| movie.name.as_str()), Some("inventory"));
        assert_eq!(screens.foreground_value("GUIItemExamine.ItemToken"), HostValue::Null);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn conversation_responses_reach_the_movie() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let requests = Rc::new(RefCell::new(Requests::default()));
        let mut screens = GuiManager::new(Arc::new(rm), &names, requests).unwrap();
        screens.push("Conversation").unwrap();
        screens.update(17);
        screens.restart_top_scene();
        screens.set_value("GameModeController.CurrentGameMode", HostValue::Number(4.0));
        screens.set_value("Conversation.HasVO", HostValue::Boolean(false));
        screens.fit_conversation_backdrops((2560, 1440));
        let top = screens.dump_top("LetterboxTop_mc").join("\n");
        assert!(top.contains("alpha 55"), "{top}");
        // A line: its text, its responses, and the serial the movie reads them under
        let show =
            |screens: &mut GuiManager, responses: &[(&str, i32)], previous: usize, serial: u32| {
                screens.set_value("Conversation.NPCLine", HostValue::String("a line".into()));
                let rows: Vec<_> = responses
                    .iter()
                    .map(|(text, icon)| (text.to_string(), *icon))
                    .collect();
                screens.set_conversation_responses(&rows, previous, serial, true);
                for _ in 0..3 {
                    screens.update(17);
                    screens.deliver_tokens();
                }
            };
        let count = |screens: &mut GuiManager| match screens
            .top()
            .unwrap()
            .vm()
            .get_variable("Conversation.m_nNumResponses")
        {
            Ok(flash::avm::Value::Number(n)) => n,
            other => panic!("m_nNumResponses: {other:?}"),
        };

        let icon = |screens: &mut GuiManager| {
            screens
                .top()
                .unwrap()
                .vm()
                .get_variable("Conversation.m_aResponses.0.Icon")
                .unwrap()
        };
        show(
            &mut screens,
            &[("(Persuade) one", 3), ("two", 0), ("three", 0)],
            0,
            1,
        );
        assert_eq!(count(&mut screens), 3.0);
        assert!(matches!(icon(&mut screens), flash::avm::Value::Number(n) if n == 3.0));
        show(&mut screens, &[("one", 0)], 3, 2);
        assert_eq!(count(&mut screens), 1.0);
        assert!(matches!(icon(&mut screens), flash::avm::Value::Number(n) if n == 0.0));
        show(&mut screens, &[], 1, 3);
        assert_eq!(count(&mut screens), 0.0);
    }

    /// The conversation movie's subtitle rule (`UpdateMainText`): with the setting at 0 a voiced line's text is held back
    /// (`m_bDoCallback`) until `OnNPCLineFinished`; any level above 0, or a line with no sample, shows it at once.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn conversation_text_is_held_for_a_voiced_line_at_subtitles_zero() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let rm = Arc::new(rm);
        // (HasVO, SubtitlesLevel) -> whether the movie holds the text
        let held = |has_vo: bool, level: f64| -> bool {
            let requests = Rc::new(RefCell::new(Requests::default()));
            let mut screens = GuiManager::new(rm.clone(), &names, requests).unwrap();
            screens.push("Conversation").unwrap();
            screens.update(17);
            screens.restart_top_scene();
            screens.set_value("GameModeController.CurrentGameMode", HostValue::Number(4.0));
            screens.set_value("Conversation.HasVO", HostValue::Boolean(has_vo));
            screens.set_value(
                "ClientOptions.GameOptions.SubtitlesLevel",
                HostValue::Number(level),
            );
            screens.set_value("Conversation.NPCLine", HostValue::String("a line".into()));
            for _ in 0..3 {
                screens.update(17);
                screens.deliver_tokens();
            }
            let held = matches!(
                screens
                    .top()
                    .unwrap()
                    .vm()
                    .get_variable("Conversation.m_bDoCallback"),
                Ok(flash::avm::Value::Boolean(true))
            );
            if held {
                screens.call_top("Conversation.OnNPCLineFinished", &[]);
                assert!(
                    matches!(
                        screens
                            .top()
                            .unwrap()
                            .vm()
                            .get_variable("Conversation.m_bDoCallback"),
                        Ok(flash::avm::Value::Boolean(false))
                    ),
                    "the callback frees the held text"
                );
            }
            held
        };
        assert!(held(true, 0.0), "voiced, subtitles off: held");
        assert!(!held(true, 1.0), "voiced, dialogue subtitles: shown");
        assert!(!held(true, 2.0), "voiced, all subtitles: shown");
        assert!(!held(false, 0.0), "no sample, subtitles off: shown");
    }

    /// The movie's batch arrays as the game reads them: each frame the new registrations and removals (the entries
    /// the movie appended since the last frame) go through `apply`, then `pending` gives the callbacks to call.
    fn frame(
        watches: &mut TokenWatches,
        adds: &[(u32, &str)],
        removes: &[u32],
        values: &HashMap<String, HostValue>,
    ) -> Vec<(u32, HostValue)> {
        let adds: Vec<(u32, String)> = adds.iter().map(|(id, t)| (*id, t.to_string())).collect();
        watches.apply(&adds, removes);
        watches.pending(|token| values.get(token).cloned().unwrap_or(HostValue::Null))
    }

    /// The crafting list after a tab switch: the list removed its observer 900 (for the traps' recipe) and registered it
    /// again for the poisons' recipe. Its change counts are stable, so the rows must be rebuilt once for the new token,
    /// and not again on the frames after it. The bug: the old batch entry (900, traps) was still read every frame, so the
    /// observer was called twice a frame, once with each token's value (window, pass 322: the rows were rebuilt every frame
    /// and showed no text).
    #[test]
    fn a_list_re_pointed_at_a_new_token_is_called_once_for_it() {
        let mut values: HashMap<String, HostValue> = HashMap::default();
        values.insert(
            "GUICrafting.Recipes.49.Ingredients".into(),
            HostValue::Number(10.0),
        );
        values.insert(
            "GUICrafting.Recipes.24.Ingredients".into(),
            HostValue::Number(15.0),
        );
        let mut watches = TokenWatches::default();
        let traps = "GUICrafting.Recipes.49.Ingredients";
        let poisons = "GUICrafting.Recipes.24.Ingredients";

        // The open: one callback with the traps' value, then none while it is stable
        assert_eq!(
            frame(&mut watches, &[(900, traps)], &[], &values),
            vec![(900, HostValue::Number(10.0))]
        );
        assert!(frame(&mut watches, &[], &[], &values).is_empty());

        // The switch: removed, then registered for the poisons' recipe, in the same frame
        assert_eq!(
            frame(&mut watches, &[(900, poisons)], &[900], &values),
            vec![(900, HostValue::Number(15.0))]
        );
        for _ in 0..5 {
            assert!(
                frame(&mut watches, &[], &[], &values).is_empty(),
                "a stable token is not delivered again"
            );
        }
    }

    /// A value that changes is delivered once, and an unset token once when it stops having a value.
    #[test]
    fn a_changed_or_unset_token_is_delivered_once_each() {
        let mut values: HashMap<String, HostValue> = HashMap::default();
        let mut watches = TokenWatches::default();
        let token = "Party.Members.2";
        assert!(
            frame(&mut watches, &[(7, token)], &[], &values).is_empty(),
            "a token never set is not a change"
        );
        values.insert(token.into(), HostValue::Number(1.0));
        assert_eq!(
            frame(&mut watches, &[], &[], &values),
            vec![(7, HostValue::Number(1.0))]
        );
        values.remove(token);
        assert_eq!(
            frame(&mut watches, &[], &[], &values),
            vec![(7, HostValue::Null)],
            "the unset value reaches the observer once"
        );
        assert!(frame(&mut watches, &[], &[], &values).is_empty());
    }

    /// The reads go on from where the last frame stopped: an entry is applied once, and a removal once.
    #[test]
    fn batch_entries_are_applied_once_each() {
        let mut watches = TokenWatches::default();
        let values: HashMap<String, HostValue> = HashMap::default();
        frame(&mut watches, &[(1, "A")], &[], &values);
        frame(&mut watches, &[(2, "B")], &[1], &values);
        assert_eq!(watches.adds_read(), 2);
        assert_eq!(watches.removes_read(), 1);
        frame(&mut watches, &[], &[], &values);
        assert_eq!(watches.adds_read(), 2);
        assert_eq!(watches.removes_read(), 1);
    }
}
