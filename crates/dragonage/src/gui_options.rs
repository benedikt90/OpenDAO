//! The Options screen's values: the `ClientOptions.*` attributes it reads with GetValue, the token
//! observers it registers for each control, and the setters it sends back.
//!
//! The protocol, from the movie's bytecode (`TokenManager` in `optionsmenu.gfx`):
//! - A control calls `TokenManager.AddTokenObserverFunc(label, token, callback)`. That asks the
//!   host, with `ExternalInterface.call("AddTokenObserver", label, "", token)`, for an observer id,
//!   and stores `callback` under that id in `TokenManager.cm_mapCallbacks`.
//! - The host pushes a value by calling `cm_mapCallbacks[id](value)`. The engine does this in
//!   batches (`TokenManager.PerformBatchTokenReplacements`). The backend queues one call per
//!   observer whose value changed, and the player runs them after the frame ([`FrameCall`]).
//! - A change made in the screen arrives as `SendMessage "ClientOptions.SetClientOptionMessage
//!   <name> <value>"`, where `<name>` has no `ClientOptions.` prefix. The attribute is
//!   `ClientOptions.<name>`, which the observers and GetValue read.
//!
//! The defaults are not from the install (it has no options data file). They are the values a
//! new game starts with, chosen by hand, and each one is a number: booleans are 0 or 1, sliders
//! are fractions, and pickers are list indexes.

use crate::det::HashMap;
use flash::avm::{FrameCall, HostValue};

use crate::guibackend::GuiBackend;

pub fn installed_special_move_floaties(root: Option<&std::path::Path>) -> bool {
    crate::ini::GameIni::from_install(root).special_move_floaties()
}

/// The prefix of every option attribute.
pub const PREFIX: &str = "ClientOptions.";

/// The option attributes and their defaults, without the `ClientOptions.` prefix.
pub const DEFAULTS: &[(&str, f64)] = &[
    // Gameplay
    ("GameOptions.ShowGore", 1.0),
    ("GameOptions.ShowTutorials", 1.0),
    ("GameOptions.ShowPartyDamageNumbers", 1.0),
    ("GameOptions.ShowHostileDamageNumbers", 1.0),
    ("GameOptions.AutoPauseCombat", 0.0),
    ("GameOptions.AutoSave", 1.0),
    ("GameOptions.ShowSpecialMoveFloaties", 1.0),
    ("GameOptions.LootShimmer", 1.0),
    ("GameOptions.PlotAssist", 1.0),
    ("GameOptions.DifficultyLevel", 1.0),
    // 0: the Whisky user's saved `Documents/BioWare/Dragon Age/Settings/DragonAge.ini` (IniVersion=1040, written by the game;
    // every other `[GameOptions]` value there is this table's) holds `SubtitlesLevel=0`; the exe's own default is not decoded.
    ("GameOptions.SubtitlesLevel", 0.0),
    ("GameOptions.RevealPlotHelp", 1.0),
    // Controls
    // The sliders run over the range the movie gives them (`OptionsUtils.MakeSliderInit(name, label, tooltip, min, max)`
    // in `optionsmenu.gfx`), not over 0 to 1: the mouse look from 0 to 2.5, the zoom from 1 to 3, and the volumes
    // from 0 to 10. The values are those of the install's DragonAge.ini (MouseSensitivity=1, MouseZoomSensitivity=2,
    // the volumes 10); a fraction put the thumb at the wrong place for its label.
    ("ControlOptions.MouseSensitivity", 1.0),
    ("ControlOptions.MouseZoomSensitivity", 2.0),
    ("ControlOptions.InvertXAxis", 0.0),
    ("ControlOptions.InvertYAxis", 0.0),
    ("ControlOptions.SwapMouseButtons", 0.0),
    // Audio
    ("AudioOptions.SFXDisabled", 0.0),
    ("AudioOptions.MusicDisabled", 0.0),
    ("AudioOptions.DialogDisabled", 0.0),
    ("AudioOptions.UseStereoSound", 0.0),
    ("AudioOptions.SoundFXVolume", 10.0),
    ("AudioOptions.DialogVolume", 10.0),
    ("AudioOptions.MusicVolume", 10.0),
    // Video
    ("VideoOptions.FullScreen", 0.0),
    // Index into SCREEN_RESOLUTIONS: 1024 x 768, the window's size
    ("ScreenResIndex", 1.0),
    // The exe's fresh-profile defaults (the registration `0x5e7dd0`, pass 796): UseVSync 0, Gamma 0.5, TexturePack 1,
    // EnableFrameBufferEffects 1, GraphicsDetailLevel 3, ForceLowSettings 0. The Whisky user's saved ini holds 0 / 0 / 1
    // for the pack, the effects and the detail; a saved value (the ini, the config file) wins here as it does in the exe.
    // The full screen default is NOT the exe's (1): a fresh profile starts windowed on this Mac.
    ("VideoOptions.UseVSync", 0.0),
    ("VideoOptions.Gamma", 0.5),
    ("VideoOptions.TexturePack", 1.0),
    ("VideoOptions.ForceLowSettings", 0.0),
    ("VideoOptions.GraphicsDetailLevel", 3.0),
    ("VideoOptions.EnableFrameBufferEffects", 1.0),
    // The ini keys the exe registers that the Options screen has no control for (pass 796): their defaults are the exe's
    ("VideoOptions.EnableShadows", 1.0),
    ("VideoOptions.UseTrilinearFiltering", 0.0),
    ("VideoOptions.AnisotropicFilteringLevel", 0.0),
    ("VideoOptions.DisableAspectRatioCorrection", 0.0),
    ("VideoOptions.RefreshRate", 60.0),
    ("Movies.DisableIntroMovies", 0.0),
    // Index 2 of ANTIALIAS_LEVELS: 4x, what the window renders with when no choice was saved (`viewer::gpu`'s 4x MSAA).
    // It was 0 (Off), so the Video tab said Off while the view was 4x, and the movie sent AntialiasIndex 0 back when
    // the tab opened, which an OK then saved (pass 710).
    ("AntialiasIndex", 2.0),
    // Online
    ("OnlineOptions.EnableOnlineTelemetry", 0.0),
    ("OnlineOptions.AutoDownloadOldEntitlements", 0.0),
    ("OnlineOptions.AutoScreenshots", 0.0),
    ("OnlineOptions.AutoScreenshotsNotification", 0.0),
    ("OnlineOptions.AutoUploadScreenshot", 0.0),
    ("OnlineOptions.AutoUploadProfile", 0.0),
];

