//! The width of a clip that holds an auto-sized text field: a TextField with autoSize reports its text's extent, so
//! the clip around it (an element of the journal's rows) is as wide as its text. TruncateToWidth, which the movies
//! run on such an element, depends on this (it strips words while `_width` is above the limit).

use std::collections::HashMap;

use flash::avm::Value;
use flash::gfx::{
    Character, Control, DoAction, EditText, FileAttributes, Font, Frame, Glyph, Matrix, Movie,
    PlaceObject, Rect, Sprite,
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

/// `field.autoSize = <value>`, where `field` is a clip path from the root.
fn set_auto_size(path: &[&str], value: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, part) in path.iter().enumerate() {
        push_str(&mut out, part);
        out.push(if i == 0 { GET_VARIABLE } else { GET_MEMBER });
    }
    push_str(&mut out, "autoSize");
    push_str(&mut out, value);
    out.push(SET_MEMBER);
    out
}

/// A font whose every glyph advances one em (20480 glyph units), so a character is `size` pixels wide.
fn em_font() -> Character {
    let glyphs = ["A", "B", "C"]
        .iter()
        .map(|c| Glyph {
            code: c.as_bytes()[0] as u16,
            advance: Some(20480),
            bounds: None,
            shape_records: Vec::new(),
        })
        .collect();
    Character::Font(Font {
        name: "test".to_string(),
        bold: false,
        italic: false,
        glyphs,
        kerning_codes: Vec::new(),
        ascent: None,
        descent: None,
        leading: None,
    })
}

fn field(auto: bool) -> Character {
    Character::EditText(EditText {
        bounds: Rect {
            x: 0,
            y: 0,
            width: 4000,
            height: 300,
        },
        word_wrap: false,
        multi_line: false,
        password: false,
        read_only: false,
        autosize: auto,
        no_select: false,
        html: false,
        border: false,
        use_outlines: false,
        variable_name: String::new(),
        font_class: None,
        font_id: Some(5),
        // 240 twips: a 12 pixel font, so one em is 12 pixels
        font_height: Some(240),
        text_color: None,
        max_length: None,
        initial_text: Some("AB".to_string()),
        layout: None,
    })
}

/// A holder clip (instance "holder", character 3) with a text field (instance "field", character 4) at its origin.
fn movie(auto: bool, setup: Vec<u8>) -> Movie {
    let holder = Sprite {
        frame_count: 1,
        frames: vec![Frame {
            controls: vec![Control::PlaceObject(PlaceObject {
                depth: 1,
                character_id: Some(4),
                name: Some("field".to_string()),
                matrix: Some(Matrix::default()),
                ..Default::default()
            })],
            ..Default::default()
        }],
    };
    let root = Frame {
        controls: vec![
            Control::PlaceObject(PlaceObject {
                depth: 1,
                character_id: Some(3),
                name: Some("holder".to_string()),
                matrix: Some(Matrix::default()),
                ..Default::default()
            }),
            Control::DoAction(DoAction {
                actions: setup,
                has_stop: false,
            }),
        ],
        ..Default::default()
    };
    let characters: HashMap<u16, Character> = [
        (3, Character::Sprite(holder)),
        (4, field(auto)),
        (5, em_font()),
    ]
    .into_iter()
    .collect();
    Movie {
        frame_size: Rect {
            x: 0,
            y: 0,
            width: 400 * 20,
            height: 300 * 20,
        },
        frame_rate: 30.0,
        frame_count: 1,
        background_color: [0, 0, 0],
        file_attributes: FileAttributes::default(),
        exporter_info: None,
        characters,
        exports: HashMap::new(),
        imports: HashMap::new(),
        timeline: vec![root],
        scaling_grids: Default::default(),
        warnings: Vec::new(),
    }
}

fn number(player: &mut Player, expression: &str) -> f64 {
    match player.vm().get_variable(expression).expect("the variable") {
        Value::Number(n) => n,
        other => panic!("{expression} is not a number: {other:?}"),
    }
}

#[test]
fn an_auto_sized_field_makes_its_holder_as_wide_as_its_text() {
    // "AB" is two em, 24 pixels; the box is 200 pixels wide, which the holder does not take once it is auto-sized
    let setup = set_auto_size(&["holder", "field"], "left");
    let mut player = Player::new(movie(true, setup), Box::new(NoExternal));
    assert_eq!(number(&mut player, "holder._width"), 24.0);
}

#[test]
fn a_field_without_auto_size_keeps_its_box() {
    let mut player = Player::new(movie(false, Vec::new()), Box::new(NoExternal));
    assert_eq!(number(&mut player, "holder._width"), 200.0);
}

#[test]
fn turning_auto_size_off_gives_the_box_back() {
    let setup = set_auto_size(&["holder", "field"], "none");
    let mut player = Player::new(movie(true, setup), Box::new(NoExternal));
    assert_eq!(number(&mut player, "holder._width"), 200.0);
}
