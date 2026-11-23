//! Typing into a focused text field: `Selection.setFocus`, `Player::type_text`, `onChanged`, `maxChars`,
//! `length`, and the focus handlers `onSetFocus` / `onKillFocus`.

use std::collections::HashMap;

use flash::avm::Value;
use flash::gfx::{
    Character, Control, DoAction, EditText, FileAttributes, Frame, Matrix, Movie, PlaceObject, Rect,
};
use flash::movie::{NoExternal, Player};

const GET_VARIABLE: u8 = 0x1C;
const GET_MEMBER: u8 = 0x4E;
const SET_MEMBER: u8 = 0x4F;
const CALL_METHOD: u8 = 0x52;
const POP: u8 = 0x17;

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

/// `function() { _root.<name> = <expr> }` where the body stores `_root.t.<member>` into `_root.<name>`.
fn define_function(out: &mut Vec<u8>, body: &[u8]) {
    out.push(0x9B);
    out.extend_from_slice(&((1 + 2 + 2) as u16).to_le_bytes());
    out.push(0); // the (empty) name
    out.extend_from_slice(&0u16.to_le_bytes()); // no parameters
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend_from_slice(body);
}

/// `_root.<name> = <_root.t.<member>>`
fn store_member(name: &str, member: &str) -> Vec<u8> {
    let mut out = Vec::new();
    push_str(&mut out, "_root");
    out.push(GET_VARIABLE);
    push_str(&mut out, name);
    push_str(&mut out, "_root");
    out.push(GET_VARIABLE);
    push_str(&mut out, "t");
    out.push(GET_MEMBER);
    push_str(&mut out, member);
    out.push(GET_MEMBER);
    out.push(SET_MEMBER);
    out
}

/// `t.<handler> = function() { _root.<name> = _root.t.<member> }`
fn set_handler(out: &mut Vec<u8>, handler: &str, name: &str, member: &str) {
    push_str(out, "t");
    out.push(GET_VARIABLE);
    push_str(out, handler);
    define_function(out, &store_member(name, member));
    out.push(SET_MEMBER);
}

fn field_movie(setup: Vec<u8>) -> Movie {
    let field = Character::EditText(EditText {
        bounds: Rect {
            x: 0,
            y: 0,
            width: 4000,
            height: 600,
        },
        word_wrap: false,
        multi_line: false,
        password: false,
        read_only: false,
        autosize: false,
        no_select: false,
        html: false,
        border: false,
        use_outlines: false,
        variable_name: String::new(),
        font_class: None,
        font_id: None,
        font_height: Some(240),
        text_color: None,
        max_length: None,
        initial_text: None,
        layout: None,
    });
    let place = PlaceObject {
        depth: 1,
        character_id: Some(1),
        name: Some("t".to_string()),
        matrix: Some(Matrix::default()),
        ..Default::default()
    };
    Movie {
        frame_size: Rect {
            x: 0,
            y: 0,
            width: 8000,
            height: 6000,
        },
        frame_rate: 30.0,
        frame_count: 1,
        background_color: [0, 0, 0],
        file_attributes: FileAttributes::default(),
        exporter_info: None,
        characters: HashMap::from([(1, field)]),
        exports: HashMap::new(),
        imports: HashMap::new(),
        timeline: vec![Frame {
            controls: vec![
                Control::PlaceObject(place),
                Control::DoAction(DoAction {
                    actions: setup,
                    has_stop: false,
                }),
            ],
            ..Default::default()
        }],
        scaling_grids: Default::default(),
        warnings: Vec::new(),
    }
}

fn text(player: &mut Player, expression: &str) -> String {
    match player.vm().get_variable(expression).expect(expression) {
        Value::String(s) => s.to_string(),
        other => panic!("{expression} is {other:?}"),
    }
}

fn number(player: &mut Player, expression: &str) -> f64 {
    match player.vm().get_variable(expression).expect(expression) {
        Value::Number(n) => n,
        other => panic!("{expression} is {other:?}"),
    }
}