/// The resolutions the Video tab offers, as the members of `ClientOptions.ScreenResList`. The
/// install has no list, so these are common desktop sizes; the C++ list was not checked (NOTES).
pub const SCREEN_RESOLUTIONS: &[&str] = &[
    "800 x 600",
    "1024 x 768",
    "1280 x 720",
    "1280 x 800",
    "1280 x 1024",
    "1366 x 768",
    "1440 x 900",
    "1600 x 900",
    "1680 x 1050",
    "1920 x 1080",
    "1920 x 1200",
];

/// The window size of a `ScreenResIndex` value: the entry of [`SCREEN_RESOLUTIONS`] ("1280 x 720" is 1280 and 720).
/// None for an index the list does not have.
pub fn resolution_size(index: usize) -> Option<(u32, u32)> {
    let (width, height) = SCREEN_RESOLUTIONS.get(index)?.split_once(" x ")?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

/// The anti-aliasing levels the Video tab offers, as the members of `ClientOptions.AntialiasList`: the multisample
/// counts, 0 for off. They are NUMBERS: the movie's `OptionsUtils.SliderPickerLabelsChanged` shows `LOC_OFF` for a
/// value equal to 0 and `StringUtils.ReplaceArgs(value, LOC_ANTIALIASING_ENTRY)` ("<arg1/>x") for the rest (pass 696:
/// the strings "Off", "2x" ... the port fed before made a blank label). The count of levels is not checked against
/// the C++ (NOTES).
pub const ANTIALIAS_LEVELS: &[i32] = &[0, 2, 4, 8];

/// The multisample count of an `AntialiasIndex` value: the level's count (off is 1, "4x" is 4). None for an index the
/// list does not have. The renderer lowers a count the device does not support (`Renderer::new_msaa`).
pub fn antialias_samples(index: usize) -> Option<u32> {
    let count = *ANTIALIAS_LEVELS.get(index)?;
    Some((count as u32).max(1))
}

/// Shift and Ctrl: the modifier bits `FUN_006e9510` passes with a key (0x100000 and 0x200000).
/// The last quickslot whose key label `apply_key_bindings` sets (the quickbar's slots run to 40).
const QUICKSLOT_LABELS_TO: u32 = 40;

pub const SHIFT: u32 = 0x100000;
pub const CTRL: u32 = 0x200000;

/// An input a key binding uses: a keyboard key, its DirectInput code and modifier bits, or a mouse
/// code (the codes `FUN_00880590` registers, which take no modifiers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Key(u32, u32),
    Mouse(u32),
}

/// One row of the Controls tab: the movie's label, the talk string of its description, and the
/// primary and secondary inputs. The inputs are the defaults `FUN_006e9510` registers (see NOTES).
#[derive(Debug, Clone, Copy)]
pub struct KeyBinding {
    pub label: &'static str,
    pub description: Option<u32>,
    pub primary: Option<Input>,
    pub secondary: Option<Input>,
}

/// The name of each key code the rows use: the talk string of its name (the inputmap names in
/// `core_en-us.tlk`), and the English name for when there is no talk table.
const KEY_NAMES: &[(u32, u32, &str)] = &[
    (0x1, 369332, "Esc"),
    (0x2, 369298, "1"),
    (0x3, 369299, "2"),
    (0x4, 369300, "3"),
    (0x5, 369301, "4"),
    (0x6, 369302, "5"),
    (0x7, 369303, "6"),
    (0x8, 369304, "7"),
    (0x9, 369305, "8"),
    (0xa, 369306, "9"),
    (0xb, 369297, "0"),
    (0xd, 369331, "="),
    (0xf, 369420, "Tab"),
    (0x10, 369401, "Q"),
    (0x11, 369428, "W"),
    (0x12, 369329, "E"),
    (0x17, 369353, "I"),
    (0x19, 369394, "P"),
    (0x1e, 369307, "A"),
    (0x1f, 369410, "S"),
    (0x20, 369324, "D"),
    (0x23, 369351, "H"),
    (0x24, 369355, "J"),
    (0x25, 369356, "K"),
    (0x2b, 369317, "\\"),
    (0x2e, 369318, "C"),
    (0x2f, 369425, "V"),
    (0x31, 369374, "N"),
    (0x32, 369366, "M"),
    (0x35, 369413, "/"),
    (0x39, 369415, "Space"),
    (0x3b, 369334, "F1"),
    (0x3c, 369335, "F2"),
    (0x3d, 369336, "F3"),
    (0x3e, 369337, "F4"),
    (0x3f, 369338, "F5"),
    (0x43, 369342, "F9"),
    (0xb5, 369327, "Numpad /"),
    (0xb7, 369418, "Print Screen"),
    (0xc8, 369424, "Up"),
    (0xc9, 369400, "Page Up"),
    (0xcb, 369362, "Left"),
    (0xcd, 369406, "Right"),
    (0xd0, 369328, "Down"),
    (0xd1, 369375, "Page Down"),
];

