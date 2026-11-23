//! Tests of the Dragon Age GUI backend that need no game data.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use dragonage::guibackend::{GameCallbacks, GuiBackend, Message, SharedGui, TalkLookup};
use flash::avm::{HostValue, Value};
use flash::gfx::{
    Character, ClipAction, Control, FileAttributes, Frame, Movie, PlaceObject, Rect, Sprite,
};
use flash::movie::Player;

/// The game's answers, recorded in order.
#[derive(Clone, Default)]
struct Recorder(Rc<RefCell<Vec<String>>>);

impl Recorder {
    fn events(&self) -> Vec<String> {
        self.0.borrow().clone()
    }
}

impl GameCallbacks for Recorder {
    fn start_new_game(&mut self) {
        self.0.borrow_mut().push("new game".into());
    }
    fn load_game(&mut self, save: &str) {
        self.0.borrow_mut().push(format!("load {save}"));
    }
    fn save_game(&mut self, save: &str) {
        self.0.borrow_mut().push(format!("save {save}"));
    }
    fn quit(&mut self) {
        self.0.borrow_mut().push("quit".into());
    }
    fn show_options(&mut self) {
        self.0.borrow_mut().push("options".into());
    }
    fn exit_to_start_menu(&mut self) {
        self.0.borrow_mut().push("start menu".into());
    }
    fn push_screen(&mut self, screen: &str) {
        self.0.borrow_mut().push(format!("screen {screen}"));
    }
}

struct Table(HashMap<u32, String>);

impl TalkLookup for Table {
    fn text(&self, id: u32) -> Option<String> {
        self.0.get(&id).cloned()
    }
}

fn backend_with_table(recorder: &Recorder) -> GuiBackend {
    let mut backend = GuiBackend::new(Box::new(recorder.clone()));
    backend.set_talk_table(Box::new(Table(HashMap::from_iter([
        (12, "Begin a new game".to_string()),
        (13, String::new()),
    ]))));
    backend
}

fn text(value: &HostValue) -> &str {
    match value {
        HostValue::String(s) => s,
        other => panic!("not a string: {other:?}"),
    }
}

#[test]
fn startup_attributes_are_set() {
    let backend = GuiBackend::new(Box::new(Recorder::default()));
    assert_eq!(text(&backend.value("Scaleform.Platform")), "PC");
    assert_eq!(backend.value("Scaleform.IsMac"), HostValue::Number(1.0));
    assert_eq!(
        backend.value("GUI.SelectedBookPage"),
        HostValue::Number(-1.0)
    );
    assert_eq!(backend.value("Missing"), HostValue::Null);
}

#[test]
fn set_value_stores_numbers_and_strings() {
    let recorder = Recorder::default();
    let mut backend = backend_with_table(&recorder);

    backend.command("SetValue", "GUI.Count 20");
    backend.command("SetValue", "GUI.Name Hello 1");
    backend.command("SetValueUnicode", "GUI.Count 7");
    assert_eq!(backend.value("GUI.Count"), HostValue::String("7".into()));
    assert_eq!(
        backend.value("GUI.Name"),
        HostValue::String("Hello 1".into())
    );

    backend.command("SetValue", "GUI.Count 3.5");
    assert_eq!(backend.value("GUI.Count"), HostValue::Number(3.5));

    // The scripts read values back with ExternalInterface.call("GetValue", name)
    let got = backend.call("GetValue", &[HostValue::String("GUI.Count".into())]);
    assert_eq!(got, HostValue::Number(3.5));
    assert_eq!(
        backend.call("GetNumber", &[HostValue::String("Nope".into())]),
        HostValue::Null
    );
}

