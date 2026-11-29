//! The game side of the Scaleform GUI protocol, for Dragon Age: Origins.
//!
//! A port of `src/engines/dragonage/guibackend.cpp`. The GUI scripts talk to the game in two ways:
//! `fscommand(command, argument)` (and `FSCommand:` actions), and `ExternalInterface.call(name,
//! args...)`. Both are answered here. Values come back to the scripts through `_root.fsc_retval`
//! for fscommand, and as the return value of ExternalInterface.call.
//!
//! The backend does not know about the world. The game is reached through [`GameCallbacks`], and
//! the talk table is passed in as a [`TalkLookup`].
//!
//! Commands handled, as in the C++: `GetTlkString`, `SetValue`, `SetValueUnicode`, `SendMessage`,
//! `FormatFloat`, `ReplaceDesignerTags`, and the 2DA and member queries (which answer 0 or "", as
//! the C++ does). Other commands (sound, contexts, cursors, movies, time scale) do nothing.
//!
//! Messages handled by [`GuiBackend::send_message`] dispatch to [`GameCallbacks`]:
//! - `GameModeController.PushGUIScreen GUI_OPTIONS` calls `show_options`, and any other screen
//!   calls `push_screen`.
//! - `GameModeController.ExitToStartMenuMessage` and `ShutDownToStartMenuMessage` call `exit_to_start_menu`.
//! - `GameModeController.DeathResurrectPartyMessage` (the death screen's resume) calls `resurrect_party`.
//! - `GameModeController.HideGUIScreen` and `GUI.HideFullScreenGUI` (the Done buttons of the
//!   full-screen GUIs) call `hide_screen`.
//!
//! The start menu (`startmenu2.gfx`) uses two fscommands: `LoadModule <module>` (the module list's
//! Play button) calls `load_module`, and `QuitGame` calls `quit`. `start_new_game`, `load_game` and
//! `save_game` have no message wired yet.
//!
//! Message names that `mainmenu.gfx` contains and that are NOT dispatched. They are logged (see
//! [`GuiBackend::messages`]) and otherwise do nothing. These were found as strings in the movie's
//! bytecode; which of them the menu actually sends in a given state was not traced:
//! - `ToggleFullScreenGUIMessage <screen>`
//! - `InvokeCallbackMessage <target> <callback>` (for example `FocusManager.NavigateDown`)
//! - `GUI.InvokeCallback`, `DialogBoxCallback*`, `GUIPopupLayer.*`: the popup layer's callbacks
//! - `BlockGameMessage` / `EnableGameMessage` fscommands (input blocking)
//! - `LoadMovie` fscommand (nested movies)

use crate::det::HashMap;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use aurora::gda::{find_gda_header, Table};
use aurora::resman::ResMan;
use aurora::tlk::{GffTalkTable, TalkTable};
use flash::avm::FrameCall;
use flash::avm::{number_to_string, string_to_number, HostValue, Value};
use flash::movie::{ExternalHandler, Player};

use crate::gui_options::{self, TokenObservers};
use crate::script::funcs_m2da::{sheet_in, TwoDaRegistry};

/// The game's answers to what the GUI asks for. Every method has a default that does nothing, so a
/// game implements what it supports.
pub trait GameCallbacks {
    /// The player chose a new game.
    fn start_new_game(&mut self) {}
    /// The player chose to load a save.
    fn load_game(&mut self, _save: &str) {}
    /// The player chose to save the game.
    fn save_game(&mut self, _save: &str) {}
    /// A save-screen command: `SaveLoad.SaveGame <slot>`, `SaveLoad.LoadGame <slot> <type>`,
    /// `SaveLoad.SaveName <name>`, `SaveLoad.DeleteSaveGame <slot> <type>`, or
    /// `SaveLoad.SetSaveLoadMode <mode>` (1 save, 2 load), with its arguments as text.
    fn save_load(&mut self, _command: &str, _args: &[String]) {}
    /// The player chose to quit (the `QuitGame` fscommand).
    fn quit(&mut self) {}
    /// The player chose a module to play from the start menu (the `LoadModule` fscommand).
    fn load_module(&mut self, _module: &str) {}
    /// The options screen was opened.
    fn show_options(&mut self) {}
    /// The GUI asked to go back to the start menu.
    fn exit_to_start_menu(&mut self) {}
    /// A GUI screen was pushed, other than the ones above.
    fn push_screen(&mut self, _screen: &str) {}
    /// The GUI closed its top screen (`GameModeController.HideGUIScreen`).
    fn hide_screen(&mut self) {}
    /// The death screen resumes the party (`GameModeController.DeathResurrectPartyMessage`).
    fn resurrect_party(&mut self) {}
    /// A screen set a client option (`ClientOptions.SetClientOptionMessage <name> <value>`, the
    /// name without its prefix). The option's screen may close right after, so the game takes it
    /// here rather than reading the screen. The change is pending until `commit_options`.
    fn set_option(&mut self, _name: &str, _value: &str) {}
    /// The player pressed OK (`ClientOptions.CommitOptions`): the pending options take effect and are
    /// kept.
    fn commit_options(&mut self) {}
    /// The screen restored the defaults (`ClientOptions.RestoreDefaults`): the defaults are pending
    /// until `commit_options`.
    fn restore_options(&mut self) {}
    /// A screen plays a UI sound (`ExternalCommands.PlayGUISound(type, event)`): `sound_type` is
    /// the `ST_*` number, which is a row of `sound_gui`. An empty `event` is the row's click.
    fn play_gui_sound(&mut self, _sound_type: i32, _event: &str) {}
    /// A screen stops a UI sound (`ExternalCommands.StopGUISound(type)`, the Fade map and the inventory's click): the
    /// voices `play_gui_sound` started for the `ST_*` number end.
    fn stop_gui_sound(&mut self, _sound_type: i32) {}
}

/// Callbacks that do nothing.
#[derive(Debug, Default)]
pub struct NoGameCallbacks;

impl GameCallbacks for NoGameCallbacks {}

/// The text of a talk table entry, by string reference.
pub trait TalkLookup {
    fn text(&self, id: u32) -> Option<String>;
}

impl TalkLookup for std::sync::Arc<GffTalkTable> {
    fn text(&self, id: u32) -> Option<String> {
        self.get(id)
    }
}

impl TalkLookup for GffTalkTable {
    fn text(&self, id: u32) -> Option<String> {
        self.get(id)
    }
}

impl TalkLookup for TalkTable {
    fn text(&self, id: u32) -> Option<String> {
        self.get(id)
    }
}

/// Load the game's talk table, `core_en-us.tlk`, for GetTlkString. Dragon Age stores its talk
/// tables as GFF files. The single-player module's own table (`singleplayer_en-us.tlk`) is layered
/// under it: a string reference the core table has no text for is read from the module's table
/// (the install's journal and plot strings are mostly in one of the two; see NOTES "Journal").
pub fn load_talk_table(rm: &ResMan) -> Result<Box<dyn TalkLookup>, String> {
    let core = rm
        .gff_talk_table("core_en-us")
        .map_err(|e| format!("loading core_en-us.tlk: {e}"))?;
    let module = rm.gff_talk_table("singleplayer_en-us").ok();
    let mut tables: Box<dyn TalkLookup> = match module {
        Some(module) => Box::new(LayeredTalk(Box::new(core), Box::new(module))),
        None => Box::new(core),
    };
    let extras: Vec<_> = rm
        .campaign_talk_tables()
        .filter(|name| name.ends_with("_en-us"))
        .collect();
    for name in extras.into_iter().rev() {
        let layer = rm
            .gff_talk_table(name)
            .map_err(|e| format!("loading {name}.tlk: {e}"))?;
        tables = Box::new(LayeredTalk(Box::new(layer), tables));
    }
    Ok(tables)
}

/// Two talk tables: the first one's text where it has text, else the second's.
struct LayeredTalk(Box<dyn TalkLookup>, Box<dyn TalkLookup>);

impl TalkLookup for LayeredTalk {
    fn text(&self, id: u32) -> Option<String> {
        self.0
            .text(id)
            .filter(|text| !text.is_empty())
            .or_else(|| self.1.text(id))
    }
}

/// The size in pixels of the images the GUI loads by name (`loadMovie("img://name.dds")`).
pub trait ImageSizes {
    fn size(&self, name: &str) -> Option<(u32, u32)>;
}

/// The 2DA tables the GUI reads with the Get2DA commands, by M2DA id. The ids are the `TABLE_*`
/// constants of the movies (`_2DA.TABLE_DIFFICULTY` is 211, "Game Difficulty" in `m2da_base`).
pub trait TwoDaLookup {
    /// The merged table for this M2DA id, if the install has one.
    fn sheet(&self, id: i32) -> Option<Rc<Table>>;
}

/// The install's 2DA tables: the merged sheets the script routines read, shared by the screens.
pub struct GameTwoDas {
    rm: Arc<ResMan>,
    registry: RefCell<TwoDaRegistry>,
}

impl GameTwoDas {
    /// The tables of the install, whose GDA names are `names` (see `index_dao_with_names`).
    pub fn new(rm: Arc<ResMan>, names: &[(String, u16)]) -> GameTwoDas {
        GameTwoDas {
            rm,
            registry: RefCell::new(TwoDaRegistry::for_names(names)),
        }
    }
}