#[test]
fn typing_goes_to_the_focused_field_and_calls_on_changed() {
    let setup = {
        let mut out = Vec::new();
        set_handler(&mut out, "onChanged", "seen", "text");
        set_handler(&mut out, "onSetFocus", "focused", "text");
        // t.maxChars = 5
        push_str(&mut out, "t");
        out.push(GET_VARIABLE);
        push_str(&mut out, "maxChars");
        push_int(&mut out, 5);
        out.push(SET_MEMBER);
        // Selection.setFocus(t)
        push_str(&mut out, "t");
        out.push(GET_VARIABLE);
        push_int(&mut out, 1);
        push_str(&mut out, "Selection");
        out.push(GET_VARIABLE);
        push_str(&mut out, "setFocus");
        out.push(CALL_METHOD);
        out.push(POP);
        out.push(0);
        out
    };
    let mut player = Player::new(field_movie(setup), Box::new(NoExternal));
    assert_eq!(text(&mut player, "focused"), "", "onSetFocus ran");

    assert!(player.type_text("Ab"));
    assert_eq!(text(&mut player, "seen"), "Ab", "onChanged saw the text");
    assert_eq!(number(&mut player, "t.length"), 2.0);

    // maxChars cuts what does not fit, a backspace removes the last character, control characters are ignored
    assert!(player.type_text("cdefg\n"));
    assert_eq!(text(&mut player, "t.text"), "Abcde");
    assert!(player.type_text("\u{8}\u{8}"));
    assert_eq!(text(&mut player, "t.text"), "Abc");
    assert_eq!(text(&mut player, "seen"), "Abc");
}

#[test]
fn typing_without_a_focused_field_is_refused() {
    let out = vec![0];
    let mut player = Player::new(field_movie(out), Box::new(NoExternal));
    assert!(!player.type_text("x"));
}

#[test]
fn moving_the_focus_calls_on_kill_focus_of_the_old_field() {
    let setup = {
        let mut out = Vec::new();
        set_handler(&mut out, "onKillFocus", "killed", "text");
        for target in ["t", "_root"] {
            push_str(&mut out, target);
            out.push(GET_VARIABLE);
            push_int(&mut out, 1);
            push_str(&mut out, "Selection");
            out.push(GET_VARIABLE);
            push_str(&mut out, "setFocus");
            out.push(CALL_METHOD);
            out.push(POP);
        }
        out.push(0);
        out
    };
    let mut player = Player::new(field_movie(setup), Box::new(NoExternal));
    assert_eq!(
        text(&mut player, "killed"),
        "",
        "onKillFocus ran on the old field"
    );
}

/// `t.type = <kind>`
fn set_type(out: &mut Vec<u8>, kind: &str) {
    push_str(out, "t");
    out.push(GET_VARIABLE);
    push_str(out, "type");
    push_str(out, kind);
    out.push(SET_MEMBER);
}

#[test]
fn a_press_on_an_input_field_gives_it_the_keyboard_focus() {
    // The character creation's name boxes are `type = "input"` fields that nothing in the movie focuses: the click
    // does, as in the Flash player. A press on a `dynamic` field, or off the field, does not.
    let mut setup = Vec::new();
    set_type(&mut setup, "input");
    setup.push(0);
    let mut player = Player::new(field_movie(setup), Box::new(NoExternal));
    assert!(!player.type_text("x"), "no focus before the press");
    player.mouse_down(600.0, 500.0);
    assert!(
        !player.type_text("x"),
        "a press outside the field (200 x 30 px) does not focus it"
    );
    player.mouse_down(10.0, 10.0);
    assert!(player.type_text("Zed"));
    assert_eq!(text(&mut player, "t.text"), "Zed");

    let mut setup = Vec::new();
    set_type(&mut setup, "dynamic");
    setup.push(0);
    let mut player = Player::new(field_movie(setup), Box::new(NoExternal));
    player.mouse_down(10.0, 10.0);
    assert!(!player.type_text("x"), "a dynamic field takes no keyboard");
}

#[test]
fn a_press_off_the_field_takes_the_focus_and_runs_on_kill_focus() {
    // The name boxes commit the name in `onKillFocus`, which nothing but a press elsewhere (the Next button) runs.
    let mut setup = Vec::new();
    set_type(&mut setup, "input");
    set_handler(&mut setup, "onKillFocus", "killed", "text");
    setup.push(0);
    let mut player = Player::new(field_movie(setup), Box::new(NoExternal));
    player.mouse_down(10.0, 10.0);
    assert!(player.type_text("Zed"));
    player.mouse_down(600.0, 500.0);
    assert_eq!(text(&mut player, "killed"), "Zed", "onKillFocus ran");
    assert!(!player.type_text("x"), "the field lost the keyboard");
}