#[test]
fn get_ability_attributes_answers_through_root_array() {
    use flash::movie::ExternalHandler;

    let mut backend = GuiBackend::new(Box::new(Recorder::default()));
    for (field, value) in [
        ("ID", 14.0),
        ("UseType", 2.0),
        ("GUIType", 7.0),
        ("DisplayState", 2.0),
    ] {
        backend.set_value(&format!("T.0.{field}"), HostValue::Number(value));
    }
    backend.set_value("T.0.Icon", HostValue::String("tlt_ico".into()));
    backend.call("GetAbilityAttributes", &[HostValue::String("T.0".into())]);
    let arrays = backend.take_root_arrays();
    assert_eq!(arrays.len(), 1);
    assert_eq!(arrays[0].0, "_root.ReturnedAbilityAttributes");
    assert_eq!(
        arrays[0].1,
        vec![
            HostValue::Number(14.0),
            HostValue::Number(2.0),
            HostValue::String("tlt_ico".into()),
            HostValue::Number(7.0),
            HostValue::Number(0.0),
            HostValue::Number(2.0),
        ]
    );
}

#[test]
fn get_tlk_string_uses_the_table_or_the_default() {
    let recorder = Recorder::default();
    let mut backend = backend_with_table(&recorder);

    assert_eq!(
        text(&backend.command("GetTlkString", "12 fallback")),
        "Begin a new game"
    );
    // An empty entry, or a missing one, gives the default
    assert_eq!(
        text(&backend.command("GetTlkString", "13 fallback")),
        "fallback"
    );
    assert_eq!(
        text(&backend.command("GetTlkString", "99 no entry")),
        "no entry"
    );
    assert_eq!(backend.lookups(), &[12, 13, 99]);
    assert_eq!(backend.talk_string(12).as_deref(), Some("Begin a new game"));
}

#[test]
fn format_float_and_designer_tags() {
    let mut backend = GuiBackend::new(Box::new(Recorder::default()));
    assert_eq!(text(&backend.command("FormatFloat", "2 3.14159")), "3.14");
    assert_eq!(text(&backend.command("FormatFloat", "0 2.6")), "3");
    assert_eq!(
        text(&backend.command("ReplaceDesignerTags", "<Name> here")),
        "<Name> here"
    );
    assert_eq!(backend.command("GetNumMembers", ""), HostValue::Number(0.0));
    assert_eq!(text(&backend.command("Get2DAValue", "a b c")), "");
}

#[test]
fn messages_dispatch_to_the_game_and_are_logged() {
    let recorder = Recorder::default();
    let mut backend = GuiBackend::new(Box::new(recorder.clone()));

    // fscommand, as the scripts send it
    backend.command(
        "SendMessage",
        "GameModeController.PushGUIScreen GUI_OPTIONS",
    );
    backend.command(
        "SendMessage",
        "GameModeController.PushGUIScreen GUI_SAVE_LOAD",
    );
    backend.command("SendMessage", "GameModeController.ExitToStartMenuMessage");
    // ExternalInterface.call, with the message name first
    backend.call(
        "SendMessage",
        &[
            HostValue::String("GameModeController.PushGUIScreen".into()),
            HostValue::String("GUI_CREDITS".into()),
        ],
    );
    // Not handled by the game: logged only
    backend.command("SendMessage", "ToggleFullScreenGUIMessage Journal");

    assert_eq!(
        recorder.events(),
        vec![
            "options",
            "screen GUI_SAVE_LOAD",
            "start menu",
            "screen GUI_CREDITS"
        ]
    );
    assert_eq!(
        backend.messages().last(),
        Some(&Message {
            name: "ToggleFullScreenGUIMessage".into(),
            args: vec!["Journal".into()],
        })
    );
    assert_eq!(backend.messages().len(), 5);
}

/// The navbar's buttons send `GUI.ToggleFullScreenGUI <screen>` through `SendMessageArgs` (the bar's
/// NavButton.OnButtonAction, `navbar.gfx`): each opens its screen, as the exe's ToggleFullScreenGUIMessage does.
#[test]
fn the_navbar_buttons_open_their_screens() {
    let recorder = Recorder::default();
    let mut backend = GuiBackend::new(Box::new(recorder.clone()));
    for screen in ["Inventory", "Journal", "CharacterRecord"] {
        backend.call(
            "SendMessageArgs",
            &[
                HostValue::String("GUI.ToggleFullScreenGUI".into()),
                HostValue::String(screen.into()),
            ],
        );
    }
    assert_eq!(
        recorder.events(),
        vec![
            "screen Inventory",
            "screen Journal",
            "screen CharacterRecord"
        ]
    );
}