impl TwoDaLookup for GameTwoDas {
    fn sheet(&self, id: i32) -> Option<Rc<Table>> {
        sheet_in(&mut self.registry.borrow_mut(), &self.rm, id, "")
    }
}

/// How a Get2DAValue command names its column.
#[derive(Clone, Copy)]
enum ColumnBy {
    /// The column's index, as Get2DAValue and Get2DAValueByIndex.
    Index,
    /// The column's name, as Get2DAValueByColumnName and Get2DAValueByRowIndexColumnName.
    Name,
    /// The column's header hash, as Get2DAValueByRowIndexColumnHash (the HASH_* constants).
    Hash,
}

/// A message the GUI sent with SendMessage or ExternalInterface.call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub name: String,
    pub args: Vec<String>,
}

type MessageHandler = Box<dyn FnMut(&[String])>;

/// The game side of the GUI protocol: the attribute store, the message dispatch and the talk table.
/// The most messages a backend keeps (the most recent ones; see `GuiBackend::messages_from`).
pub const MAX_MESSAGES: usize = 4096;
/// The most unanswered requests, and string lookups, a backend keeps for the development log.
const MAX_UNKNOWN: usize = 1024;

pub struct GuiBackend {
    values: HashMap<String, HostValue>,
    /// For every dotted prefix of a changed attribute (`GUI.SelectedChar` for `GUI.SelectedChar.Name`),
    /// how many times something below it changed: a structure token that has no value of its own still
    /// notifies its observers when a member changes (see [`GuiBackend::notify_value`]).
    changes: HashMap<String, u32>,
    talk: Option<Box<dyn TalkLookup>>,
    game: Box<dyn GameCallbacks>,
    handlers: HashMap<String, MessageHandler>,
    messages: Vec<Message>,
    /// Messages dropped from the front of `messages` (at most [`MAX_MESSAGES`] are kept). The index of a message
    /// stays the same whether it is kept or not: see [`GuiBackend::messages_from`].
    messages_dropped: usize,
    /// The cursor the movie asked for last (`SetCursor <name>`: its `Mouse.setCursorType` sends the rollover cursor of the
    /// element under the pointer, `standard`, `ibeam`, ...; empty until it asks).
    cursor: String,
    /// The string references the GUI asked for with GetTlkString, in order.
    lookups: Vec<u32>,
    /// Requests the backend could not answer, each once, for the development log.
    unknown: Vec<String>,
    /// The token observers the Options screen registered (see `gui_options`).
    observers: TokenObservers,
    /// The 2DA tables for the Get2DA commands. Without them the tables read as empty.
    twodas: Option<Rc<dyn TwoDaLookup>>,
    /// The sizes of the images the screen loads. Without them a loaded image shows nothing.
    image_sizes: Option<Rc<dyn ImageSizes>>,
    /// Arrays the last ExternalInterface call stores under `_root` (see `ExternalHandler::take_root_arrays`).
    root_arrays: Vec<(String, Vec<HostValue>)>,
}

impl GuiBackend {
    /// A backend with the attributes the scripts read at startup, and no talk table.
    pub fn new(game: Box<dyn GameCallbacks>) -> GuiBackend {
        let mut backend = GuiBackend {
            values: HashMap::default(),
            changes: HashMap::default(),
            talk: None,
            game,
            handlers: HashMap::default(),
            messages: Vec::new(),
            messages_dropped: 0,
            cursor: String::new(),
            lookups: Vec::new(),
            unknown: Vec::new(),
            observers: TokenObservers::default(),
            twodas: None,
            image_sizes: None,
            root_arrays: Vec::new(),
        };
        gui_options::apply_defaults(&mut backend);
        // What the scripts want to know about the platform they run on
        backend.set_value("Scaleform.Platform", HostValue::String("PC".into()));
        backend.set_value("Scaleform.IsMac", HostValue::Number(1.0));
        backend.set_value("DebugOptions.EnableController", HostValue::Number(0.0));
        backend.set_value("DebugOptions.EnableDebugHelpers", HostValue::Number(0.0));
        backend.set_value("GUI.SelectedBookPage", HostValue::Number(-1.0));
        // Six movies (journal, abilities, tactics, crafting, character record, inventory) read it in `FinishScene`:
        // `Boolean(ToNumber(v)) == true || v == null` plays the book-closing sound, so 0 is "a tab change, not a close". The
        // exe's `GameModeController` (ctor 0x719080, fields +0x94 = 0, +0x95 = 1) is the owner; GUESSED: it reads 1 (a close)
        // until a screen switch sets it, which the port has no event for; the movie reads the same as for an unset token.
        backend.set_value("GameMode.CloseSceneCompletely", HostValue::Number(1.0));
        backend
    }

    /// Use this talk table for GetTlkString.
    pub fn set_talk_table(&mut self, table: Box<dyn TalkLookup>) {
        self.talk = Some(table);
    }

    /// Use these 2DA tables for GetNum2DARows and the Get2DAValue commands.
    pub fn set_twodas(&mut self, twodas: Rc<dyn TwoDaLookup>) {
        self.twodas = Some(twodas);
    }

    /// Use these image sizes for `loadMovie("img://...")`.
    pub fn set_image_sizes(&mut self, sizes: Rc<dyn ImageSizes>) {
        self.image_sizes = Some(sizes);
    }

    /// The size of the image `name`, if there is one.
    pub fn image_size(&self, name: &str) -> Option<(u32, u32)> {
        self.image_sizes.as_ref()?.size(name)
    }

    /// The rows of the 2DA table named by `argument` (an M2DA id), for GetNum2DARows.
    fn two_da_rows(&self, argument: &str) -> usize {
        let id = argument.trim().parse::<i32>().ok();
        match (id, self.twodas.as_ref()) {
            (Some(id), Some(twodas)) => twodas.sheet(id).map_or(0, |t| t.row_count()),
            _ => 0,
        }
    }

    /// The members of a list attribute, stored as `<name>.0`, `<name>.1`, ... (GetNumMembers): the
    /// number of consecutive indexes that have a value.
    fn list_length(&self, name: &str) -> usize {
        (0..)
            .take_while(|i| self.values.contains_key(&format!("{name}.{i}")))
            .count()
    }

    /// The cell of a Get2DAValue command, `<id> <row> <column>`, as text. Empty when any part is
    /// missing or wrong.
    fn two_da_cell(&self, argument: &str, by: ColumnBy, row_is_id: bool) -> HostValue {
        HostValue::String(
            self.two_da_text(argument, by, row_is_id)
                .unwrap_or_default()
                .into(),
        )
    }

    /// The text of one cell of a sheet (`argument` is "<table> <row> <column>"), if the table, row and column are
    /// there.
    fn two_da_text(&self, argument: &str, by: ColumnBy, row_is_id: bool) -> Option<String> {
        let mut words = argument.splitn(3, ' ');
        let id = words.next().and_then(|w| w.parse::<i32>().ok());
        let row = words.next().and_then(|w| w.parse::<usize>().ok());
        let column = words.next().unwrap_or("");
        let cell = (|| {
            let table = self.twodas.as_ref()?.sheet(id?)?;
            // Get2DAValue and Get2DAValueByColumnName name the row by its ID (verified in chargen.gfx:
            // `BackgroundDefaultsIndex` passes race * 1000 + class * 100 + background, which only the
            // ID column of `background_defaults` has); the RowIndex commands name it by its index
            let row = if row_is_id && table.column_index("ID").is_some() {
                table.find_row("ID", &row?.to_string())?
            } else {
                table.row(row?)?
            };
            let text = match by {
                // chargen.gfx passes a header hash (HASH_GENDERNAME) to Get2DAValue: a number that
                // names a known header is a hash, any other number is the column's index
                ColumnBy::Index => {
                    let number = column.parse::<u32>().ok()?;
                    match find_gda_header(number) {
                        Some(header) => row.string(header),
                        None => row.string(number as usize),
                    }
                }
                ColumnBy::Name => row.string(column),
                ColumnBy::Hash => row.string(find_gda_header(column.parse().ok()?)?),
            };
            Some(text.to_string())
        })();
        cell
    }

    /// The text of a talk table entry, if there is a table and an entry.
    pub fn talk_string(&self, id: u32) -> Option<String> {
        self.talk.as_ref()?.text(id).filter(|t| !t.is_empty())
    }

    /// Call this for a message with this name, in addition to the built-in dispatch.
    pub fn on_message(&mut self, name: &str, handler: impl FnMut(&[String]) + 'static) {
        self.handlers.insert(name.to_string(), Box::new(handler));
    }

    /// Set an attribute ("GUI.SelectedBookPage", ...), shared between game and GUI.
    pub fn set_value(&mut self, name: &str, value: HostValue) {
        if self.values.get(name) == Some(&value) {
            return;
        }
        self.note_change(name);
        self.values.insert(name.to_string(), value);
    }

    /// Unset an attribute, so that it reads as Null again (and no longer counts as a list member).
    pub fn remove_value(&mut self, name: &str) {
        if self.values.remove(name).is_some() {
            self.note_change(name);
        }
    }

    /// Unset stored attributes that satisfy the predicate, notifying their observers as usual.
    pub fn remove_values_matching(&mut self, matches: impl Fn(&str) -> bool) {
        let removed: Vec<_> = self
            .values
            .extract_if(|name, _| matches(name))
            .map(|(name, _)| name)
            .collect();
        for name in removed {
            self.note_change(&name);
        }
    }

