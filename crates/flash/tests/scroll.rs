//! A TextField's `scroll`, `maxscroll` and `bottomScroll`. The journal's description scrollbar sets its range from
//! `maxscroll - 1` (ScrollableTextLines.UpdateScrollValues). Without `maxscroll` the range was NaN, and the two-way
//! Binding between the scrollbar's and the slider's ConstrainedInteger (`SetValue` copies the bounds, and copies again
//! while `m_UpperBound != other.m_UpperBound`, which is true of NaN against NaN) never ended: the codex tab hung.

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
const SET_VARIABLE: u8 = 0x1D;
const SUBTRACT: u8 = 0x0B;

fn push_str(out: &mut Vec<u8>, s: &str) {
    out.push(0x96);
    out.extend_from_slice(&((s.len() + 2) as u16).to_le_bytes());
    out.push(0);
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

/// `upper = holder.field.maxscroll - 1`: what ScrollableTextLines.UpdateScrollValues hands to SetUpperBound.
fn upper_bound() -> Vec<u8> {
    let mut out = Vec::new();
    push_str(&mut out, "upper");
    push_str(&mut out, "holder");
    out.push(GET_VARIABLE);
    push_str(&mut out, "field");
    out.push(GET_MEMBER);
    push_str(&mut out, "maxscroll");
    out.push(GET_MEMBER);
    out.push(0x96);
    out.extend_from_slice(&5u16.to_le_bytes());
    out.push(7);
    out.extend_from_slice(&1i32.to_le_bytes());
    out.push(SUBTRACT);
    out.push(SET_VARIABLE);
    out
}

/// `holder.field.scroll = <line>`.
fn set_scroll(line: i32) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, part) in ["holder", "field"].iter().enumerate() {
        push_str(&mut out, part);
        out.push(if i == 0 { GET_VARIABLE } else { GET_MEMBER });
    }
    push_str(&mut out, "scroll");
    out.push(0x96);
    out.extend_from_slice(&5u16.to_le_bytes());
    out.push(7);
    out.extend_from_slice(&line.to_le_bytes());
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

fn field() -> Character {
    Character::EditText(EditText {
        bounds: Rect {
            x: 0,
            y: 0,
            width: 4000,
            height: 1000,
        },
        word_wrap: true,
        multi_line: true,
        password: false,
        read_only: false,
        autosize: false,
        no_select: false,
        html: false,
        border: false,
        use_outlines: false,
        variable_name: String::new(),
        font_class: None,
        font_id: Some(5),
        // 240 twips: a 12 pixel font, 14.4 pixels a line; the box is 50 pixels high, so 3 lines show at once
        font_height: Some(240),
        text_color: None,
        max_length: None,
        initial_text: Some("A\nB\nC\nA\nB".to_string()),
        layout: None,
    })
}

/// A holder clip (instance "holder", character 3) with a text field (instance "field", character 4) at its origin.
fn movie(setup: Vec<u8>) -> Movie {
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
    let characters: HashMap<u16, Character> =
        [(3, Character::Sprite(holder)), (4, field()), (5, em_font())]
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
fn a_field_has_a_scroll_range_from_its_lines() {
    // five lines, three of them fit: scroll runs 1 to 3
    let mut player = Player::new(movie(upper_bound()), Box::new(NoExternal));
    assert_eq!(number(&mut player, "holder.field.maxscroll"), 3.0);
    assert_eq!(number(&mut player, "holder.field.scroll"), 1.0);
    assert_eq!(number(&mut player, "holder.field.bottomScroll"), 3.0);
    // the number the journal's scrollbar takes its upper bound from (it was NaN)
    assert_eq!(number(&mut player, "upper"), 2.0);
}

#[test]
fn scrolling_a_field_moves_its_window_and_stops_at_the_end() {
    let mut player = Player::new(movie(set_scroll(2)), Box::new(NoExternal));
    assert_eq!(number(&mut player, "holder.field.scroll"), 2.0);
    assert_eq!(number(&mut player, "holder.field.bottomScroll"), 4.0);
    let mut player = Player::new(movie(set_scroll(99)), Box::new(NoExternal));
    assert_eq!(number(&mut player, "holder.field.scroll"), 3.0);
    assert_eq!(number(&mut player, "holder.field.bottomScroll"), 5.0);
}

/// The scroll is part of what is drawn (pass 662): the draw item of a field carries its top line, kept within its
/// range, and the viewer leaves the lines above it out.
#[test]
fn the_draw_item_of_a_field_carries_its_top_line() {
    use flash::movie::Content;
    let top = |setup: Vec<u8>| {
        let player = Player::new(movie(setup), Box::new(NoExternal));
        player
            .draw_list()
            .iter()
            .find_map(|item| match &item.content {
                Content::Text(text) => Some(text.scroll),
                _ => None,
            })
            .expect("the field's draw item")
    };
    assert_eq!(top(Vec::new()), 1);
    assert_eq!(top(set_scroll(2)), 2);
    assert_eq!(top(set_scroll(99)), 3, "kept within maxscroll");
}
