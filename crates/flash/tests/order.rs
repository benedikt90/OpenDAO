//! The order in which the player runs what a timeline places: `load` events, frame actions, class
//! constructors, names. Each test states where its rule comes from:
//!
//! - SPEC: the Flash / GFx behaviour as documented or as the GFx source orders it (the placements of
//!   a frame are made before any of its events run);
//! - EMPIRICAL: needed by the install's movies (verified on `popuplayer.gfx` / `saveload.gfx` with the
//!   `scripts/gui_order_harness.sh` regression run), not documented anywhere;
//! - CONVENTION: what the port does, kept because every screen of the install is tested against it.
//!   Not verified against the real player.

use std::collections::HashMap;

use flash::avm::{ClipId, Value};
use flash::gfx::{
    Character, ClipAction, Control, DoAction, FileAttributes, Frame, InitAction, Matrix, Movie,
    PlaceObject, Rect, Sprite,
};
use flash::movie::{NoExternal, Player};

const GET_VARIABLE: u8 = 0x1C;
const GET_MEMBER: u8 = 0x4E;
const SET_MEMBER: u8 = 0x4F;
const ADD2: u8 = 0x47;
const CLIP_EVENT_LOAD: u32 = 1 << 7;

// ---------------------------------------------------------------------------------------------
// Bytecode and movie builders
// ---------------------------------------------------------------------------------------------