    /// Count a change under every dotted prefix of `name`.
    fn note_change(&mut self, name: &str) {
        for (at, _) in name.match_indices('.') {
            *self.changes.entry(name[..at].to_string()).or_insert(0) += 1;
        }
    }

    /// What a token observer is told about `token`: its value, or, for a structure token that has none
    /// (`GUI.SelectedChar`, whose members `.Name`, `.ID` are set), a number that changes whenever a member
    /// does. Null when neither exists. The movies' observers on such a token read the members again with
    /// `GetValue`, whatever the argument.
    pub fn notify_value(&self, token: &str) -> HostValue {
        match self.values.get(token) {
            Some(value) if *value != HostValue::Undefined => value.clone(),
            _ => self
                .changes
                .get(token)
                .map_or(HostValue::Null, |n| HostValue::Number(f64::from(*n))),
        }
    }

    /// An attribute. Null if it is not set.
    pub fn value(&self, name: &str) -> HostValue {
        self.values.get(name).cloned().unwrap_or(HostValue::Null)
    }

    /// The attributes whose names start with `prefix`, with their values.
    pub fn values_with_prefix(&self, prefix: &str) -> Vec<(String, HostValue)> {
        self.values
            .iter()
            .filter(|(name, _)| name.starts_with(prefix))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    /// The cursor the movie asked for last (see the `SetCursor` command); empty if it never asked.
    pub fn cursor(&self) -> &str {
        &self.cursor
    }

    /// The most recent messages received, in order (at most [`MAX_MESSAGES`]).
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// How many messages were ever received. A consumer keeps this as its index (see [`GuiBackend::messages_from`]).
    pub fn message_count(&self) -> usize {
        self.messages_dropped + self.messages.len()
    }

    /// The messages received from index `seen` on (an index from [`GuiBackend::message_count`]), in order. A
    /// message dropped since then is not returned.
    pub fn messages_from(&self, seen: usize) -> &[Message] {
        let at = seen
            .saturating_sub(self.messages_dropped)
            .min(self.messages.len());
        &self.messages[at..]
    }

    /// The string references asked for with GetTlkString, in order.
    pub fn lookups(&self) -> &[u32] {
        &self.lookups
    }

    /// The requests the backend could not answer, each once, in the order first asked.
    pub fn unknown(&self) -> &[String] {
        &self.unknown
    }

    fn note_unknown(&mut self, request: String) {
        if self.unknown.len() < MAX_UNKNOWN && !self.unknown.contains(&request) {
            self.unknown.push(request);
        }
    }

    /// Handle a SendMessage: log it, call its handler, and dispatch it to the game.
    pub fn send_message(&mut self, name: &str, args: &[String]) {
        self.messages.push(Message {
            name: name.to_string(),
            args: args.to_vec(),
        });
        // A screen that sends a message every frame must not grow the log without bound
        if self.messages.len() > MAX_MESSAGES {
            let extra = self.messages.len() - MAX_MESSAGES;
            self.messages.drain(..extra);
            self.messages_dropped += extra;
        }
        let known = matches!(
            name,
            "GameModeController.PushGUIScreen"
                | "GameModeController.ExitToStartMenu"
                | "GameModeController.ExitToStartMenuMessage"
                | "GameModeController.ShutDownToStartMenuMessage"
                | "GameModeController.DeathResurrectPartyMessage"
                | "GameModeController.HideGUIScreen"
                | "GUI.HideGUIScreen"
                | "GUI.HideFullScreenGUI"
                | "GUI.ToggleFullScreenGUI"
                | "GameModePregame.ShowCredits"
                | "ClientOptions.SetClientOptionMessage"
                | "ClientOptions.RestoreDefaults"
                | "ClientOptions.CommitOptions"
                | "GUIScreenshots.SelectNoneAllScreenshots"
                | "GUIScreenshots.SelectNoneAll"
                | "GUIScreenshots.DeleteScreenshots"
                | "GUIScreenshots.UploadScreenshots"
        );
        if let Some(handler) = self.handlers.get_mut(name) {
            handler(args);
        } else if !known {
            self.note_unknown(format!("message {name} {args:?}"));
        }

        match name {
            "GameModeController.PushGUIScreen" => match args.first().map(String::as_str) {
                Some("GUI_OPTIONS") => self.game.show_options(),
                Some(screen) => self.game.push_screen(screen),
                None => {}
            },
            // (the character creation's "Exit to main menu" button and its first page's Previous send the name
            // without `Message`; they were not answered, so the creation could not be left that way)
            "GameModeController.ExitToStartMenu"
            | "GameModeController.ExitToStartMenuMessage"
            | "GameModeController.ShutDownToStartMenuMessage" => self.game.exit_to_start_menu(),
            "GameModeController.DeathResurrectPartyMessage" => self.game.resurrect_party(),
            // The full-screen GUIs (Downloadable Content, Player Profile) close with this message. `GUI.HideGUIScreen
            // <name>` is the item examine's Close and the campaign choice's outro end (`newgame.gfx` sends it before its
            // `LoadModule`): the screen it names is the top one in both, so the top closes
            "GameModeController.HideGUIScreen" | "GUI.HideFullScreenGUI" | "GUI.HideGUIScreen" => {
                self.game.hide_screen()
            }
            // The navbar's buttons (`navbar.gfx`, NavButton.OnButtonAction) send the screen they open by name, the
            // exe's ToggleFullScreenGUIMessage <screen>: Inventory, Journal, Map and the rest of the bar
            "GUI.ToggleFullScreenGUI" => {
                if let Some(screen) = args.first() {
                    self.game.push_screen(screen);
                }
            }
            // The screenshots gallery's buttons (Upload is online and does nothing)
            // (`GUIScreenshots.SelectNoneAll` is the name the gallery's own `SelectNoneAllScreenshots` helper sends)
            "GUIScreenshots.SelectNoneAllScreenshots" | "GUIScreenshots.SelectNoneAll" => {
                crate::screens_backend::screenshots::select_none_all(self)
            }
            "GUIScreenshots.DeleteScreenshots" => {
                crate::screens_backend::screenshots::delete_selected(self);
            }
            // The start menu's credits are their own movie, not a list of its own
            "GameModePregame.ShowCredits" => self.game.push_screen("Credits"),
            "SaveLoad.SaveGame"
            | "SaveLoad.LoadGame"
            | "SaveLoad.ResumeGame"
            | "SaveLoad.SaveName"
            | "SaveLoad.DeleteSaveGame"
            | "SaveLoad.SetSaveLoadMode" => self.game.save_load(name, args),
            // A control changed: "<name> <value>", where the attribute is ClientOptions.<name>
            "ClientOptions.SetClientOptionMessage" => {
                if let [name, value, ..] = args {
                    gui_options::set_option(self, name, value);
                    self.game.set_option(name, value);
                    self.note_unknown(format!("option {name} = {value}"));
                }
            }
            "ClientOptions.RestoreDefaults" => {
                gui_options::apply_defaults(self);
                gui_options::apply_key_bindings(self);
                self.observers.forget_pushed();
                self.game.restore_options();
            }
            "ClientOptions.CommitOptions" => self.game.commit_options(),
            _ => {}
        }
    }

    /// An fscommand. Returns the value the host gives back, which the VM stores in fsc_retval.
    pub fn command(&mut self, command: &str, argument: &str) -> HostValue {
        match command {
            "GetTlkString" => {
                // "<id> <text to use if there is none>"
                let (id, default) = split_first(argument);
                let id = id.trim().parse::<u32>().unwrap_or(0);
                if self.lookups.len() < MAX_UNKNOWN {
                    self.lookups.push(id);
                }
                let text = self.talk_string(id).unwrap_or_else(|| {
                    self.note_unknown(format!("tlk {id} (default {default:?})"));
                    default.to_string()
                });
                HostValue::String(text.into())
            }
            "SetValue" | "SetValueUnicode" => {
                let (name, value) = split_first(argument);
                if name.is_empty() {
                    return HostValue::Undefined;
                }
                if name.starts_with("GUI.SelectedChar.Tactics")
                    && std::env::var_os("ORIGINS_GUI_LOG").is_some()
                {
                    eprintln!("gui tactics set {name} = {value:?}");
                }
                let number = string_to_number(value);
                let stored = if command == "SetValue" && !number.is_nan() {
                    HostValue::Number(number)
                } else {
                    HostValue::String(value.into())
                };
                if command == "SetValue" && (number == 0.0 || value == "false") {
                    let slot = name
                        .strip_prefix("ArmyControl.Armies.")
                        .and_then(|name| name.strip_suffix(".Updated"));
                    if let Some(slot) = slot.and_then(|slot| slot.parse::<usize>().ok()) {
                        let token = format!("ArmyControl.Armies.{slot}.ArmyId");
                        if let HostValue::Number(id) = self.value(&token) {
                            self.send_message(
                                crate::screens_backend::armycontrol::ACKNOWLEDGE,
                                &[id.to_string()],
                            );
                        }
                    }
                }
                self.set_value(name, stored);
                HostValue::Undefined
            }
            "SendMessage" => {
                let words: Vec<String> = argument
                    .split(' ')
                    .filter(|w| !w.is_empty())
                    .map(str::to_string)
                    .collect();
                if let Some((name, args)) = words.split_first() {
                    self.send_message(name, args);
                }
                HostValue::Undefined
            }
            "GetNum2DARows" => HostValue::Number(self.two_da_rows(argument) as f64),
            "Get2DAValue" | "Get2DAValueByIndex" => {
                self.two_da_cell(argument, ColumnBy::Index, true)
            }
            "Get2DAValueByColumnName" => self.two_da_cell(argument, ColumnBy::Name, true),
            "Get2DAValueByRowIndexColumnName" => self.two_da_cell(argument, ColumnBy::Name, false),
            "Get2DAValueByRowIndexColumnHash" => self.two_da_cell(argument, ColumnBy::Hash, false),
            "GetNumMembers" => HostValue::Number(self.list_length(argument.trim()) as f64),
            "GetNumM2DARows" => HostValue::Number(0.0),
            // ExternalCommands.GetM2DAValue(table, row ID, column hash) and GetM2DAValueByIndex(table, row, column):
            // the movie sends "<table> <row> <column>" and reads `fsc_retval` (verified in the tactics movie's
            // ActionScript). An integer cell is a number, as the M2DA routines return it; any other is text.
            "GetM2DAValue" => typed_cell(self.two_da_text(argument, ColumnBy::Hash, true)),
            "GetM2DAValueByIndex" => typed_cell(self.two_da_text(argument, ColumnBy::Index, false)),
            "ListMemberNames" => HostValue::String("".into()),
            _ if command.starts_with("Get2DAValue") => HostValue::String("".into()),
            "ReplaceDesignerTags" => HostValue::String(argument.into()),
            // The name of a published object (`Objects.<id>.Name`: the followers and items the tactics pickers list)
            "GetObjectNameByID" => match self.value(&format!("Objects.{}.Name", argument.trim())) {
                name @ HostValue::String(_) => name,
                _ => HostValue::String("".into()),
            },
            // The Tactics pickers' option lists: arrays for the movie's `fsc_retval` (see `tactic_list`)
            _ if command.starts_with("ListTactic") => {
                let lists = self.tactic_list(command, argument);
                self.root_arrays.extend(lists);
                HostValue::Undefined
            }
            // The level-up movie's ability and achievement queries (`DAExternalCommands`): the game publishes
            // their answers under `Query.<name>` (`screens_backend::levelup::queries`). Anything unpublished is 0.
            "HasAbility" | "HasAbilityPreRequisites" => {
                let (creature, ability) = split_first(argument.trim());
                let key = format!("Query.{command}.{}.{}", creature.trim(), ability.trim());
                HostValue::Number(f64::from(matches!(
                    self.value(&key),
                    HostValue::Boolean(true)
                )))
            }
            // The item's stat (`DAExternalCommands.GetItemStat`, "<item> <stat>"): the inventory feed publishes the
            // non-zero ones under `Query.GetItemStat.<item>.<stat>`, so an unpublished stat is 0 (as the engine's is).
            "GetItemStat" => {
                let mut words = argument.split_whitespace();
                let key = format!(
                    "Query.GetItemStat.{}.{}",
                    words.next().unwrap_or_default(),
                    words.next().unwrap_or_default()
                );
                match self.value(&key) {
                    value @ HostValue::Number(_) => value,
                    _ => HostValue::Number(0.0),
                }
            }
            // Whether the creature can use the item (`DAExternalCommands.CreatureCanUseItem`, "<creature> <item>"; the item
            // entry's radial menu asks it for `GUI.SelectedChar.ID` and the entry's `ObjectID`, ANDs it with
            // `CanChangeEquipment` and disables the Equip button when it is 0, so an unanswered question left Equip
            // disabled on every item). The inventory feed publishes `Query.CreatureCanUseItem.<creature>.<item>`; a pair
            // it did not publish is 1: nothing is known against the item.
            "CreatureCanUseItem" => {
                let mut words = argument.split_whitespace();
                let key = format!(
                    "{}.{}.{}",
                    crate::screens_backend::inventory::CAN_USE,
                    words.next().unwrap_or_default(),
                    words.next().unwrap_or_default()
                );
                match self.value(&key) {
                    value @ HostValue::Number(_) => value,
                    _ => HostValue::Number(1.0),
                }
            }
            // The item's requirements for a creature (`DAExternalCommands.GetItemRequirements`, "<item> <creature>"): the
            // answer is a string of `1;text` or `0;text` pairs, published by the examine for each party member; the
            // movie splits it on `;`. An unpublished pair is the empty string (the movie's split needs a string).
            "GetItemRequirements" => {
                let mut words = argument.split_whitespace();
                let key = format!(
                    "{}.{}.{}",
                    crate::screens_backend::inventory::REQUIREMENTS,
                    words.next().unwrap_or_default(),
                    words.next().unwrap_or_default()
                );
                match self.value(&key) {
                    value @ HostValue::String(_) => value,
                    _ => HostValue::String("".into()),
                }
            }
            "HasAchievement" => {
                let key = format!("Query.HasAchievement.{}", argument.trim());
                HostValue::Number(f64::from(matches!(
                    self.value(&key),
                    HostValue::Boolean(true)
                )))
            }
            // The popup layer pops its context when its dialog box closes: the layer closes with it
            "PopContext" if argument.trim() == "GUIPopup" => {
                self.game.hide_screen();
                HostValue::Undefined
            }
            "QuitGame" => {
                self.game.quit();
                HostValue::Undefined
            }
            "LoadModule" => {
                self.game.load_module(argument);
                HostValue::Undefined
            }
            _ if command.starts_with("PlayGUISound") => {
                // The movies' FSCommand is "PlayGUISound<type> <event>" with the type joined to the
                // name (the bytecode concatenates it), so the type may be in the command or the
                // argument. Joined, the text is "<type> <event>" either way.
                let rest = &command["PlayGUISound".len()..];
                let text = if rest.is_empty() {
                    argument.to_string()
                } else {
                    format!("{rest} {argument}")
                };
                let (sound_type, event) = split_first(text.trim());
                let sound_type = sound_type.trim().parse::<i32>().unwrap_or(0);
                self.game.play_gui_sound(sound_type, event.trim());
                HostValue::Undefined
            }
            // `StopGUISound<type> <event>` (the type is joined to the name, as `PlayGUISound`'s): the Fade map ends its
            // background loop (`ST_FADE_BCKG_LOOP`) when it closes
            _ if command.starts_with("StopGUISound") => {
                let rest = &command["StopGUISound".len()..];
                let text = if rest.is_empty() {
                    argument.to_string()
                } else {
                    format!("{rest} {argument}")
                };
                let (sound_type, _) = split_first(text.trim());
                if let Ok(sound_type) = sound_type.trim().parse::<i32>() {
                    self.game.stop_gui_sound(sound_type);
                }
                HostValue::Undefined
            }
            // The cursor of the element under the pointer, by the name of a file of the cursors folder
            "SetCursor" => {
                self.cursor = argument.trim().to_string();
                HostValue::Undefined
            }
            "FormatFloat" => {
                // "<precision> <value>"
                let (precision, value) = split_first(argument);
                let precision = precision.trim().parse::<u32>().unwrap_or(0).min(10) as usize;
                let value = string_to_number(value.trim());
                let value = if value.is_nan() { 0.0 } else { value };
                // The original record displays 52.5 Defense as 53 and 8.5 Physical Resistance as 9.
                let value = if precision == 0 { value.round() } else { value };
                HostValue::String(format!("{value:.precision$}").into())
            }
            _ => {
                self.note_unknown(format!("fscommand {command} {argument:?}"));
                HostValue::Undefined
            }
        }
    }

    /// An ExternalInterface.call. Unknown names return null.
    pub fn call(&mut self, name: &str, args: &[HostValue]) -> HostValue {
        match name {
            "GetValue" | "GetNumber" | "GetString" => match args.first() {
                Some(key) => {
                    let key = host_string(key);
                    if !self.values.contains_key(&key) {
                        self.note_unknown(format!("value {key}"));
                    }
                    self.value(&key)
                }
                None => HostValue::Null,
            },
            // The module the game runs, and the campaigns' display names (chargen.gfx and
            // newgame.gfx call these; the game sets the attributes when it opens them)
            "GetCurrentModuleName" => self.value("Client.CurrentModuleName"),
            "GetMainModuleName" => {
                let index = args.first().map(host_string).unwrap_or_default();
                self.value(&format!("Client.MainModuleName.{index}"))
            }
            // The ability behind a token: the engine sets `_root.ReturnedAbilityAttributes` to
            // (id, use type, icon, GUI type, prerequisite ability, display state), which the
            // movie's `Ability.LoadFromToken` reads (verified in DAOrigins.exe at 0x714570: six
            // values, number, number, string, number, number, number). The game publishes the
            // fields under the token.
            "GetAbilityAttributes" => {
                let token = args.first().map(host_string).unwrap_or_default();
                let number =
                    |this: &Self, field: &str| match this.value(&format!("{token}.{field}")) {
                        HostValue::Number(n) => HostValue::Number(n),
                        _ => HostValue::Number(0.0),
                    };
                let icon = match self.value(&format!("{token}.Icon")) {
                    HostValue::String(s) => HostValue::String(s),
                    _ => HostValue::String("".into()),
                };
                let attributes = vec![
                    number(self, "ID"),
                    number(self, "UseType"),
                    icon,
                    number(self, "GUIType"),
                    number(self, "PrereqAbility"),
                    number(self, "DisplayState"),
                ];
                self.root_arrays
                    .push(("_root.ReturnedAbilityAttributes".to_string(), attributes));
                HostValue::Undefined
            }
            // Whether an ability exists (`DAExternalCommands.AbilityExists`, the crafting screen's Runes tab): published as
            // `Query.AbilityExists.<id>`; an id nothing was published for exists (the movie's test is `== false`)
            "AbilityExists" => {
                let id = args.first().map(host_string).unwrap_or_default();
                match self.value(&format!(
                    "{}.{id}",
                    crate::screens_backend::crafting::ABILITY_EXISTS
                )) {
                    value @ HostValue::Boolean(_) => value,
                    _ => HostValue::Boolean(true),
                }
            }
            "SendTelemetryInfo" | "FilterKeyboardInput" => HostValue::Undefined,
            // The character record's level-up button (`DAExternalCommands`): the game sets
            // `GUI.CanLevelUp.<creature>` for each member it can level
            "CanLevelUpFromCharacterSheet" => {
                let creature = args.first().map(host_string).unwrap_or_default();
                let can = matches!(
                    self.value(&format!("GUI.CanLevelUp.{creature}")),
                    HostValue::Boolean(true)
                );
                HostValue::Boolean(can)
            }
            "AddTokenObserver" => {
                // (label, "", token): the observer id the screen keeps its callback under
                let token = args.last().map(host_string).unwrap_or_default();
                if std::env::var_os("ORIGINS_GUI_LOG").is_some() {
                    eprintln!(
                        "gui observer add: {token} (value {:?})",
                        self.values.get(&token)
                    );
                }
                HostValue::Number(f64::from(self.observers.add(&token)))
            }
            // SendMessageArgs: the inventory movie's Take All sends its name and the container id this way
            "SendMessage" | "SendMessageArgs" => {
                if let Some(message) = args.first() {
                    let message = host_string(message);
                    let words: Vec<String> = args[1..].iter().map(host_string).collect();
                    self.send_message(&message, &words);
                }
                HostValue::Undefined
            }
            // The save screen's commands (`ExternalCommands` in the movie) reach the game as calls
            // named `SaveLoad.*`, with their arguments: they are dispatched like the messages.
            name if name.starts_with("SaveLoad.") => {
                let words: Vec<String> = args.iter().map(host_string).collect();
                self.send_message(name, &words);
                HostValue::Undefined
            }
            _ => {
                self.note_unknown(format!("call {name} {args:?}"));
                HostValue::Null
            }
        }
    }
}

/// A sheet cell as a script gets it: an integer as a number, any other text as a string, and a missing cell as "".
fn typed_cell(cell: Option<String>) -> HostValue {
    match cell {
        Some(text) => match text.trim().parse::<i64>() {
            Ok(n) => HostValue::Number(n as f64),
            Err(_) => HostValue::String(text.into()),
        },
        None => HostValue::String("".into()),
    }
}

/// The published `ListTactic*` list keyed by creature ID or, for items, target mask.
pub fn tactic_option_name(kind: &str, key: u32) -> String {
    format!("Tactics.Options.{kind}.{key}")
}

/// The M2DA IDs for the tables used by the tactics pickers.
const TABLE_ABILITIES: i32 = 1;
const TABLE_TACTICS_CONDITIONS: i32 = 137;
const TABLE_TACTICS_BASE_CONDITIONS: i32 = 139;
const TABLE_TACTICS_TARGET_TYPES: i32 = 140;
const TABLE_TACTICS_COMMAND_TYPES: i32 = 141;

impl GuiBackend {
    /// The IDs of tactics table rows that match the picker predicates, in table order.
    fn tactic_rows(&self, table: i32, keep: impl Fn(&aurora::gda::Row<'_>) -> bool) -> Vec<i32> {
        let Some(sheet) = self.twodas.as_ref().and_then(|t| t.sheet(table)) else {
            return Vec::new();
        };
        (0..sheet.row_count())
            .filter_map(|r| sheet.row(r))
            .filter(keep)
            .map(|row| row.int("ID"))
            .collect()
    }

    /// The `Type` bits of target type `target` (a row of `tacticstargettypes`), 0 if it has none.
    fn tactic_target_bits(&self, target: i32) -> i32 {
        self.twodas
            .as_ref()
            .and_then(|t| t.sheet(TABLE_TACTICS_TARGET_TYPES))
            .and_then(|sheet| {
                sheet
                    .find_row("ID", &target.to_string())
                    .map(|row| row.int("Type"))
            })
            .unwrap_or(0)
    }

    /// The entries of a published creature list (see [`tactic_option_name`]), in index order.
    fn published_list(&self, name: &str) -> Vec<HostValue> {
        let count = match self.values.get(&format!("{name}.Count")) {
            Some(HostValue::Number(n)) => *n as usize,
            _ => 0,
        };
        (0..count)
            .filter_map(|i| self.values.get(&format!("{name}.{i}")).cloned())
            .collect()
    }

    fn tactic_followers(&self) -> Vec<i32> {
        self.published_list(crate::screens_backend::tactics::FOLLOWERS)
            .into_iter()
            .filter_map(|value| match value {
                HostValue::Number(id) => Some(id as i32),
                _ => None,
            })
            .collect()
    }

    /// The native leaf picker at 0x7aeb50 returns pairs of condition and object IDs.
    fn tactic_conditions(&self, base: i32, target: i32, followers: &[i32]) -> Vec<(i32, i32)> {
        let Some(sheet) = self
            .twodas
            .as_ref()
            .and_then(|t| t.sheet(TABLE_TACTICS_CONDITIONS))
        else {
            return Vec::new();
        };
        let mut options = Vec::new();
        for row in (0..sheet.row_count()).filter_map(|index| sheet.row(index)) {
            if row.int("ConditionBase") != base
                || row.int("FollowerAI") == 0
                || (target == 1 && row.int("ShowOnSelf") != 1)
            {
                continue;
            }
            let condition = row.int("ID");
            if row.int("GeneratePerFollower") == 0 {
                options.push((condition, -1));
            } else {
                options.extend(followers.iter().map(|&follower| (condition, follower)));
            }
        }
        options
    }

    fn tactic_items(&self, target: i32) -> Vec<HostValue> {
        // 0x7ac000 maps target picker rows to ability target masks.
        let target_mask = match target {
            1 => 1,
            3 => 4,
            _ => 2,
        };
        self.published_list(&tactic_option_name("Items", target_mask))
    }

    fn tactic_abilities(&self, creature: u32, base: i32) -> Vec<HostValue> {
        let mut choices = self.published_list(&tactic_option_name("Abilities", creature));
        let Some(tables) = self.twodas.as_ref() else {
            return choices;
        };
        let aoe_only = tables
            .sheet(TABLE_TACTICS_BASE_CONDITIONS)
            .is_some_and(|sheet| {
                sheet
                    .find_row("ID", &base.to_string())
                    .is_some_and(|row| row.int("FilterAOE") != 0)
            });
        if aoe_only {
            let abilities = tables.sheet(TABLE_ABILITIES);
            choices.retain(|value| {
                let HostValue::Number(ability) = value else {
                    return false;
                };
                abilities.as_ref().is_some_and(|sheet| {
                    sheet
                        .find_row("ID", &(*ability as i32).to_string())
                        .is_some_and(|row| row.int("AOE_Type") != 0)
                })
            });
        }
        choices
    }

    /// At 0x7afe80 an action that opens a second picker must have a selectable leaf.
    fn tactic_actions(&self, creature: u32, target: i32, base: i32) -> Vec<i32> {
        use crate::screens_backend::tactics::{USE_ABILITY, USE_MODE};

        let bits = self.tactic_target_bits(target);
        let items_available = !self.tactic_items(target).is_empty();
        let abilities_available = !self.tactic_abilities(creature, base).is_empty();
        let modes_available = !self
            .published_list(&tactic_option_name("Modal", creature))
            .is_empty();
        self.tactic_rows(TABLE_TACTICS_COMMAND_TYPES, |row| {
            row.int("FollowerAI") != 0
                && row.int("ValidForTarget") & bits != 0
                && match row.int("UseType") {
                    0 => true,
                    USE_ABILITY if row.int("UseItem") != 0 => items_available,
                    USE_ABILITY => abilities_available,
                    USE_MODE => modes_available,
                    _ => false,
                }
        })
    }

    /// Return the arrays a `ListTactic*` fscommand writes. Targets and conditions also return object IDs.
    pub fn tactic_list(&self, query: &str, argument: &str) -> Vec<(String, Vec<HostValue>)> {
        let words: Vec<&str> = argument.split_whitespace().collect();
        let word = |i: usize| {
            words
                .get(i)
                .and_then(|w| w.parse::<i32>().ok())
                .unwrap_or(0)
        };
        let creature = words
            .first()
            .and_then(|w| w.parse::<u32>().ok())
            .unwrap_or(0);
        let number = |list: Vec<i32>| -> Vec<HostValue> {
            list.into_iter()
                .map(|n| HostValue::Number(f64::from(n)))
                .collect()
        };
        let one = |list: Vec<HostValue>| vec![("_root.fsc_retval".to_string(), list)];
        let pairs = |options: Vec<(i32, i32)>| {
            let (ids, objects) = options.into_iter().unzip();
            vec![
                ("_root.fsc_retval".to_string(), number(ids)),
                ("_root.fsc_retval2".to_string(), number(objects)),
            ]
        };
        match query {
            "ListTacticTargets" => {
                let followers = self.tactic_followers();
                let editing_hero = matches!(
                    self.values.get(crate::screens_backend::tactics::HERO),
                    Some(HostValue::Number(hero)) if *hero == f64::from(creature)
                );
                let mut options = Vec::new();
                if let Some(sheet) = self
                    .twodas
                    .as_ref()
                    .and_then(|t| t.sheet(TABLE_TACTICS_TARGET_TYPES))
                {
                    for row in (0..sheet.row_count()).filter_map(|index| sheet.row(index)) {
                        let target = row.int("ID");
                        if row.int("FollowerAI") == 0
                            || (target == 5 && editing_hero)
                            || self.tactic_actions(creature, target, 0).is_empty()
                        {
                            continue;
                        }
                        if row.int("GeneratePerFollower") == 0 {
                            options.push((target, -1));
                        } else {
                            options.extend(
                                followers
                                    .iter()
                                    .copied()
                                    .filter(|&follower| follower as u32 != creature)
                                    .map(|follower| (target, follower)),
                            );
                        }
                    }
                }
                pairs(options)
            }
            "ListTacticBaseConditions" => {
                let target = word(0);
                let bits = self.tactic_target_bits(target);
                let followers = self.tactic_followers();
                let bases = self.tactic_rows(TABLE_TACTICS_BASE_CONDITIONS, |row| {
                    row.int("ValidForTarget") & bits != 0
                        && row.int("FollowerAI") != 0
                        && !self
                            .tactic_conditions(row.int("ID"), target, &followers)
                            .is_empty()
                });
                one(number(bases))
            }
            "ListTacticConditions" => {
                pairs(self.tactic_conditions(word(0), word(1), &self.tactic_followers()))
            }
            "ListTacticActions" => one(number(self.tactic_actions(creature, word(1), word(2)))),
            "ListTacticAbilities" => one(self.tactic_abilities(creature, word(2))),
            "ListTacticModalAbilities" => {
                one(self.published_list(&tactic_option_name("Modal", creature)))
            }
            "ListTacticItems" => one(self.tactic_items(word(0))),
            _ => Vec::new(),
        }
    }
}

/// Split at the first space: the first word, and the rest.
fn split_first(text: &str) -> (&str, &str) {
    text.split_once(' ').unwrap_or((text, ""))
}

/// A value as a string, the way the scripts see it.
fn host_string(value: &HostValue) -> String {
    match value {
        HostValue::Undefined => "undefined".to_string(),
        HostValue::Null => "null".to_string(),
        HostValue::Boolean(b) => b.to_string(),
        HostValue::Number(n) => number_to_string(*n, 10),
        HostValue::String(s) => s.to_string(),
        HostValue::Clip(_) | HostValue::Object(_) => "[object]".to_string(),
    }
}

impl ExternalHandler for GuiBackend {
    fn fscommand(&mut self, command: &str, argument: &str) -> HostValue {
        self.command(command, argument)
    }