/// The English name of a letter, digit or function key with no talk string (the keys a rebinding can pick): the
/// QWERTY letters, the top row's digits and F1 to F12.
fn english_key_name(code: u32) -> Option<String> {
    let letters = |start: u32, row: &str| -> Option<String> {
        let index = code.checked_sub(start)? as usize;
        row.get(index..index + 1).map(str::to_string)
    };
    match code {
        0x02..=0x0b => Some(((code - 1) % 10).to_string()),
        0x3b..=0x44 => Some(format!("F{}", code - 0x3a)),
        0x57 => Some("F11".into()),
        0x58 => Some("F12".into()),
        _ => letters(0x10, "QWERTYUIOP")
            .or_else(|| letters(0x1e, "ASDFGHJKL"))
            .or_else(|| letters(0x2c, "ZXCVBNM")),
    }
}

/// The names of the mouse codes the rows use. A code with no talk string has an English name only.
const MOUSE_NAMES: &[(u32, Option<u32>, &str)] = &[
    (0x0e, Some(369712), "Middle-click"),
    (0x16, Some(369720), "Scroll forward"),
    (0x17, None, "Scroll backward"),
];

/// The Controls tab's rows, in the movie's order, with the talk string of each row's description.
/// A row's text is the token `InputMappings.Mappings.<label>.Description`. The descriptions are
/// `FUN_006e9510`'s action names where the talk table has them, and the rest are looked up in the
/// talk table by their text (see NOTES for which are traced and which are not).
pub const KEY_BINDINGS: &[KeyBinding] = &[
    // Party Selection
    KeyBinding {
        label: "ToggleFullPartySelect",
        description: Some(373294),
        primary: Some(Input::Key(0xd, 0)),
        secondary: Some(Input::Key(0x1e, CTRL)),
    },
    KeyBinding {
        label: "SelectPartyMember1",
        description: Some(373290),
        primary: Some(Input::Key(0x3b, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "SelectPartyMember2",
        description: Some(373291),
        primary: Some(Input::Key(0x3c, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "SelectPartyMember3",
        description: Some(373292),
        primary: Some(Input::Key(0x3d, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "SelectPartyMember4",
        description: Some(373293),
        primary: Some(Input::Key(0x3e, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "SelectPartyMember1Inclusive",
        description: Some(374368),
        primary: Some(Input::Key(0x3b, SHIFT)),
        secondary: None,
    },
    KeyBinding {
        label: "SelectPartyMember2Inclusive",
        description: Some(374369),
        primary: Some(Input::Key(0x3c, SHIFT)),
        secondary: None,
    },
    KeyBinding {
        label: "SelectPartyMember3Inclusive",
        description: Some(374370),
        primary: Some(Input::Key(0x3d, SHIFT)),
        secondary: None,
    },
    KeyBinding {
        label: "SelectPartyMember4Inclusive",
        description: Some(374371),
        primary: Some(Input::Key(0x3e, SHIFT)),
        secondary: None,
    },
    // Quickbar
    KeyBinding {
        label: "ActivateQuickslot1",
        description: Some(373310),
        primary: Some(Input::Key(0x2, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ActivateQuickslot2",
        description: Some(373311),
        primary: Some(Input::Key(0x3, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ActivateQuickslot3",
        description: Some(373312),
        primary: Some(Input::Key(0x4, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ActivateQuickslot4",
        description: Some(373313),
        primary: Some(Input::Key(0x5, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ActivateQuickslot5",
        description: Some(373314),
        primary: Some(Input::Key(0x6, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ActivateQuickslot6",
        description: Some(373315),
        primary: Some(Input::Key(0x7, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ActivateQuickslot7",
        description: Some(373316),
        primary: Some(Input::Key(0x8, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ActivateQuickslot8",
        description: Some(373317),
        primary: Some(Input::Key(0x9, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ActivateQuickslot9",
        description: Some(373318),
        primary: Some(Input::Key(0xa, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ActivateQuickslot10",
        description: Some(373319),
        primary: Some(Input::Key(0xb, 0)),
        secondary: None,
    },
    // Camera Controls
    KeyBinding {
        label: "PanCameraUp",
        description: Some(373322),
        primary: Some(Input::Key(0xc8, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "PanCameraDown",
        description: Some(373323),
        primary: Some(Input::Key(0xd0, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "PanCameraLeft",
        description: Some(373324),
        primary: Some(Input::Key(0xcb, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "PanCameraRight",
        description: Some(373325),
        primary: Some(Input::Key(0xcd, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "MoveCameraLeft",
        description: Some(373330),
        primary: Some(Input::Key(0x1e, 0)),
        secondary: Some(Input::Key(0x1e, SHIFT)),
    },
    KeyBinding {
        label: "MoveCameraRight",
        description: Some(373331),
        primary: Some(Input::Key(0x20, 0)),
        secondary: Some(Input::Key(0x20, SHIFT)),
    },
    KeyBinding {
        label: "PanCamera",
        description: Some(373332),
        primary: Some(Input::Mouse(0xe)),
        secondary: None,
    },
    KeyBinding {
        label: "ZoomIn",
        description: Some(376849),
        primary: Some(Input::Mouse(0x16)),
        secondary: Some(Input::Key(0xd1, 0)),
    },
    KeyBinding {
        label: "ZoomOut",
        description: Some(376850),
        primary: Some(Input::Mouse(0x17)),
        secondary: Some(Input::Key(0xc9, 0)),
    },
    // Player Controls
    KeyBinding {
        label: "RunCharacterForward",
        description: Some(373326),
        primary: Some(Input::Key(0x11, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "RunCharacterBackward",
        description: Some(373327),
        primary: Some(Input::Key(0x1f, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "RunCharacterLeft",
        description: Some(373328),
        primary: Some(Input::Key(0x10, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "RunCharacterRight",
        description: Some(373329),
        primary: Some(Input::Key(0x12, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ToggleRunWalk",
        description: Some(390806),
        primary: Some(Input::Key(0xb5, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "SwapWeaponSets",
        description: Some(373295),
        primary: Some(Input::Key(0x35, 0)),
        secondary: None,
    },
    // Menus
    KeyBinding {
        label: "ToggleCharacterRecord",
        description: Some(373296),
        primary: Some(Input::Key(0x2e, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ToggleJournal",
        description: Some(373297),
        primary: Some(Input::Key(0x24, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ToggleInventory",
        description: Some(373298),
        primary: Some(Input::Key(0x17, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ToggleSkills",
        description: Some(373299),
        primary: Some(Input::Key(0x25, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ToggleSpellsTalents",
        description: Some(373300),
        primary: Some(Input::Key(0x19, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ToggleMap",
        description: Some(373302),
        primary: Some(Input::Key(0x32, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ToggleWorldMap",
        description: Some(373303),
        primary: Some(Input::Key(0x31, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ToggleMainMenu",
        description: Some(373304),
        primary: Some(Input::Key(0x1, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ToggleTactics",
        description: Some(373305),
        primary: Some(Input::Key(0x2b, 0)),
        secondary: None,
    },
    // Miscellaneous
    KeyBinding {
        label: "TogglePause",
        description: Some(373306),
        primary: Some(Input::Key(0x39, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "ToggleHoldParty",
        description: Some(383016),
        primary: Some(Input::Key(0x23, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "HighlightObjects",
        description: Some(373309),
        primary: Some(Input::Key(0xf, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "QuickSave",
        description: Some(373307),
        primary: Some(Input::Key(0x3f, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "QuickLoad",
        description: Some(373308),
        primary: Some(Input::Key(0x43, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "Screenshot",
        description: Some(373320),
        primary: Some(Input::Key(0xb7, 0)),
        secondary: None,
    },
    KeyBinding {
        label: "HideMainInterface",
        description: Some(373321),
        primary: Some(Input::Key(0x2f, 0)),
        secondary: None,
    },
];

impl Input {
    /// The text a row shows for this input, such as "F1" or "Ctrl + A".
    pub fn text(self, backend: &GuiBackend) -> String {
        self.name(|id| backend.talk_string(id))
    }

    /// The name of this input, with the talk strings `talk` gives (the same text as [`Input::text`], for a caller with
    /// no backend: the loading screen's tips name the keys with it).
    pub fn name(self, talk: impl Fn(u32) -> Option<String>) -> String {
        match self {
            Input::Key(code, mods) => {
                let mut text = String::new();
                if mods & SHIFT != 0 {
                    text += &talk_or(&talk, 369760, "Shift + ");
                }
                if mods & CTRL != 0 {
                    text += &talk_or(&talk, 373286, "Ctrl + ");
                }
                match KEY_NAMES.iter().find(|(c, _, _)| *c == code) {
                    Some((_, id, english)) => text += &talk_or(&talk, *id, english),
                    None => {
                        text += &english_key_name(code).unwrap_or_else(|| format!("Key {code:#x}"))
                    }
                }
                text
            }
            Input::Mouse(code) => match MOUSE_NAMES.iter().find(|(c, _, _)| *c == code) {
                Some((_, id, english)) => match id {
                    Some(id) => talk_or(&talk, *id, english),
                    None => english.to_string(),
                },
                None => format!("Mouse {code:#x}"),
            },
        }
    }
}

/// The talk string `id`, or `fallback` when there is no talk table or no such string.
fn talk_or(talk: &impl Fn(u32) -> Option<String>, id: u32, fallback: &str) -> String {
    talk(id).unwrap_or_else(|| fallback.to_string())
}

/// The tags a tip's talk string uses for a key, and the row of [`KEY_BINDINGS`] that binds the key's action. The
/// tags are the designer's (`<InventoryKey/>` in the hint sheets 275, 276, 277 and 284, with `<SelectChar1/>` to
/// `<SelectChar4/>` in 276); each pairs with the row of the same action by its talk text (`Inventory (<InventoryKey/>)`
/// is `ToggleInventory`, the I key). The exe's table is not read (`ReplaceDesignerTags` is an echo in the port).
const KEY_TAG_ACTIONS: &[(&str, &str)] = &[
    ("InventoryKey", "ToggleInventory"),
    // The tutorial popups' mouse tags (`<ZoomInMouse/>` in the tactical view tutorial, 398580): the mouse input of the
    // zoom rows (GUESSED pairing: the tags' table is not read)
    ("ZoomInMouse", "ZoomIn"),
    ("ZoomOutMouse", "ZoomOut"),
    ("TacticsKey", "ToggleTactics"),
    ("PauseKey", "TogglePause"),
    ("HoldPositionsKey", "ToggleHoldParty"),
    ("PartySelectKey", "ToggleFullPartySelect"),
    ("SelectChar1", "SelectPartyMember1"),
    ("SelectChar2", "SelectPartyMember2"),
    ("SelectChar3", "SelectPartyMember3"),
    ("SelectChar4", "SelectPartyMember4"),
    ("SwapWeaponsKey", "SwapWeaponSets"),
    ("RunWalkKey", "ToggleRunWalk"),
    ("QuickSaveKey", "QuickSave"),
    ("QuickLoadKey", "QuickLoad"),
    ("HighlightKey", "HighlightObjects"),
    ("ScreenshotKey", "Screenshot"),
    ("MainMenuKey", "ToggleMainMenu"),
    ("JournalKey", "ToggleJournal"),
    ("AreaMapKey", "ToggleMap"),
    ("CharacterRecordKey", "ToggleCharacterRecord"),
];

/// The primary input of the Controls row `label`: the key the config keeps for it (`saved`, the pairs of
/// `options_file::saved`, as the Controls tab writes them), else the row's default. None for a row with no key.
pub fn primary_input(label: &str, saved: &[(String, String)]) -> Option<Input> {
    let name = format!("InputMappings.Mappings.{label}.PrimaryMappedKey");
    match saved.iter().find(|(option, _)| *option == name) {
        Some((_, value)) => parse_key_input(value),
        None => KEY_BINDINGS
            .iter()
            .find(|binding| binding.label == label)
            .and_then(|binding| binding.primary),
    }
}

/// A talk string with its `<...Key/>` tags replaced by the name of the key bound to the tag's action (see
/// [`KEY_TAG_ACTIONS`]). `input_of` gives the row's input by its label (see [`primary_input`]), `talk` the talk strings
/// the names use. A tag with no action, or whose action has no key, stays in the text as it is.
pub fn replace_key_tags(
    text: &str,
    input_of: impl Fn(&str) -> Option<Input>,
    talk: impl Fn(u32) -> Option<String>,
) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out += &rest[..start];
        let from_tag = &rest[start..];
        let Some(end) = from_tag.find('>') else {
            out += from_tag;
            return out;
        };
        let tag = &from_tag[..=end];
        // A '<' before the closing '>' is text, not a tag: the next candidate starts there
        if tag[1..tag.len() - 1].contains('<') {
            out += "<";
            rest = &from_tag[1..];
            continue;
        }
        let action = tag
            .strip_prefix('<')
            .and_then(|tag| tag.strip_suffix("/>"))
            .and_then(|name| KEY_TAG_ACTIONS.iter().find(|(key, _)| *key == name));
        // The button tags name a mouse button no row binds (`<RightButtonDefault/>`: "Hold down the <...> mouse button",
        // 396008; GUESSED: the engine's default buttons, the right one turns the camera)
        let button = match tag {
            "<RightButtonDefault/>" => Some("right"),
            "<LeftButtonDefault/>" => Some("left"),
            _ => None,
        };
        match (action.and_then(|(_, label)| input_of(label)), button) {
            (Some(input), _) => out += &input.name(&talk),
            (None, Some(button)) => out += button,
            (None, None) => out += tag,
        }
        rest = &from_tag[end + 1..];
    }
    out + rest
}

/// Put the defaults into the backend's attributes, as `ClientOptions.<name>`, and the lists the
/// pickers read: each member is `ClientOptions.<list>.<index>`.
pub fn apply_defaults(backend: &mut GuiBackend) {
    for (name, value) in DEFAULTS {
        backend.set_value(&format!("{PREFIX}{name}"), HostValue::Number(*value));
    }
    for (index, label) in SCREEN_RESOLUTIONS.iter().enumerate() {
        backend.set_value(
            &format!("{PREFIX}ScreenResList.{index}"),
            HostValue::String((*label).into()),
        );
    }
    // The slider's labels are rebuilt by an observer of the list token itself (`MakeSliderPickerInitFromListAttribute`
    // observes `ClientOptions.AntialiasList`, the movie ignores the argument); without a value under that name the
    // observer never ran and the label stayed blank (pass 696)
    backend.set_value(
        &format!("{PREFIX}AntialiasList"),
        HostValue::Number(ANTIALIAS_LEVELS.len() as f64),
    );
    for (index, count) in ANTIALIAS_LEVELS.iter().enumerate() {
        backend.set_value(
            &format!("{PREFIX}AntialiasList.{index}"),
            HostValue::Number(f64::from(*count)),
        );
    }
}

/// Give the Controls tab its rows: each label's description text, and the text of its primary and
/// secondary inputs ("" for none), as `InputMappings.Mappings.<label>.<attribute>`.
pub fn apply_key_bindings(backend: &mut GuiBackend) {
    // The quickslots past the tenth have no key in the table: their labels read unbound ("") and not the
    // authored "00" that the quickbar's key text keeps until a value reaches it
    for slot in 11..=QUICKSLOT_LABELS_TO {
        backend.set_value(
            &format!("InputMappings.Mappings.ActivateQuickslot{slot}.PrimaryMappedKey"),
            HostValue::String("".into()),
        );
    }
    for binding in KEY_BINDINGS {
        let description = binding
            .description
            .and_then(|id| backend.talk_string(id))
            .unwrap_or_default();
        backend.set_value(
            &format!("InputMappings.Mappings.{}.Description", binding.label),
            HostValue::String(description.into()),
        );
        for (attribute, input) in [
            ("PrimaryMappedKey", binding.primary),
            ("SecondaryMappedKey", binding.secondary),
        ] {
            let text = input.map(|input| input.text(backend)).unwrap_or_default();
            backend.set_value(
                &format!("InputMappings.Mappings.{}.{attribute}", binding.label),
                HostValue::String(text.into()),
            );
        }
    }
}

/// Whether `name` (without the `ClientOptions.` prefix) is one of the options the screen has: a setting, or a key
/// binding's input (see [`key_option`]).
pub fn is_option(name: &str) -> bool {
    DEFAULTS.iter().any(|(option, _)| *option == name) || key_option(name).is_some()
}

/// The key binding a Controls attribute names, and whether it is the secondary input: `InputMappings.Mappings.<label>.
/// PrimaryMappedKey` (or `SecondaryMappedKey`) for a row of [`KEY_BINDINGS`]. None for any other name.
pub fn key_option(name: &str) -> Option<(&'static KeyBinding, bool)> {
    let (label, attribute) = name
        .strip_prefix("InputMappings.Mappings.")?
        .rsplit_once('.')?;
    let secondary = match attribute {
        "PrimaryMappedKey" => false,
        "SecondaryMappedKey" => true,
        _ => return None,
    };
    KEY_BINDINGS
        .iter()
        .find(|binding| binding.label == label)
        .map(|binding| (binding, secondary))
}

/// The keyboard input a key option's value names: the value the config file keeps is the input's scan code, with its
/// Shift and Ctrl bits. None for a value that is not a number.
pub fn parse_key_input(value: &str) -> Option<Input> {
    let number = flash::avm::string_to_number(value);
    if number.is_nan() {
        return None;
    }
    let code = number as u32;
    Some(Input::Key(code & 0xff, code & (SHIFT | CTRL)))
}

/// Show the input a key option holds (`name`, see [`key_option`]) on its Controls row: the row's text is the input's
/// name, as [`Input::text`] gives it.
pub fn set_key_option(backend: &mut GuiBackend, name: &str, value: &str) {
    let (Some((binding, secondary)), Some(input)) = (key_option(name), parse_key_input(value))
    else {
        return;
    };
    let text = input.text(backend);
    let attribute = if secondary {
        "SecondaryMappedKey"
    } else {
        "PrimaryMappedKey"
    };
    backend.set_value(
        &format!("InputMappings.Mappings.{}.{attribute}", binding.label),
        HostValue::String(text.into()),
    );
}

/// The Controls tab's refusal text for the key a binding is given (`InputMappings.RemappingError`, which the movie's
/// `KeyBindingFeedback_mc` shows): the key is refused when another input of another row, or the other input of the same
/// row, already shows its text. The exe's refusal rule and string are unread (GUESSED): the text names the row that
/// holds the key. None when the key is free.
pub fn key_conflict(
    backend: &GuiBackend,
    label: &str,
    secondary: bool,
    input: Input,
) -> Option<String> {
    let wanted = input.text(backend);
    if wanted.is_empty() {
        return None;
    }
    let mine = if secondary {
        "SecondaryMappedKey"
    } else {
        "PrimaryMappedKey"
    };
    for binding in KEY_BINDINGS {
        for attribute in ["PrimaryMappedKey", "SecondaryMappedKey"] {
            if binding.label == label && attribute == mine {
                continue;
            }
            let row = format!("InputMappings.Mappings.{}", binding.label);
            let held = backend.value(&format!("{row}.{attribute}"));
            if matches!(&held, HostValue::String(text) if **text == *wanted) {
                let description = match backend.value(&format!("{row}.Description")) {
                    HostValue::String(text) if !text.is_empty() => text.to_string(),
                    _ => binding.label.to_string(),
                };
                return Some(format!("{wanted} is already bound to {description}."));
            }
        }
    }
    None
}

/// Store a value the screen set with SetClientOptionMessage. Numbers stay numbers, and anything
/// else is kept as text.
pub fn set_option(backend: &mut GuiBackend, name: &str, value: &str) {
    let number = flash::avm::string_to_number(value);
    let stored = if number.is_nan() {
        HostValue::String(value.into())
    } else {
        HostValue::Number(number)
    };
    backend.set_value(&format!("{PREFIX}{name}"), stored);
}

/// The most token observers one screen keeps (the first ones registered).
const MAX_OBSERVERS: usize = 4096;

/// The token observers a screen registered: the id it was given, and the value last pushed.
#[derive(Debug, Default)]
pub struct TokenObservers {
    last_id: u32,
    observers: Vec<Observer>,
}

#[derive(Debug)]
struct Observer {
    id: u32,
    token: String,
    pushed: Option<HostValue>,
}

impl TokenObservers {
    /// Register an observer for an attribute, and return its id.
    pub fn add(&mut self, token: &str) -> u32 {
        self.last_id += 1;
        // A screen that registers an observer every frame must not grow the list without bound
        if self.observers.len() < MAX_OBSERVERS {
            self.observers.push(Observer {
                id: self.last_id,
                token: token.to_string(),
                pushed: None,
            });
        }
        self.last_id
    }

    /// Push every value again on the next frame, for example after the defaults are restored.
    pub fn forget_pushed(&mut self) {
        for observer in &mut self.observers {
            observer.pushed = None;
        }
    }

    /// The calls that bring each observer up to date: one for each whose value changed.
    pub fn pending(&mut self, values: &HashMap<String, HostValue>) -> Vec<FrameCall> {
        let mut calls = Vec::new();
        for observer in &mut self.observers {
            let Some(value) = values.get(&observer.token) else {
                continue;
            };
            if observer.pushed.as_ref() == Some(value) {
                continue;
            }
            observer.pushed = Some(value.clone());
            calls.push(FrameCall {
                name: format!("TokenManager.cm_mapCallbacks.{}", observer.id),
                args: vec![value.clone()],
            });
        }
        calls
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Video tab opens on the multisample count the window renders with when nothing was saved (4x).
    #[test]
    fn the_antialias_default_is_the_windows_4x() {
        let index = DEFAULTS
            .iter()
            .find(|(name, _)| *name == "AntialiasIndex")
            .map(|&(_, value)| value as usize);
        assert_eq!(index.and_then(antialias_samples), Some(4));
    }

    /// A key another row holds is refused with the row's name, a free key and the row's own key are not.
    #[test]
    fn a_key_held_by_another_row_is_refused() {
        let mut backend = GuiBackend::new(Box::new(crate::guibackend::NoGameCallbacks));
        apply_key_bindings(&mut backend);
        let held = KEY_BINDINGS
            .iter()
            .find_map(|b| b.primary.map(|input| (b.label, input)))
            .expect("a default binding");
        let other = KEY_BINDINGS.iter().find(|b| b.label != held.0).unwrap();
        let refusal = key_conflict(&backend, other.label, false, held.1);
        assert!(refusal.is_some_and(|text| text.contains("already bound")));
        assert_eq!(key_conflict(&backend, held.0, false, held.1), None);
        assert_eq!(
            key_conflict(&backend, other.label, false, Input::Key(0x58, 0)),
            None
        );
    }

    #[test]
    fn observers_push_once_per_change() {
        let mut values = HashMap::default();
        values.insert(
            "ClientOptions.GameOptions.AutoSave".to_string(),
            HostValue::Number(1.0),
        );
        let mut observers = TokenObservers::default();
        let id = observers.add("ClientOptions.GameOptions.AutoSave");
        assert_eq!(id, 1);

        let calls = observers.pending(&values);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "TokenManager.cm_mapCallbacks.1");
        assert!(observers.pending(&values).is_empty());

        values.insert(
            "ClientOptions.GameOptions.AutoSave".to_string(),
            HostValue::Number(0.0),
        );
        assert_eq!(observers.pending(&values).len(), 1);

        observers.forget_pushed();
        assert_eq!(observers.pending(&values).len(), 1);
    }

    /// The sliders' ranges are the movie's (min, max of `MakeSliderInit`), and each default lies in its range at the
    /// place the install's DragonAge.ini has it: a volume of 10 of 10 is the thumb at the end of its track (it was a
    /// fraction of 1, which put it at a tenth), the mouse look 1 of 0 to 2.5, the zoom 2 of 1 to 3, the gamma 0.5 of 0 to 1.
    #[test]
    fn slider_defaults_lie_in_the_ranges_the_movie_gives_them() {
        let sliders = [
            ("AudioOptions.SoundFXVolume", 0.0, 10.0, 10.0),
            ("AudioOptions.DialogVolume", 0.0, 10.0, 10.0),
            ("AudioOptions.MusicVolume", 0.0, 10.0, 10.0),
            ("ControlOptions.MouseSensitivity", 0.0, 2.5, 1.0),
            ("ControlOptions.MouseZoomSensitivity", 1.0, 3.0, 2.0),
            ("VideoOptions.Gamma", 0.0, 1.0, 0.5),
        ];
        for (name, min, max, ini) in sliders {
            let default = DEFAULTS
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap_or_else(|| panic!("{name} has a default"))
                .1;
            assert!(
                (min..=max).contains(&default),
                "{name} = {default} is outside {min}..{max}"
            );
            assert_eq!(default, ini, "{name} is the install's value");
        }
    }

    #[test]
    fn every_resolution_entry_has_a_size() {
        assert_eq!(resolution_size(1), Some((1024, 768)));
        assert_eq!(resolution_size(SCREEN_RESOLUTIONS.len()), None);
        for index in 0..SCREEN_RESOLUTIONS.len() {
            assert!(resolution_size(index).is_some(), "entry {index}");
        }
    }

    #[test]
    fn unknown_tokens_wait_for_a_value() {
        let mut observers = TokenObservers::default();
        observers.add("ClientOptions.Missing");
        assert!(observers.pending(&HashMap::default()).is_empty());
    }

    #[test]
    fn default_keys_are_the_registered_ones() {
        let backend = GuiBackend::new(Box::new(crate::guibackend::NoGameCallbacks));
        let text = |input: Option<Input>| input.map(|i| i.text(&backend)).unwrap_or_default();
        let row = |label: &str| KEY_BINDINGS.iter().find(|b| b.label == label).unwrap();

        // FUN_006e9510: F1 has no modifier, Shift is 0x100000, and Ctrl + A is the secondary key
        assert_eq!(text(row("SelectPartyMember1").primary), "F1");
        assert_eq!(
            text(row("SelectPartyMember1Inclusive").primary),
            "Shift + F1"
        );
        assert_eq!(text(row("ToggleFullPartySelect").primary), "=");
        assert_eq!(text(row("ToggleFullPartySelect").secondary), "Ctrl + A");
        assert_eq!(text(row("ToggleRunWalk").primary), "Numpad /");
        assert_eq!(text(row("ZoomIn").primary), "Scroll forward");
        assert_eq!(text(row("ZoomIn").secondary), "Page Down");
        assert_eq!(text(row("ToggleJournal").secondary), "");
        assert_eq!(text(row("ToggleJournal").primary), "J");
    }

    #[test]
    fn key_bindings_set_their_attributes() {
        let mut backend = GuiBackend::new(Box::new(crate::guibackend::NoGameCallbacks));
        apply_key_bindings(&mut backend);
        assert_eq!(
            backend.value("InputMappings.Mappings.ToggleFullPartySelect.SecondaryMappedKey"),
            HostValue::String("Ctrl + A".into())
        );
        assert_eq!(
            backend.value("InputMappings.Mappings.HideMainInterface.PrimaryMappedKey"),
            HostValue::String("V".into())
        );
        assert_eq!(
            backend.value("InputMappings.Mappings.HideMainInterface.SecondaryMappedKey"),
            HostValue::String("".into())
        );
    }

    #[test]
    fn the_antialias_list_holds_numbers_the_movie_labels() {
        // `SliderPickerLabelsChanged` tests the member against 0 (LOC_OFF) and formats the others: strings gave a
        // blank label (the Video page's Anti-Aliasing slider, pass 696)
        let mut backend = GuiBackend::new(Box::new(crate::guibackend::NoGameCallbacks));
        apply_defaults(&mut backend);
        assert_eq!(
            backend.value("ClientOptions.AntialiasList.0"),
            HostValue::Number(0.0)
        );
        assert_eq!(
            backend.value("ClientOptions.AntialiasList.2"),
            HostValue::Number(4.0)
        );
        assert_eq!(
            backend.value("ClientOptions.AntialiasList"),
            HostValue::Number(4.0),
            "the list token the slider's observer watches"
        );
        assert_eq!(antialias_samples(0), Some(1));
        assert_eq!(antialias_samples(3), Some(8));
        assert_eq!(antialias_samples(4), None);
    }

    #[test]
    fn key_binding_labels_are_unique() {
        let mut labels: Vec<&str> = KEY_BINDINGS.iter().map(|b| b.label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), KEY_BINDINGS.len());
    }

    /// The tip's key tags show the key of their action: the default key (`I` for the inventory, Space for the pause),
    /// a Function key for a party member, and the text between the tags is kept. Without a talk table the names are
    /// the English ones.
    #[test]
    fn a_tip_names_its_key_tags_by_their_bound_keys() {
        let input_of = |label: &str| match label {
            "ToggleInventory" => Some(Input::Key(0x17, 0)),
            "TogglePause" => Some(Input::Key(0x39, 0)),
            "SelectPartyMember1" => Some(Input::Key(0x3b, 0)),
            _ => None,
        };
        let text = "Use the inventory screen (<InventoryKey/>), pause (<PauseKey/>) and <CameraLeft/>, or a < b <SelectChar1/>.";
        assert_eq!(
            replace_key_tags(text, input_of, |_| None),
            "Use the inventory screen (I), pause (Space) and <CameraLeft/>, or a < b F1."
        );
    }

    /// The tactical-view tutorial popup (talk string 398580) names the zoom wheel and the camera button: its text showed
    /// "()" while the mouse tags were not replaced (pass 754, found in the new-game route check).
    #[test]
    fn a_tutorial_popup_names_the_zoom_wheel_and_the_camera_button() {
        let input_of = |label: &str| primary_input(label, &[]);
        assert_eq!(
            replace_key_tags(
                "exploration mode (<ZoomInMouse/>), tactical (<ZoomOutMouse/>). Hold down the <RightButtonDefault/> mouse button.",
                input_of,
                |_| None
            ),
            "exploration mode (Scroll forward), tactical (Scroll backward). Hold down the right mouse button."
        );
    }

    /// A rebound key shows the rebound input (`Shift + F1`), not the row's default; a row with no key keeps its tag.
    #[test]
    fn a_rebound_key_is_the_one_a_tip_names() {
        let rebound = |label: &str| match label {
            "ToggleInventory" => Some(Input::Key(0x3b, SHIFT)),
            _ => None,
        };
        assert_eq!(
            replace_key_tags("<InventoryKey/>", rebound, |_| None),
            "Shift + F1"
        );
        assert_eq!(
            replace_key_tags("<PauseKey/>", rebound, |_| None),
            "<PauseKey/>"
        );
    }

    /// The key names come from the talk table when it has them (`MainMenuKey` is the Esc key's string).
    #[test]
    fn a_key_tag_takes_its_name_from_the_talk_table() {
        let input_of = |label: &str| (label == "ToggleMainMenu").then_some(Input::Key(0x1, 0));
        let talk = |id: u32| (id == 369332).then(|| "Escape".to_string());
        assert_eq!(
            replace_key_tags("Press <MainMenuKey/>.", input_of, talk),
            "Press Escape."
        );
    }

    /// The row's input is the config's value when the player rebound it, else the row's default.
    #[test]
    fn a_row_has_its_saved_key_or_its_default() {
        let saved = vec![(
            "InputMappings.Mappings.ToggleInventory.PrimaryMappedKey".to_string(),
            "59".to_string(),
        )];
        assert_eq!(
            primary_input("ToggleInventory", &saved),
            Some(Input::Key(0x3b, 0))
        );
        assert_eq!(
            primary_input("ToggleInventory", &[]),
            Some(Input::Key(0x17, 0))
        );
        assert_eq!(primary_input("NoSuchRow", &[]), None);
    }

    #[test]
    fn a_screen_keeps_a_bounded_number_of_observers() {
        let mut observers = TokenObservers::default();
        let first = observers.add("ClientOptions.GameOptions.AutoSave");
        for _ in 0..(MAX_OBSERVERS + 100) {
            observers.add("ClientOptions.GameOptions.AutoSave");
        }
        assert_eq!(observers.observers.len(), MAX_OBSERVERS);
        // The first observers keep their ids
        assert_eq!(first, 1);
    }
}