#[test]
fn registered_handlers_see_their_messages() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut backend = GuiBackend::new(Box::new(Recorder::default()));
    let sink = Rc::clone(&seen);
    backend.on_message("Custom.Thing", move |args| {
        sink.borrow_mut().push(args.to_vec())
    });

    backend.command("SendMessage", "Custom.Thing a b");
    assert_eq!(*seen.borrow(), vec![vec!["a".to_string(), "b".to_string()]]);
}

// ---------------------------------------------------------------------------------------------
// A click reaches the game
// ---------------------------------------------------------------------------------------------

const MOUSE_DOWN: u32 = 1 << 3;

/// Bytecode that calls fscommand(command, argument).
fn fscommand_call(command: &str, argument: &str) -> Vec<u8> {
    let mut out = Vec::new();
    push_str(&mut out, argument);
    push_str(&mut out, command);
    push_int(&mut out, 2);
    push_str(&mut out, "fscommand");
    out.push(0x3D); // CallFunction
    out.push(0x17); // Pop the result
    out.push(0); // End
    out
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    out.push(0x96);
    out.extend_from_slice(&((s.len() + 2) as u16).to_le_bytes());
    out.push(0);
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

fn push_int(out: &mut Vec<u8>, n: u32) {
    out.push(0x96);
    out.extend_from_slice(&5u16.to_le_bytes());
    out.push(7);
    out.extend_from_slice(&n.to_le_bytes());
}

#[test]
fn a_click_on_a_menu_clip_reaches_the_game() {
    // A clip whose mouse-down action asks the game for the options screen
    let button = Sprite {
        frame_count: 1,
        frames: vec![Frame::default()],
    };
    let placed = PlaceObject {
        depth: 1,
        character_id: Some(2),
        name: Some("options".into()),
        clip_actions: vec![ClipAction {
            event_flags: MOUSE_DOWN,
            key_code: 0,
            actions: fscommand_call(
                "SendMessage",
                "GameModeController.PushGUIScreen GUI_OPTIONS",
            ),
        }],
        ..Default::default()
    };
    let movie = Movie {
        frame_size: Rect {
            x: 0,
            y: 0,
            width: 800 * 20,
            height: 600 * 20,
        },
        frame_rate: 30.0,
        frame_count: 1,
        background_color: [0, 0, 0],
        file_attributes: FileAttributes::default(),
        exporter_info: None,
        characters: HashMap::from_iter([(2, Character::Sprite(button))]),
        exports: HashMap::new(),
        imports: HashMap::new(),
        timeline: vec![Frame {
            controls: vec![Control::PlaceObject(placed)],
            ..Default::default()
        }],
        scaling_grids: Default::default(),
        warnings: Vec::new(),
    };

    let recorder = Recorder::default();
    let gui = Rc::new(RefCell::new(GuiBackend::new(Box::new(recorder.clone()))));
    let mut player = Player::new(movie, Box::new(SharedGui(Rc::clone(&gui))));
    assert!(recorder.events().is_empty());

    player.mouse_down(100.0, 100.0);
    player.mouse_up(100.0, 100.0);
    assert_eq!(recorder.events(), vec!["options"]);
    assert!(player.errors().is_empty(), "{:?}", player.errors());
}

#[test]
fn fscommand_result_reaches_fsc_retval() {
    let backend = backend_with_table(&Recorder::default());
    let mut player = Player::new(
        Movie {
            frame_size: Rect::default(),
            frame_rate: 30.0,
            frame_count: 0,
            background_color: [0, 0, 0],
            file_attributes: FileAttributes::default(),
            exporter_info: None,
            characters: HashMap::new(),
            exports: HashMap::new(),
            imports: HashMap::new(),
            timeline: Vec::new(),
            scaling_grids: Default::default(),
            warnings: Vec::new(),
        },
        Box::new(backend),
    );
    player
        .vm()
        .call_global(
            "fscommand",
            &[Value::from("GetTlkString"), Value::from("12 default")],
        )
        .unwrap();
    match player.vm().get_variable("fsc_retval").unwrap() {
        Value::String(s) => assert_eq!(&*s, "Begin a new game"),
        other => panic!("fsc_retval is not a string: {other:?}"),
    }
}
