//! Button events through the host's mouse input: a press and a release on a clip with an `onRelease`
//! handler run the handler, whether the clip is on the root or nested in a clip, and whether a frame runs
//! between the press and the release (the harness's click is a press, then the next update's release).

use std::collections::HashMap;

use flash::avm::Value;
use flash::gfx::{
    Character, Control, DoAction, FileAttributes, FillStyle, Frame, Matrix, Movie, PlaceObject,
    Rect, Shape, ShapeRecord, Sprite, StyleChange,
};
use flash::movie::{NoExternal, Player};

const GET_VARIABLE: u8 = 0x1C;
const GET_MEMBER: u8 = 0x4E;
const SET_MEMBER: u8 = 0x4F;

fn push_str(out: &mut Vec<u8>, s: &str) {
    out.push(0x96);
    out.extend_from_slice(&((s.len() + 2) as u16).to_le_bytes());
    out.push(0);
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

/// `function() { <body> }` as DefineFunction2 with no parameters.
fn define_function(out: &mut Vec<u8>, body: &[u8]) {
    out.push(0x9B);
    out.extend_from_slice(&((1 + 2 + 2) as u16).to_le_bytes());
    out.push(0);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend_from_slice(body);
}

/// `_root.released = 1`, as a function body.
fn released_body() -> Vec<u8> {
    let mut out = Vec::new();
    push_str(&mut out, "_root");
    out.push(GET_VARIABLE);
    push_str(&mut out, "released");
    out.extend_from_slice(&[0x96, 5, 0, 7, 1, 0, 0, 0]);
    out.push(SET_MEMBER);
    out
}

/// `<path>.onRelease = function() { _root.released = 1 }`, where `path` is a dotted clip path from the root.
fn set_on_release(path: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, part) in path.iter().enumerate() {
        push_str(&mut out, part);
        out.push(if i == 0 { GET_VARIABLE } else { GET_MEMBER });
    }
    push_str(&mut out, "onRelease");
    define_function(&mut out, &released_body());
    out.push(SET_MEMBER);
    out
}

/// A 20 x 20 pixel filled square shape: a clip with it is hit anywhere in the square (its fill, which is what the
/// mouse hits: a shape's bounds alone do not hit).
fn square() -> Character {
    let edge = |dx: i32, dy: i32| ShapeRecord::StraightEdge { dx, dy };
    Character::Shape(Shape {
        bounds: Rect {
            x: 0,
            y: 0,
            width: 400,
            height: 400,
        },
        uses_fill_winding_rule: false,
        fill_styles: vec![FillStyle::Solid([255, 255, 255, 255])],
        line_styles: Vec::new(),
        shape_records: vec![
            ShapeRecord::StyleChange(StyleChange {
                move_to: Some((0, 0)),
                fill_style0: Some(1),
                ..Default::default()
            }),
            edge(400, 0),
            edge(0, 400),
            edge(-400, 0),
            edge(0, -400),
        ],
    })
}

/// A button as a movie clip (character 2) holding the square (character 4): a clip is what the hit test finds.
fn button_characters() -> Vec<(u16, Character)> {
    let button = Sprite {
        frame_count: 1,
        frames: vec![Frame {
            controls: vec![Control::PlaceObject(place(1, 4, "shape", 0.0, 0.0))],
            ..Default::default()
        }],
    };
    vec![(2, Character::Sprite(button)), (4, square())]
}