    fn external_call(&mut self, name: &str, args: &[HostValue]) -> HostValue {
        self.call(name, args)
    }

    fn take_root_arrays(&mut self) -> Vec<(String, Vec<HostValue>)> {
        std::mem::take(&mut self.root_arrays)
    }

    fn trace(&mut self, message: &str) {
        self.note_unknown(format!("trace {message}"));
    }

    fn frame_calls(&mut self) -> Vec<FrameCall> {
        let calls = self.observers.pending(&self.values);
        if std::env::var_os("ORIGINS_GUI_LOG").is_some() {
            for call in &calls {
                eprintln!("gui observer call: {} {:?}", call.name, call.args);
            }
        }
        calls
    }

    fn image_size(&mut self, name: &str) -> Option<(u32, u32)> {
        GuiBackend::image_size(self, name)
    }
}

/// A backend shared between the game and the movie's handler, so the game can read its log.
#[derive(Clone)]
pub struct SharedGui(pub Rc<RefCell<GuiBackend>>);

impl ExternalHandler for SharedGui {
    fn fscommand(&mut self, command: &str, argument: &str) -> HostValue {
        self.0.borrow_mut().command(command, argument)
    }

    fn external_call(&mut self, name: &str, args: &[HostValue]) -> HostValue {
        self.0.borrow_mut().call(name, args)
    }