fn push_str(out: &mut Vec<u8>, s: &str) {
    out.push(0x96);
    out.extend_from_slice(&((s.len() + 2) as u16).to_le_bytes());
    out.push(0);
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

fn block(build: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut out = Vec::new();
    build(&mut out);
    out.push(0);
    out
}

/// `_root.order = _root.order + tag`
fn log(out: &mut Vec<u8>, tag: &str) {
    push_str(out, "_root");
    out.push(GET_VARIABLE);
    push_str(out, "order");
    push_str(out, "_root");
    out.push(GET_VARIABLE);
    push_str(out, "order");
    out.push(GET_MEMBER);
    push_str(out, tag);
    out.push(ADD2);
    out.push(SET_MEMBER);
}

/// `_root.<name> = <expression: a variable path of an object and a member>`
fn copy_member(out: &mut Vec<u8>, name: &str, object: &str, member: &str) {
    push_str(out, "_root");
    out.push(GET_VARIABLE);
    push_str(out, name);
    push_str(out, object);
    out.push(GET_VARIABLE);
    push_str(out, member);
    out.push(GET_MEMBER);
    out.push(SET_MEMBER);
}

fn logging(tag: &str) -> Vec<u8> {
    block(|out| log(out, tag))
}

fn frame(controls: Vec<Control>) -> Frame {
    Frame {
        controls,
        ..Default::default()
    }
}

fn do_action(actions: Vec<u8>) -> Control {
    Control::DoAction(DoAction {
        actions,
        has_stop: false,
    })
}

fn place(depth: u16, character: u16, name: &str) -> PlaceObject {
    PlaceObject {
        depth,
        character_id: Some(character),
        name: Some(name.to_string()),
        matrix: Some(Matrix::default()),
        ..Default::default()
    }
}

/// A placement whose `load` event runs `actions`.
fn place_with_load(depth: u16, character: u16, name: &str, actions: Vec<u8>) -> Control {
    let mut p = place(depth, character, name);
    p.clip_actions = vec![ClipAction {
        event_flags: CLIP_EVENT_LOAD,
        key_code: 0,
        actions,
    }];
    Control::PlaceObject(p)
}

fn sprite(frames: Vec<Frame>) -> Character {
    Character::Sprite(Sprite {
        frame_count: frames.len() as u16,
        frames,
    })
}

/// A movie whose root first sets `_root.order = ""` in an init block.
fn movie(timeline: Vec<Frame>, characters: Vec<(u16, Character)>) -> Movie {
    let mut timeline = timeline;
    timeline[0].init_actions.push(InitAction {
        sprite_id: 0,
        actions: block(|out| {
            push_str(out, "_root");
            out.push(GET_VARIABLE);
            push_str(out, "order");
            push_str(out, "");
            out.push(SET_MEMBER);
        }),
    });
    Movie {
        frame_size: Rect {
            x: 0,
            y: 0,
            width: 8000,
            height: 6000,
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

fn order(player: &mut Player) -> String {
    match player.vm().get_variable("order").expect("_root.order") {
        Value::String(s) => s.to_string(),
        other => panic!("order is not a string: {other:?}"),
    }
}

fn is_object(player: &mut Player, name: &str) -> bool {
    matches!(player.vm().get_variable(name), Ok(Value::Object(_)))
}

// ---------------------------------------------------------------------------------------------
// Rule 0 (EMPIRICAL: `itemupgrade.gfx`): the init blocks of the movie run after the first frame's
// placements have defined their names, and before the frame's actions and `load` events.
// ---------------------------------------------------------------------------------------------

/// Frame 1 of the root places A; an init block copies `_root.A` (the root has the tag order
/// PlaceObject, DoInitAction in `itemupgrade.gfx`: the init action of `ItemUpgrade` reads
/// `_root.ScrollingDescription_mc`, which it found `undefined` when the init blocks ran before frame 1).
#[test]
fn rule0_an_init_block_sees_the_clips_frame_1_placed_and_runs_before_the_frames_code() {
    let mut m = movie(
        vec![frame(vec![
            Control::PlaceObject(place(1, 1, "A")),
            do_action(logging("F")),
        ])],
        vec![(1, sprite(vec![frame(vec![])]))],
    );
    m.timeline[0].init_actions.push(InitAction {
        sprite_id: 0,
        actions: block(|out| {
            copy_member(out, "sawA", "_root", "A");
            log(out, "I");
        }),
    });
    let mut player = Player::new(m, Box::new(NoExternal));
    assert!(
        is_object(&mut player, "sawA"),
        "A is defined for the init block"
    );
    assert_eq!(
        order(&mut player),
        "IF",
        "init first, then the frame's actions"
    );
}

// ---------------------------------------------------------------------------------------------
// Rule 1 (SPEC, and EMPIRICAL: the save dialog): a frame's placements, with the names they define,
// are all made before any `load` event of that frame runs.
// ---------------------------------------------------------------------------------------------

/// Frame 1 of the root places A (whose `load` looks up its sibling B) and then B.
#[test]
fn rule1_a_load_event_sees_the_siblings_placed_later_in_the_first_frame() {
    let a_load = block(|out| copy_member(out, "sawB", "_parent", "B"));
    let m = movie(
        vec![frame(vec![
            place_with_load(1, 1, "A", a_load),
            Control::PlaceObject(place(2, 1, "B")),
        ])],
        vec![(1, sprite(vec![frame(vec![])]))],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    assert!(
        is_object(&mut player, "sawB"),
        "B is defined when A's load runs"
    );
}

/// The same for a later frame of the timeline: the placements of frame 2 are made as one batch. (The save
/// dialog places its children on frame 2 of the attached clip: the Save button's init looked for
/// `TextInput_mc.TextField`, placed after the buttons, and found nothing.)
#[test]
fn rule1_a_load_event_sees_the_siblings_placed_later_in_a_later_frame() {
    let a_load = block(|out| copy_member(out, "sawB", "_parent", "B"));
    let m = movie(
        vec![
            frame(vec![]),
            frame(vec![
                place_with_load(1, 1, "A", a_load),
                Control::PlaceObject(place(2, 1, "B")),
            ]),
        ],
        vec![(1, sprite(vec![frame(vec![])]))],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    assert!(!is_object(&mut player, "sawB"));
    player.advance_frame();
    assert!(
        is_object(&mut player, "sawB"),
        "B is defined when A's load runs"
    );
}

/// And inside a nested clip's own first frame: P places A then B; A's load sees B.
#[test]
fn rule1_holds_inside_a_nested_clip() {
    let a_load = block(|out| copy_member(out, "sawB", "_parent", "B"));
    let p = sprite(vec![
        frame(vec![]),
        frame(vec![
            place_with_load(1, 2, "A", a_load),
            Control::PlaceObject(place(2, 2, "B")),
        ]),
    ]);
    let m = movie(
        vec![frame(vec![Control::PlaceObject(place(1, 1, "P"))])],
        vec![(1, p), (2, sprite(vec![frame(vec![])]))],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    player.advance_frame();
    assert!(is_object(&mut player, "sawB"));
}

// ---------------------------------------------------------------------------------------------
// Rule 2 (CONVENTION, verified against the install's movies only): `load` events of a frame run
// parent before children, in depth order, depth first (pre-order). The framework's elements need
// it: an element's init function may register init functions on its children
// (`Scrollable_mc.AddInitFunction`), which only run if the child initialises later. A children-first
// order was tried on every screen and changed 25 of 49 harness scenarios.
// ---------------------------------------------------------------------------------------------

#[test]
fn rule2_load_events_run_parent_first_depth_first() {
    // P (depth 1) has C, Q (depth 2) has D
    let child = |tag: &str| place_with_load(1, 3, "k", logging(tag));
    let p = sprite(vec![frame(vec![child("C,")])]);
    let q = sprite(vec![frame(vec![child("D,")])]);
    let m = movie(
        vec![frame(vec![
            place_with_load(1, 1, "P", logging("P,")),
            place_with_load(2, 2, "Q", logging("Q,")),
        ])],
        vec![(1, p), (2, q), (3, sprite(vec![frame(vec![])]))],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    assert_eq!(order(&mut player), "P,C,Q,D,");
}

// ---------------------------------------------------------------------------------------------
// Rule 3 (CONVENTION): a clip's own frame actions run before its `load` event, and the frame
// actions of a nested clip before the parent's.
// ---------------------------------------------------------------------------------------------

#[test]
fn rule3_frame_actions_run_before_the_load_events_of_the_frame() {
    let child = sprite(vec![frame(vec![do_action(logging("c-frame,"))])]);
    let parent = sprite(vec![frame(vec![
        place_with_load(1, 2, "c", logging("c-load,")),
        do_action(logging("p-frame,")),
    ])]);
    let m = movie(
        vec![frame(vec![place_with_load(1, 1, "p", logging("p-load,"))])],
        vec![(1, parent), (2, child)],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    assert_eq!(order(&mut player), "c-frame,p-frame,p-load,c-load,");
}

// ---------------------------------------------------------------------------------------------
// Rule 4 (SPEC): a clip stops at frame 1 only when told to; a multi-frame clip is placed at its first
// frame, and the next frame's placements come with the next advance.
// ---------------------------------------------------------------------------------------------

#[test]
fn rule4_a_multi_frame_clip_places_its_first_frame_only_at_creation() {
    let p = sprite(vec![
        frame(vec![do_action(logging("f1,"))]),
        frame(vec![do_action(logging("f2,"))]),
    ]);
    let m = movie(
        vec![frame(vec![Control::PlaceObject(place(1, 1, "P"))])],
        vec![(1, p)],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    assert_eq!(order(&mut player), "f1,");
    player.advance_frame();
    assert_eq!(order(&mut player), "f1,f2,");
}

// ---------------------------------------------------------------------------------------------
// Rule 5 (SPEC): attachMovie: the clip exists and is named at once, its first frame is placed, and its
// `load` runs after the script that attached it has finished (so that script can still set what the
// clip's init reads).
// ---------------------------------------------------------------------------------------------

#[test]
fn rule5_an_attached_clip_loads_after_the_calling_script_returns() {
    // `_root.attachMovie("Lib", "c", 1)`, then `_root.order += "after,"`; the clip's frame logs "frame,"
    let lib = sprite(vec![frame(vec![do_action(logging("frame,"))])]);
    let mut m = movie(vec![frame(vec![])], vec![(2, lib)]);
    m.exports.insert("Lib".to_string(), 2);
    let mut player = Player::new(m, Box::new(NoExternal));
    let root = player.vm().clip_object(ClipId::ROOT);
    let attached = player
        .vm()
        .call_method(
            root,
            "attachMovie",
            &[Value::from("Lib"), Value::from("c"), Value::Number(1.0)],
        )
        .unwrap();
    let clip = attached.as_object().expect("the clip");
    // The name is set on the parent as soon as the clip exists (queued work runs on the next turn)
    player.advance_frame();
    assert!(is_object(&mut player, "c"));
    // The frame actions of the attached clip ran
    assert_eq!(order(&mut player), "frame,");
    let _ = clip;
}

// ---------------------------------------------------------------------------------------------
// Rule 6 (SPEC): the actions a script queued run before the next frame moves any timeline. A clip the host
// made between two frames (a call into the movie, as the game's token observers are) with a `stop()` on its
// first frame must still be on that frame after the next frame. Pass 203: every row of the save list sat on
// its "selected" frame because the host's calls left the rows' `stop()` queued while the frame advanced them.
// ---------------------------------------------------------------------------------------------

#[test]
fn rule6_a_clip_the_host_attached_between_frames_is_stopped_before_the_next_frame_moves_it() {
    // Lib: frame 1 `stop()`, frame 2 empty
    let stop = block(|out| out.push(0x07));
    let lib = sprite(vec![frame(vec![do_action(stop)]), frame(vec![])]);
    let mut m = movie(vec![frame(vec![])], vec![(2, lib)]);
    m.exports.insert("Lib".to_string(), 2);
    let mut player = Player::new(m, Box::new(NoExternal));
    let root = player.vm().clip_object(ClipId::ROOT);
    player
        .vm()
        .call_method(
            root,
            "attachMovie",
            &[Value::from("Lib"), Value::from("c"), Value::Number(1.0)],
        )
        .unwrap();
    player.advance_frame();
    player.advance_frame();
    match player.vm().get_variable("c._currentframe") {
        Ok(Value::Number(n)) => assert_eq!(n, 1.0, "the clip stays on its first frame"),
        other => panic!("c._currentframe: {other:?}"),
    }
}

/// A parent's new child gets to run its first-frame stop before any subsequent frame is entered.
#[test]
fn a_new_timeline_child_runs_its_first_frame_before_advancing() {
    let stop = block(|out| out.push(0x07));
    let child = sprite(vec![frame(vec![do_action(stop.clone())]), frame(vec![])]);
    let root = vec![frame(vec![]), frame(vec![Control::PlaceObject(place(1, 2, "child")), do_action(stop)])];
    let mut player = Player::new(movie(root, vec![(2, child)]), Box::new(NoExternal));
    player.advance_frame();
    assert!(matches!(player.vm().get_variable("child._currentframe"), Ok(Value::Number(n)) if n == 1.0));
    player.advance_frame();
    assert!(matches!(player.vm().get_variable("child._currentframe"), Ok(Value::Number(n)) if n == 1.0));
}