fn place(depth: u16, character: u16, name: &str, x: f32, y: f32) -> PlaceObject {
    PlaceObject {
        depth,
        character_id: Some(character),
        name: Some(name.to_string()),
        matrix: Some(Matrix {
            // The file's translations are in twips (20 per pixel); the helpers take pixels
            tx: x * 20.0,
            ty: y * 20.0,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn movie(timeline: Vec<Frame>, characters: Vec<(u16, Character)>) -> Movie {
    Movie {
        frame_size: Rect {
            x: 0,
            y: 0,
            width: 400 * 20,
            height: 300 * 20,
        },
        frame_rate: 30.0,
        frame_count: timeline.len() as u16,
        background_color: [0, 0, 0],
        file_attributes: FileAttributes::default(),
        exporter_info: None,
        characters: characters.into_iter().collect::<HashMap<_, _>>(),
        exports: HashMap::new(),
        imports: HashMap::new(),
        timeline,
        scaling_grids: Default::default(),
        warnings: Vec::new(),
    }
}

fn released(player: &mut Player) -> bool {
    matches!(
        player.vm().get_variable("released").expect("released"),
        Value::Number(n) if n == 1.0
    )
}

/// A button on the root: a square at (100, 100) with an onRelease handler set by the first frame's script.
fn root_button() -> Player {
    let frame = Frame {
        controls: vec![
            Control::PlaceObject(place(1, 2, "btn", 100.0, 100.0)),
            Control::DoAction(DoAction {
                actions: set_on_release(&["btn"]),
                has_stop: false,
            }),
        ],
        ..Default::default()
    };
    let m = movie(vec![frame], button_characters());
    Player::new(m, Box::new(NoExternal))
}

#[test]
fn a_button_on_the_root_runs_its_release_handler() {
    let mut player = root_button();
    player.mouse_down(110.0, 110.0);
    player.mouse_up(110.0, 110.0);
    assert!(released(&mut player), "{:?}", player.errors());
}

/// Pass 340: a button is hit on its fill, not in the box around its shape. The shape's bounds are a 20 x 20 pixel
/// square, its fill the lower-left half of it. A press in the upper-right corner (inside the box, off the fill) does not
/// reach the button; a press on the fill does. (The radial's Inspect hit area covered the Gift wedge this way: a release
/// on the wedge ran Inspect.)
#[test]
fn a_press_inside_a_shape_box_but_off_its_fill_is_not_the_button() {
    let half = Character::Shape(Shape {
        bounds: Rect {
            x: 0,
            y: 0,
            width: 400,
            height: 400,
        },
        uses_fill_winding_rule: false,
        fill_styles: vec![FillStyle::Solid([255, 255, 255, 255])],
        line_styles: Vec::new(),
        shape_records: vec![
            ShapeRecord::StyleChange(StyleChange {
                move_to: Some((0, 0)),
                fill_style0: Some(1),
                ..Default::default()
            }),
            ShapeRecord::StraightEdge { dx: 400, dy: 0 },
            ShapeRecord::StraightEdge { dx: -400, dy: 400 },
        ],
    });
    let press_at = |x: f64, y: f64| {
        let frame = Frame {
            controls: vec![
                Control::PlaceObject(place(1, 2, "btn", 100.0, 100.0)),
                Control::DoAction(DoAction {
                    actions: set_on_release(&["btn"]),
                    has_stop: false,
                }),
            ],
            ..Default::default()
        };
        let characters = vec![
            (
                2,
                Character::Sprite(Sprite {
                    frame_count: 1,
                    frames: vec![Frame {
                        controls: vec![Control::PlaceObject(place(1, 4, "shape", 0.0, 0.0))],
                        ..Default::default()
                    }],
                }),
            ),
            (4, half.clone()),
        ];
        let mut player = Player::new(movie(vec![frame], characters), Box::new(NoExternal));
        player.mouse_down(x, y);
        player.mouse_up(x, y);
        released(&mut player)
    };
    assert!(press_at(105.0, 105.0), "on the fill");
    assert!(!press_at(118.0, 118.0), "inside the box, off the fill");
}

#[test]
fn a_button_nested_in_a_clip_runs_its_release_handler() {
    // A panel at (50, 50) holds the button at (50, 50) within it: the button is at (100, 100) on the stage
    let inner = Sprite {
        frame_count: 1,
        frames: vec![Frame {
            controls: vec![Control::PlaceObject(place(1, 2, "btn", 50.0, 50.0))],
            ..Default::default()
        }],
    };
    let frame = Frame {
        controls: vec![
            Control::PlaceObject(place(1, 3, "panel", 50.0, 50.0)),
            Control::DoAction(DoAction {
                actions: set_on_release(&["panel", "btn"]),
                has_stop: false,
            }),
        ],
        ..Default::default()
    };
    let m = movie(
        vec![frame],
        [button_characters(), vec![(3, Character::Sprite(inner))]].concat(),
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    player.mouse_down(110.0, 110.0);
    player.mouse_up(110.0, 110.0);
    assert!(released(&mut player), "{:?}", player.errors());
}

#[test]
fn a_frame_between_the_press_and_the_release_keeps_the_button() {
    let mut player = root_button();
    player.mouse_down(110.0, 110.0);
    player.update(16);
    player.mouse_up(110.0, 110.0);
    assert!(released(&mut player), "{:?}", player.errors());
}

/// `<path>.onRollOver = function() { _root.released = this.enabled }`.
fn set_on_roll_over_reading_enabled(path: &[&str]) -> Vec<u8> {
    let mut body = Vec::new();
    push_str(&mut body, "_root");
    body.push(GET_VARIABLE);
    push_str(&mut body, "released");
    push_str(&mut body, "this");
    body.push(GET_VARIABLE);
    push_str(&mut body, "enabled");
    body.push(GET_MEMBER);
    body.push(SET_MEMBER);
    let mut out = Vec::new();
    for (i, part) in path.iter().enumerate() {
        push_str(&mut out, part);
        out.push(if i == 0 { GET_VARIABLE } else { GET_MEMBER });
    }
    push_str(&mut out, "onRollOver");
    define_function(&mut out, &body);
    out.push(SET_MEMBER);
    out
}

#[test]
fn a_movie_clip_is_enabled_until_a_script_says_otherwise() {
    // The HUD's portraits check `this.enabled` in their hit area's roll-over before calling `onRollOverHitArea`,
    // and never set it: Flash's default (true) must be what they read (pass 230)
    let frame = Frame {
        controls: vec![
            Control::PlaceObject(place(1, 2, "btn", 100.0, 100.0)),
            Control::DoAction(DoAction {
                actions: set_on_roll_over_reading_enabled(&["btn"]),
                has_stop: false,
            }),
        ],
        ..Default::default()
    };
    let m = movie(vec![frame], button_characters());
    let mut player = Player::new(m, Box::new(NoExternal));
    player.mouse_move(110.0, 110.0);
    assert!(
        matches!(
            player.vm().get_variable("released").expect("released"),
            Value::Boolean(true)
        ),
        "{:?}",
        player.errors()
    );
}

/// `<path>.<event> = function(b) { _root.released = b }`: the handler records its button argument.
fn set_handler_recording_button(path: &[&str], event: &str) -> Vec<u8> {
    let mut body = Vec::new();
    push_str(&mut body, "_root");
    body.push(GET_VARIABLE);
    push_str(&mut body, "released");
    push_str(&mut body, "b");
    body.push(GET_VARIABLE);
    body.push(SET_MEMBER);
    let mut out = Vec::new();
    for (i, part) in path.iter().enumerate() {
        push_str(&mut out, part);
        out.push(if i == 0 { GET_VARIABLE } else { GET_MEMBER });
    }
    push_str(&mut out, event);
    // DefineFunction with one parameter, "b"
    out.push(0x9B);
    out.extend_from_slice(&((1 + 2 + 2 + 2) as u16).to_le_bytes());
    out.push(0);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(b"b\0");
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend_from_slice(&body);
    out.push(SET_MEMBER);
    out
}

#[test]
fn a_right_press_and_release_give_the_handler_the_button() {
    // Scaleform's `onPress(button)`: the GUI's buttons tell a right click (their secondary action) from a left one by
    // the argument, so a right press that did not reach the movie opened no item radial menu (pass 230)
    let mut actions = set_handler_recording_button(&["btn"], "onPress");
    actions.extend(set_handler_recording_button(&["btn"], "onRelease"));
    let frame = Frame {
        controls: vec![
            Control::PlaceObject(place(1, 2, "btn", 100.0, 100.0)),
            Control::DoAction(DoAction {
                actions,
                has_stop: false,
            }),
        ],
        ..Default::default()
    };
    let m = movie(vec![frame], button_characters());
    let mut player = Player::new(m, Box::new(NoExternal));
    assert!(player.mouse_down_button(110.0, 110.0, 2));
    let pressed = player.vm().get_variable("released").expect("released");
    assert!(
        matches!(pressed, Value::Number(n) if n == 2.0),
        "{pressed:?} {:?}",
        player.errors()
    );
    // The release is its own call: the press's value is cleared first
    player
        .vm()
        .set_variable("released", Value::Number(0.0))
        .expect("reset");
    player.mouse_up_button(110.0, 110.0, 2);
    let released = player.vm().get_variable("released").expect("released");
    assert!(
        matches!(released, Value::Number(n) if n == 2.0),
        "{released:?}"
    );
    // Off any button, the press is not taken
    assert!(!player.mouse_down_button(300.0, 250.0, 2));
}

/// The value the recording handler last stored, or None when it stored undefined (a plain left press).
fn recorded_button(player: &mut Player) -> Option<f64> {
    match player.vm().get_variable("released").expect("released") {
        Value::Number(n) => Some(n),
        _ => None,
    }
}

#[test]
fn a_second_left_press_close_by_in_time_is_a_double_click() {
    // Scaleform reports a double click as the button plus 4 (the GUI's element code tests `Mouse.LEFT + 4` and sends
    // `onPressHitArea(true)`, which runs the row's DoubleClickAction: a container's "take one", pass 239). A press
    // with no double click passes no argument, as before.
    let frame = Frame {
        controls: vec![
            Control::PlaceObject(place(1, 2, "btn", 100.0, 100.0)),
            Control::DoAction(DoAction {
                actions: set_handler_recording_button(&["btn"], "onPress"),
                has_stop: false,
            }),
        ],
        ..Default::default()
    };
    let m = movie(vec![frame], button_characters());
    let mut player = Player::new(m, Box::new(NoExternal));
    player.update(0);

    player.mouse_down(110.0, 110.0);
    player.mouse_up(110.0, 110.0);
    assert_eq!(
        recorded_button(&mut player),
        None,
        "the first press is a single click"
    );

    player.update(120);
    player.mouse_down(110.0, 110.0);
    player.mouse_up(110.0, 110.0);
    assert_eq!(
        recorded_button(&mut player),
        Some(5.0),
        "the second press within 500 ms is the double click"
    );

    // A press after a double click starts over
    player
        .vm()
        .set_variable("released", Value::Number(0.0))
        .expect("reset");
    player.update(120);
    player.mouse_down(110.0, 110.0);
    player.mouse_up(110.0, 110.0);
    assert_eq!(
        recorded_button(&mut player),
        None,
        "a press after a double click starts over"
    );

    // 600 ms apart is not a double click
    player.update(600);
    player.mouse_down(110.0, 110.0);
    player.mouse_up(110.0, 110.0);
    assert_eq!(
        recorded_button(&mut player),
        None,
        "600 ms apart is not a double click"
    );

    // A press 9 pixels away, within the time, is not a double click (the button covers 100 to 120)
    player.update(100);
    player
        .vm()
        .set_variable("released", Value::Number(0.0))
        .expect("reset");
    player.mouse_down(101.0, 101.0);
    player.mouse_up(101.0, 101.0);
    assert_eq!(
        recorded_button(&mut player),
        None,
        "9 pixels away is not a double click"
    );
}

/// `<path>.onPress = function() { this.startDrag(true) }`.
fn set_on_press_start_drag(path: &[&str]) -> Vec<u8> {
    // this.startDrag(true)
    let mut body = Vec::new();
    body.extend_from_slice(&[0x96, 13, 0, 5, 1, 7, 1, 0, 0, 0, 0]);
    body.extend_from_slice(b"this\0");
    body.push(GET_VARIABLE);
    push_str(&mut body, "startDrag");
    body.push(0x52);
    let mut out = Vec::new();
    for (i, part) in path.iter().enumerate() {
        push_str(&mut out, part);
        out.push(if i == 0 { GET_VARIABLE } else { GET_MEMBER });
    }
    push_str(&mut out, "onPress");
    define_function(&mut out, &body);
    out.push(SET_MEMBER);
    out
}

#[test]
fn a_clip_that_starts_a_drag_follows_the_mouse() {
    let frame = Frame {
        controls: vec![
            Control::PlaceObject(place(1, 2, "btn", 100.0, 100.0)),
            Control::DoAction(DoAction {
                actions: set_on_press_start_drag(&["btn"]),
                has_stop: false,
            }),
        ],
        ..Default::default()
    };
    let m = movie(vec![frame], button_characters());
    let mut player = Player::new(m, Box::new(NoExternal));
    let btn = player.find_by_name("btn")[0];
    player.mouse_down(110.0, 110.0);
    player.mouse_move(160.0, 150.0);
    // Held by its origin: the 20 pixel square's corner is at the mouse
    let [x0, y0, ..] = player.stage_bounds(btn).expect("bounds");
    assert_eq!(
        (x0.round(), y0.round()),
        (160.0, 150.0),
        "{:?}",
        player.errors()
    );
    player.mouse_move(200.0, 120.0);
    let [x0, y0, ..] = player.stage_bounds(btn).expect("bounds");
    assert_eq!((x0.round(), y0.round()), (200.0, 120.0));
}
