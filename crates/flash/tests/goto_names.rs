//! gotoAndPlay places the target frame's clips and names them at once, as attachMovie does: the rest of the script
//! that jumped finds them by name (SPEC). The item examine screen (`itemexamine.gfx`) jumps to its "left" or "right"
//! frame in `StartScene` and then sets `Contents_mc.ItemHeader_mc_init` on the clip that frame placed. With the name
//! still unset, the init function was lost, the header never registered, and the page kept its placeholders
//! ("Lorem ipsum", "Light Armor +2"; pass 235).

use std::collections::HashMap;

use flash::avm::Value;
use flash::gfx::{
    Character, Control, DoAction, FileAttributes, Frame, InitAction, Matrix, Movie, PlaceObject,
    Rect, Sprite,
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

/// `_root.seen = _root.C` after `_root.gotoAndPlay("b")`.
fn jump_then_read() -> Vec<u8> {
    let mut out = Vec::new();
    push_str(&mut out, "b");
    out.extend_from_slice(&[0x96, 5, 0, 7, 1, 0, 0, 0]);
    push_str(&mut out, "_root");
    out.push(GET_VARIABLE);
    push_str(&mut out, "gotoAndPlay");
    out.push(CALL_METHOD);
    out.push(POP);
    push_str(&mut out, "_root");
    out.push(GET_VARIABLE);
    push_str(&mut out, "seen");
    push_str(&mut out, "_root");
    out.push(GET_VARIABLE);
    push_str(&mut out, "C");
    out.push(GET_MEMBER);
    out.push(SET_MEMBER);
    out.push(0);
    out
}

fn movie() -> Movie {
    let c = Character::Sprite(Sprite {
        frame_count: 1,
        frames: vec![Frame::default()],
    });
    let jump = Frame {
        labels: vec!["a".to_string()],
        init_actions: vec![InitAction {
            sprite_id: 0,
            actions: {
                // _root.seen = 0
                let mut out = Vec::new();
                push_str(&mut out, "_root");
                out.push(GET_VARIABLE);
                push_str(&mut out, "seen");
                out.extend_from_slice(&[0x96, 5, 0, 7, 0, 0, 0, 0]);
                out.push(SET_MEMBER);
                out.push(0);
                out
            },
        }],
        controls: vec![Control::DoAction(DoAction {
            actions: jump_then_read(),
            has_stop: false,
        })],
    };
    let target = Frame {
        labels: vec!["b".to_string()],
        controls: vec![Control::PlaceObject(PlaceObject {
            depth: 1,
            character_id: Some(1),
            name: Some("C".to_string()),
            matrix: Some(Matrix::default()),
            ..Default::default()
        })],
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
        frame_count: 2,
        background_color: [0, 0, 0],
        file_attributes: FileAttributes::default(),
        exporter_info: None,
        characters: HashMap::from([(1, c)]),
        exports: HashMap::new(),
        imports: HashMap::new(),
        timeline: vec![jump, target],
        scaling_grids: Default::default(),
        warnings: Vec::new(),
    }
}

#[test]
fn a_clip_a_goto_placed_is_named_for_the_rest_of_the_script() {
    let mut player = Player::new(movie(), Box::new(NoExternal));
    player.advance_frame();
    assert!(
        matches!(player.vm().get_variable("seen"), Ok(Value::Object(_))),
        "the script that jumped saw C: {:?}",
        player.vm().get_variable("seen")
    );
}