    fn take_root_arrays(&mut self) -> Vec<(String, Vec<HostValue>)> {
        self.0.borrow_mut().take_root_arrays()
    }

    fn trace(&mut self, message: &str) {
        self.0.borrow_mut().trace(message);
    }

    fn frame_calls(&mut self) -> Vec<FrameCall> {
        self.0.borrow_mut().frame_calls()
    }

    fn image_size(&mut self, name: &str) -> Option<(u32, u32)> {
        self.0.borrow().image_size(name)
    }
}

/// Tell the GUI scripts that they run inside the game, as the C++ `GUIBackend::startScene` does.
pub fn start_scene(player: &mut Player) {
    // The movie's design size. `GUISystem.StartSceneFromFlash` (the stand-alone start) records it as
    // `_root.OriginalStageWidth` and `Height`, and the game-run start (`StartSceneFromGame`) does not: the safe
    // zone (`SceneManager.SetSafeZone`) and the aligned layouts read them, and without them the zone's x and y are
    // NaN, so no tooltip was ever pulled in from the window's edge (pass 224). The engine has them set before the
    // scene starts.
    let (width, height) = player.stage_size();
    let vm = player.vm();
    for (name, value) in [
        ("OriginalStageWidth", width),
        ("OriginalStageHeight", height),
    ] {
        let value = Value::Number(f64::from(value));
        let _ = vm.set_global(name, value.clone());
        let _ = vm.set_variable(name, value);
    }
    // Scripts that are missing are not an error: a movie without the GUI system just ignores it
    let _ = player.vm().call_global("GUISystem.StartSceneFromGame", &[]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui_options::SCREEN_RESOLUTIONS;

    /// A table of two rows, with the StrRef column the difficulty table has.
    struct OneSheet(Rc<Table>);

    impl TwoDaLookup for OneSheet {
        fn sheet(&self, id: i32) -> Option<Rc<Table>> {
            (id == 211).then(|| Rc::clone(&self.0))
        }
    }

    struct TacticSheets(Vec<(i32, Rc<Table>)>);

    impl TwoDaLookup for TacticSheets {
        fn sheet(&self, id: i32) -> Option<Rc<Table>> {
            self.0
                .iter()
                .find(|(key, _)| *key == id)
                .map(|(_, table)| Rc::clone(table))
        }
    }

    /// Records the UI sounds a screen plays.
    struct Sounds(Rc<RefCell<Vec<(i32, String)>>>);

    impl GameCallbacks for Sounds {
        fn play_gui_sound(&mut self, sound_type: i32, event: &str) {
            self.0.borrow_mut().push((sound_type, event.to_string()));
        }
        fn stop_gui_sound(&mut self, sound_type: i32) {
            self.0.borrow_mut().push((-sound_type, "stop".into()));
        }
    }

    /// `CreatureCanUseItem` answers from the published pair, and 1 (usable) for a pair nothing was published for.
    #[test]
    fn creature_can_use_item_reads_the_published_answer() {
        let mut backend = GuiBackend::new(Box::new(Sounds(Rc::default())));
        backend.set_value("Query.CreatureCanUseItem.5.9", HostValue::Number(0.0));
        assert_eq!(
            backend.command("CreatureCanUseItem", "5 9"),
            HostValue::Number(0.0)
        );
        assert_eq!(
            backend.command("CreatureCanUseItem", "5 10"),
            HostValue::Number(1.0)
        );
    }

    /// `AbilityExists` answers from the published id, and true for one nothing was published for.
    #[test]
    fn ability_exists_reads_the_published_answer() {
        let mut backend = GuiBackend::new(Box::new(Sounds(Rc::default())));
        backend.set_value("Query.AbilityExists.410000", HostValue::Boolean(false));
        let ask = |backend: &mut GuiBackend, id: f64| {
            backend.call("AbilityExists", &[HostValue::Number(id)])
        };
        assert_eq!(ask(&mut backend, 410000.0), HostValue::Boolean(false));
        assert_eq!(ask(&mut backend, 100041.0), HostValue::Boolean(true));
    }

    #[test]
    fn the_creations_exit_button_leaves_for_the_start_menu() {
        #[derive(Default)]
        struct Exits(Rc<RefCell<u32>>);
        impl GameCallbacks for Exits {
            fn exit_to_start_menu(&mut self) {
                *self.0.borrow_mut() += 1;
            }
        }
        let exits = Rc::new(RefCell::new(0));
        let mut backend = GuiBackend::new(Box::new(Exits(Rc::clone(&exits))));
        backend.send_message("GameModeController.ExitToStartMenu", &[]);
        backend.send_message("GameModeController.ExitToStartMenuMessage", &[]);
        assert_eq!(*exits.borrow(), 2);
    }

    #[test]
    fn a_screens_hide_message_closes_the_top_screen() {
        #[derive(Default)]
        struct Hides(Rc<RefCell<u32>>);
        impl GameCallbacks for Hides {
            fn hide_screen(&mut self) {
                *self.0.borrow_mut() += 1;
            }
        }
        let hidden = Rc::new(RefCell::new(0));
        let mut backend = GuiBackend::new(Box::new(Hides(Rc::clone(&hidden))));
        backend.send_message("GUI.HideGUIScreen", &["ItemExamine".to_string()]);
        backend.send_message("GUI.HideGUIScreen", &["NewGame".to_string()]);
        assert_eq!(*hidden.borrow(), 2);
    }

    #[test]
    fn the_movies_rollover_cursor_is_kept() {
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        assert_eq!(backend.cursor(), "");
        assert_eq!(backend.command("SetCursor", "ibeam"), HostValue::Undefined);
        assert_eq!(backend.cursor(), "ibeam");
    }

    /// `StopGUISound<type>` ends the voices of that type, the type joined to the name as in `PlayGUISound`.
    #[test]
    fn a_stopped_ui_sound_names_its_type() {
        let played = Rc::new(RefCell::new(Vec::new()));
        let mut backend = GuiBackend::new(Box::new(Sounds(Rc::clone(&played))));
        backend.command("StopGUISound7", " ");
        backend.command("StopGUISound", "9 x");
        assert_eq!(
            *played.borrow(),
            vec![(-7, "stop".to_string()), (-9, "stop".to_string())]
        );
    }

    #[test]
    fn ui_sounds_take_their_type_from_the_command_or_the_argument() {
        let played = Rc::new(RefCell::new(Vec::new()));
        let mut backend = GuiBackend::new(Box::new(Sounds(Rc::clone(&played))));
        // The movies join the type to the name: "PlayGUISound<type> <event>"
        backend.command("PlayGUISound1", " ");
        backend.command("PlayGUISound", "2 glo_gui_event");
        backend.command("PlayGUISound3", "");
        backend.command("PlayGUISound1 ev", "");
        assert_eq!(
            *played.borrow(),
            vec![
                (1, String::new()),
                (2, "glo_gui_event".to_string()),
                (3, String::new()),
                (1, "ev".to_string()),
            ]
        );
    }

    #[test]
    fn the_record_rounds_half_values_up_at_zero_precision() {
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        for (argument, expected) in [("0 52.5", "53"), ("0 8.5", "9"), ("1 -6.5", "-6.5")] {
            assert_eq!(
                backend.command("FormatFloat", argument),
                HostValue::String(expected.into())
            );
        }
    }

    /// A table of id `id`, whatever the id asked for (the ability table of the tactics picker is id 1).
    struct SheetAt(i32, Rc<Table>);

    impl TwoDaLookup for SheetAt {
        fn sheet(&self, id: i32) -> Option<Rc<Table>> {
            (id == self.0).then(|| Rc::clone(&self.1))
        }
    }

    #[test]
    fn m2da_values_are_the_named_cell_of_the_row_with_that_id() {
        // The abilities table's shape: rows are looked up by ID, columns by the hashes the movies send
        let text = b"2DA V2.0\n\n     ID Label NameStrRef Icon\n0 603 Blade 371126 i_blade\n1 3044 Heal 398111 i_heal\n";
        let table = Table::parse(text).unwrap();
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        backend.set_twodas(Rc::new(SheetAt(1, Rc::new(table))));

        // NameStrRef (846460685) is a number, Label (3030163814) and Icon (3168647281) are text
        let mut value = |command: &str, argument: &str| backend.command(command, argument);
        assert_eq!(
            value("GetM2DAValue", "1 603 846460685"),
            HostValue::Number(371126.0)
        );
        assert_eq!(
            value("GetM2DAValue", "1 3044 3168647281"),
            HostValue::String("i_heal".into())
        );
        assert_eq!(
            value("GetM2DAValue", "1 3044 3030163814"),
            HostValue::String("Heal".into())
        );
        // A row that is not there, a table that is not there, or a header that is not one: ""
        assert_eq!(
            value("GetM2DAValue", "1 999 846460685"),
            HostValue::String("".into())
        );
        assert_eq!(
            value("GetM2DAValue", "2 603 846460685"),
            HostValue::String("".into())
        );
        assert_eq!(
            value("GetM2DAValue", "1 603 7"),
            HostValue::String("".into())
        );
        // By index: the row's position, the column's index
        assert_eq!(
            value("GetM2DAValueByIndex", "1 1 3"),
            HostValue::String("i_heal".into())
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn m2da_values_read_the_installed_ability_table() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        backend.set_twodas(Rc::new(GameTwoDas::new(std::sync::Arc::new(rm), &names)));
        // Ability 603 (the tactics picker's "Use ability" list starts with it): a name string reference and a label
        let name = backend.command("GetM2DAValue", "1 603 846460685");
        assert!(
            matches!(name, HostValue::Number(n) if n > 0.0),
            "NameStrRef of ability 603: {name:?}"
        );
        let label = backend.command("GetM2DAValue", "1 603 3030163814");
        assert!(
            matches!(&label, HostValue::String(s) if !s.is_empty()),
            "Label of ability 603: {label:?}"
        );
    }

    /// Pass 741: the condition picker offers a follower only the base conditions it reads (`FollowerAI` 1); the rows of 0 are
    /// the enemy AI's, and a cut row stays out.
    #[test]
    fn the_base_condition_picker_offers_the_follower_ai_rows_only() {
        let bases = b"2DA V2.0\n\n     ID Label ValidForTarget FollowerAI\n0    1 Status 3 1\n1    2 Hated 3 0\n2    3 CUT 3 0\n3    4 Range 2 1\n4    5 Empty 2 1\n";
        let targets = b"2DA V2.0\n\n     ID Label Type\n0    7 Enemy 2\n";
        let conditions = b"2DA V2.0\n\n ID ConditionBase FollowerAI GeneratePerFollower\n0 10 1 1 0\n1 20 4 1 0\n";
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        backend.set_twodas(Rc::new(TacticSheets(vec![
            (
                TABLE_TACTICS_BASE_CONDITIONS,
                Rc::new(Table::parse(bases).unwrap()),
            ),
            (
                TABLE_TACTICS_TARGET_TYPES,
                Rc::new(Table::parse(targets).unwrap()),
            ),
            (
                TABLE_TACTICS_CONDITIONS,
                Rc::new(Table::parse(conditions).unwrap()),
            ),
        ])));
        let listed = backend.tactic_list("ListTacticBaseConditions", "7");
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].1,
            [HostValue::Number(1.0), HostValue::Number(4.0)]
        );
    }

    #[test]
    fn the_condition_picker_filters_self_and_expands_named_followers() {
        let rows = b"2DA V2.0\n\n ID ConditionBase FollowerAI ShowOnSelf GeneratePerFollower\n\
            0 10 3 1 1 0\n\
            1 11 3 0 1 0\n\
            2 12 3 1 0 0\n\
            3 13 3 1 1 1\n\
            4 14 4 1 1 0\n";
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        backend.set_twodas(Rc::new(TacticSheets(vec![(
            TABLE_TACTICS_CONDITIONS,
            Rc::new(Table::parse(rows).unwrap()),
        )])));
        let followers = crate::screens_backend::tactics::FOLLOWERS;
        backend.set_value(&format!("{followers}.Count"), HostValue::Number(2.0));
        backend.set_value(&format!("{followers}.0"), HostValue::Number(172.0));
        backend.set_value(&format!("{followers}.1"), HostValue::Number(613.0));

        let numbers = |values: &[f64]| {
            values
                .iter()
                .copied()
                .map(HostValue::Number)
                .collect::<Vec<_>>()
        };
        let self_rows = backend.tactic_list("ListTacticConditions", "3 1");
        assert_eq!(self_rows[0].1, numbers(&[10.0, 13.0, 13.0]));
        assert_eq!(self_rows[1].1, numbers(&[-1.0, 172.0, 613.0]));
        let ally_rows = backend.tactic_list("ListTacticConditions", "3 2");
        assert_eq!(ally_rows[0].1, numbers(&[10.0, 12.0, 13.0, 13.0]));
        assert_eq!(ally_rows[1].1, numbers(&[-1.0, -1.0, 172.0, 613.0]));
    }

    #[test]
    fn the_action_picker_requires_a_matching_item_or_ability() {
        let sheet = |bytes: &[u8]| Rc::new(Table::parse(bytes).unwrap());
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        backend.set_twodas(Rc::new(TacticSheets(vec![
            (1, sheet(b"2DA V2.0\n\n ID AOE_Type\n0 20 0\n1 21 1\n")),
            (TABLE_TACTICS_TARGET_TYPES, sheet(b"2DA V2.0\n\n ID Type FollowerAI GeneratePerFollower\n0 1 1 1 0\n1 3 4 1 0\n2 5 16 1 0\n3 6 32 1 1\n")),
            (TABLE_TACTICS_BASE_CONDITIONS, sheet(b"2DA V2.0\n\n ID FilterAOE\n0 31 1\n")),
            (TABLE_TACTICS_COMMAND_TYPES, sheet(b"2DA V2.0\n\n ID ValidForTarget FollowerAI UseType UseItem\n0 3 53 1 0 0\n1 4 5 1 4 0\n2 5 5 1 2 0\n3 7 5 1 4 1\n")),
        ])));
        let set_list = |backend: &mut GuiBackend, name: &str, entries: &[f64]| {
            backend.set_value(
                &format!("{name}.Count"),
                HostValue::Number(entries.len() as f64),
            );
            for (index, &entry) in entries.iter().enumerate() {
                backend.set_value(&format!("{name}.{index}"), HostValue::Number(entry));
            }
        };
        set_list(
            &mut backend,
            &tactic_option_name("Abilities", 172),
            &[20.0, 21.0],
        );
        let items = tactic_option_name("Items", 1);
        set_list(&mut backend, &items, &[290.0]);
        set_list(
            &mut backend,
            crate::screens_backend::tactics::FOLLOWERS,
            &[172.0, 613.0],
        );
        backend.set_value(
            crate::screens_backend::tactics::HERO,
            HostValue::Number(121.0),
        );

        let numbers = |values: &[f64]| {
            values
                .iter()
                .copied()
                .map(HostValue::Number)
                .collect::<Vec<_>>()
        };
        let targets = backend.tactic_list("ListTacticTargets", "172");
        assert_eq!(targets[0].1, numbers(&[1.0, 3.0, 5.0, 6.0]));
        assert_eq!(targets[1].1, numbers(&[-1.0, -1.0, -1.0, 613.0]));
        let hero_targets = backend.tactic_list("ListTacticTargets", "121");
        assert_eq!(hero_targets[0].1, numbers(&[1.0, 3.0, 6.0, 6.0]));
        assert_eq!(
            backend.tactic_list("ListTacticActions", "172 1 0")[0].1,
            numbers(&[3.0, 4.0, 7.0])
        );
        assert_eq!(
            backend.tactic_list("ListTacticActions", "172 3 31")[0].1,
            numbers(&[3.0, 4.0])
        );
        assert_eq!(
            backend.tactic_list("ListTacticAbilities", "172 3 31")[0].1,
            numbers(&[21.0])
        );
        assert_eq!(
            backend.tactic_list("ListTacticItems", "1")[0].1,
            numbers(&[290.0])
        );
        assert!(backend.tactic_list("ListTacticItems", "3")[0].1.is_empty());

        set_list(&mut backend, &items, &[]);
        assert_eq!(
            backend.tactic_list("ListTacticActions", "172 1 0")[0].1,
            numbers(&[3.0, 4.0])
        );
    }

    #[test]
    fn two_da_commands_read_the_sheet() {
        let text = b"2DA V2.0\n\n     StrRef DescStrRef\n0    371126 398111\n1    371127 398112\n";
        let table = Table::parse(text).unwrap();
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        backend.set_twodas(Rc::new(OneSheet(Rc::new(table))));

        assert_eq!(
            backend.command("GetNum2DARows", "211"),
            HostValue::Number(2.0)
        );
        assert_eq!(
            backend.command("GetNum2DARows", "212"),
            HostValue::Number(0.0)
        );
        // The HASH_STRREF of the movies, which is the StrRef header
        let hash = "211 1 1080246718";
        assert_eq!(
            backend.command("Get2DAValueByRowIndexColumnHash", hash),
            HostValue::String("371127".into())
        );
        assert_eq!(
            backend.command("Get2DAValue", "211 0 0"),
            HostValue::String("371126".into())
        );
        assert_eq!(
            backend.command("Get2DAValueByRowIndexColumnName", "211 1 DescStrRef"),
            HostValue::String("398112".into())
        );
        assert_eq!(
            backend.command("Get2DAValue", "211 5 0"),
            HostValue::String("".into())
        );
    }

    /// A table whose rows have IDs that are not their indexes, as `background_defaults` has.
    struct Defaults(Rc<Table>);

    impl TwoDaLookup for Defaults {
        fn sheet(&self, id: i32) -> Option<Rc<Table>> {
            (id == 7).then(|| Rc::clone(&self.0))
        }
    }

    #[test]
    fn get_2da_value_names_the_row_by_its_id() {
        let text = b"2DA V2.0\n\n  ID Label StartArea\n0 3105 Noble bhn100ar_castle_cousland\n1 3204 Mage bhm500ar_tower_harrowing\n";
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        backend.set_twodas(Rc::new(Defaults(Rc::new(Table::parse(text).unwrap()))));
        // Get2DAValue and Get2DAValueByColumnName take the ID (chargen.gfx passes race * 1000 + ...)
        let by_id = backend.command("Get2DAValueByColumnName", "7 3204 StartArea");
        assert_eq!(by_id, HostValue::String("bhm500ar_tower_harrowing".into()));
        // The RowIndex commands take the index
        let by_index = backend.command("Get2DAValueByRowIndexColumnName", "7 0 StartArea");
        assert_eq!(
            by_index,
            HostValue::String("bhn100ar_castle_cousland".into())
        );
        // A number that is not a known header hash is a column index
        let cell = backend.command("Get2DAValue", "7 3105 2");
        assert_eq!(cell, HostValue::String("bhn100ar_castle_cousland".into()));
    }

    #[test]
    fn module_names_are_what_the_game_sets() {
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        assert_eq!(backend.call("GetCurrentModuleName", &[]), HostValue::Null);
        backend.set_value(
            "Client.CurrentModuleName",
            HostValue::String("single player".into()),
        );
        backend.set_value(
            "Client.MainModuleName.1",
            HostValue::String("Awakening".into()),
        );
        assert_eq!(
            backend.call("GetCurrentModuleName", &[]),
            HostValue::String("single player".into())
        );
        assert_eq!(
            backend.call("GetMainModuleName", &[HostValue::Number(1.0)]),
            HostValue::String("Awakening".into())
        );
    }

    #[test]
    fn list_members_are_counted_and_read() {
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        assert_eq!(
            backend.command("GetNumMembers", "ClientOptions.ScreenResList"),
            HostValue::Number(SCREEN_RESOLUTIONS.len() as f64)
        );
        assert_eq!(
            backend.value("ClientOptions.ScreenResList.1"),
            HostValue::String("1024 x 768".into())
        );
        assert_eq!(
            backend.command("GetNumMembers", "ClientOptions.Missing"),
            HostValue::Number(0.0)
        );
    }

    #[test]
    fn a_structure_token_notifies_when_a_member_changes() {
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        assert_eq!(backend.notify_value("GUI.SelectedChar"), HostValue::Null);
        backend.set_value("GUI.SelectedChar.Name", HostValue::String("Ser".into()));
        let first = backend.notify_value("GUI.SelectedChar");
        assert_ne!(first, HostValue::Null, "a member was set");
        // The same value again is no change; a new value is
        backend.set_value("GUI.SelectedChar.Name", HostValue::String("Ser".into()));
        assert_eq!(backend.notify_value("GUI.SelectedChar"), first);
        backend.set_value("GUI.SelectedChar.Name", HostValue::String("Dame".into()));
        assert_ne!(backend.notify_value("GUI.SelectedChar"), first);
        // The member's own token is its value, and the prefix up the tree changes too
        assert_eq!(
            backend.notify_value("GUI.SelectedChar.Name"),
            HostValue::String("Dame".into())
        );
        assert_ne!(backend.notify_value("GUI"), HostValue::Null);
        // GetValue still reads a structure token as unset
        assert_eq!(backend.value("GUI.SelectedChar"), HostValue::Null);
    }

    #[test]
    fn ability_row_observers_see_changes_to_the_display_state() {
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        let row = "CharGenCreature.Stats.TalentChains.0";
        backend.set_value(row, HostValue::Undefined);
        backend.set_value(&format!("{row}.DisplayState"), HostValue::Number(2.0));
        let available = backend.notify_value(row);
        backend.set_value(&format!("{row}.DisplayState"), HostValue::Number(1.0));
        assert_ne!(backend.notify_value(row), available);
        assert_eq!(backend.list_length("CharGenCreature.Stats.TalentChains"), 1);
    }

    #[test]
    fn removed_list_members_are_no_longer_counted() {
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        for i in 0..3 {
            backend.set_value(
                &format!("Conversation.Responses.{i}"),
                HostValue::String("x".into()),
            );
        }
        backend.remove_value("Conversation.Responses.2");
        assert_eq!(
            backend.command("GetNumMembers", "Conversation.Responses"),
            HostValue::Number(2.0)
        );
        assert_eq!(backend.value("Conversation.Responses.2"), HostValue::Null);
        backend.remove_value("Conversation.Responses.0");
        assert_eq!(
            backend.command("GetNumMembers", "Conversation.Responses"),
            HostValue::Number(0.0)
        );
    }

    #[test]
    fn the_message_log_is_bounded_and_keeps_its_indexes() {
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        for n in 0..10_000 {
            backend.send_message("Movie.Ping", &[n.to_string()]);
        }
        // Every message ever received is counted, and only the most recent ones are kept
        assert_eq!(backend.message_count(), 10_000);
        assert_eq!(backend.messages().len(), MAX_MESSAGES);
        // A consumer's index (the count it saw last) still names the messages after it
        let fresh = backend.messages_from(9_998);
        assert_eq!(fresh.len(), 2);
        assert_eq!(fresh[0].args, vec!["9998".to_string()]);
        // An index from before the dropped ones gives the whole kept log, not a panic
        assert_eq!(backend.messages_from(0).len(), MAX_MESSAGES);
        assert!(backend.messages_from(10_000).is_empty());
    }
}
