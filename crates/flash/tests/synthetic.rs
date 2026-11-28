//! Movie runtime tests on small movies built in code, so they need no game data.
//!
//! Covers text fields (text and htmlText), onClipEvent handlers, getBounds and localToGlobal,
//! attachMovie with an init object, the fscommand return value, and the tessellation cache.

use std::collections::HashMap;
use std::rc::Rc;

use flash::avm::{ClipId, HostValue, ObjectId, Value};
use flash::gfx::{
    Character, ClipAction, Control, DoAction, EditText, FileAttributes, Font, Frame, Matrix, Movie,
    PlaceObject, Rect, Shape, Sprite,
};
use flash::movie::{
    Affine, ColorTransform, Content, DrawItem, ExternalHandler, NoExternal, Player, TextContent,
};
use flash::tess::TessCache;

const GET_VARIABLE: u8 = 0x1C;
const SET_MEMBER: u8 = 0x4F;

// ---------------------------------------------------------------------------------------------
// Bytecode helpers
// ---------------------------------------------------------------------------------------------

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

/// Bytecode for `object.member = value`, where `object` is a variable name.
fn set_member_str(out: &mut Vec<u8>, object: &str, member: &str, value: &str) {
    push_str(out, object);
    out.push(GET_VARIABLE);
    push_str(out, member);
    push_str(out, value);
    out.push(SET_MEMBER);
}

/// Bytecode for `_root.name = n`.
fn set_root_number(out: &mut Vec<u8>, name: &str, n: u32) {
    push_str(out, "_root");
    out.push(GET_VARIABLE);
    push_str(out, name);
    push_int(out, n);
    out.push(SET_MEMBER);
}

/// A block of bytecode, with its terminating END action.
fn block(build: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut out = Vec::new();
    build(&mut out);
    out.push(0);
    out
}

// ---------------------------------------------------------------------------------------------
// Movie builders
// ---------------------------------------------------------------------------------------------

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

fn place(depth: u16, character: u16, name: &str, x: f32, y: f32) -> PlaceObject {
    PlaceObject {
        depth,
        character_id: Some(character),
        name: Some(name.to_string()),
        matrix: Some(Matrix {
            tx: x,
            ty: y,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn edit_text(bounds: Rect, font: Option<u16>) -> Character {
    Character::EditText(EditText {
        bounds,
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
        font_id: font,
        font_height: Some(240),
        text_color: None,
        max_length: None,
        initial_text: None,
        layout: None,
    })
}

fn sprite(frames: Vec<Frame>) -> Character {
    Character::Sprite(Sprite {
        frame_count: frames.len() as u16,
        frames,
    })
}

fn movie(
    timeline: Vec<Frame>,
    characters: Vec<(u16, Character)>,
    exports: &[(&str, u16)],
) -> Movie {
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
        exports: exports
            .iter()
            .map(|(name, id)| (name.to_string(), *id))
            .collect(),
        imports: HashMap::new(),
        timeline,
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

fn string(player: &mut Player, expression: &str) -> String {
    match player.vm().get_variable(expression).expect("the variable") {
        Value::String(s) => s.to_string(),
        other => panic!("{expression} is not a string: {other:?}"),
    }
}

fn text_items(player: &Player) -> Vec<TextContent> {
    player
        .draw_list()
        .into_iter()
        .filter_map(|item| match item.content {
            Content::Text(text) => Some(text),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Text fields
// ---------------------------------------------------------------------------------------------

#[test]
fn text_field_text_and_html_text() {
    let m = movie(
        vec![frame(vec![
            Control::PlaceObject(place(1, 1, "t", 0.0, 0.0)),
            do_action(block(|out| set_member_str(out, "t", "text", "Hello"))),
            do_action(block(|out| {
                set_member_str(out, "t", "htmlText", "<b>A</b> &amp; B")
            })),
        ])],
        vec![
            (
                1,
                edit_text(
                    Rect {
                        x: 0,
                        y: 0,
                        width: 4000,
                        height: 600,
                    },
                    Some(3),
                ),
            ),
            (3, Character::Font(font("LibFont"))),
        ],
        &[],
    );
    let mut player = Player::new(m, Box::new(NoExternal));

    // htmlText is stripped for display, and read back as given
    let texts = text_items(&player);
    assert_eq!(texts.len(), 1);
    assert_eq!(texts[0].text, "A & B");
    assert_eq!(texts[0].font, Some(3));
    assert_eq!(texts[0].font_name.as_deref(), Some("LibFont"));
    assert_eq!(string(&mut player, "t.text"), "A & B");
    assert_eq!(string(&mut player, "t.htmlText"), "<b>A</b> &amp; B");

    // Assigning text replaces the shown text, and htmlText then reads back escaped
    let t = player.vm().get_variable("t").unwrap().as_object().unwrap();
    player
        .vm()
        .set_member(t, "text", Value::from("x<y"))
        .unwrap();
    assert_eq!(text_items(&player)[0].text, "x<y");
    assert_eq!(string(&mut player, "t.htmlText"), "x&lt;y");
}

#[test]
fn text_field_reads_scaleform_shadow_style_and_colour() {
    let m = movie(
        vec![frame(vec![Control::PlaceObject(place(
            1, 1, "t", 0.0, 0.0,
        ))])],
        vec![(
            1,
            edit_text(
                Rect {
                    x: 0,
                    y: 0,
                    width: 4000,
                    height: 600,
                },
                None,
            ),
        )],
        &[],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    let t = player.vm().get_variable("t").unwrap().as_object().unwrap();
    player
        .vm()
        .set_member(t, "shadowStyle", Value::from("s{0,-1}{1,0}{-1,1}"))
        .unwrap();
    player
        .vm()
        .set_member(t, "shadowColor", Value::Number(0x201008 as f64))
        .unwrap();

    let texts = text_items(&player);
    assert_eq!(
        texts[0].shadow_offsets.as_ref(),
        &[[0.0, -1.0], [1.0, 0.0], [-1.0, 1.0]]
    );
    assert_eq!(texts[0].shadow_color, [32, 16, 8, 255]);

    player
        .vm()
        .set_member(t, "shadowStyle", Value::Null)
        .unwrap();
    assert!(text_items(&player)[0].shadow_offsets.is_empty());
}

#[test]
fn create_text_field_gets_text_properties() {
    let m = movie(vec![frame(vec![])], vec![], &[]);
    let mut player = Player::new(m, Box::new(NoExternal));
    let root = player.vm().clip_object(ClipId::ROOT);
    let field = player
        .vm()
        .call_method(
            root,
            "createTextField",
            &[
                Value::from("u"),
                Value::Number(2.0),
                Value::Number(5.0),
                Value::Number(6.0),
                Value::Number(100.0),
                Value::Number(20.0),
            ],
        )
        .unwrap()
        .as_object()
        .expect("a text field");
    player
        .vm()
        .set_member(field, "text", Value::from("Dyn"))
        .unwrap();
    player
        .vm()
        .set_member(field, "_x", Value::Number(50.0))
        .unwrap();

    let texts = text_items(&player);
    assert_eq!(texts.len(), 1);
    assert_eq!(texts[0].text, "Dyn");
    let item = player.draw_list().remove(0);
    assert!(
        (item.transform.tx - 50.0).abs() < 1e-4,
        "the text field moved to x=50, got {}",
        item.transform.tx
    );
}

fn font(name: &str) -> Font {
    Font {
        name: name.to_string(),
        bold: false,
        italic: false,
        glyphs: Vec::new(),
        kerning_codes: Vec::new(),
        ascent: None,
        descent: None,
        leading: None,
    }
}

// ---------------------------------------------------------------------------------------------
// onClipEvent
// ---------------------------------------------------------------------------------------------

#[test]
fn clip_events_run_for_load_and_mouse_down() {
    const LOAD: u32 = 1 << 7;
    const MOUSE_DOWN: u32 = 1 << 3;
    let clip_actions = vec![
        ClipAction {
            event_flags: LOAD,
            key_code: 0,
            actions: block(|out| set_root_number(out, "loaded", 1)),
        },
        ClipAction {
            event_flags: MOUSE_DOWN,
            key_code: 0,
            actions: block(|out| set_root_number(out, "down", 1)),
        },
    ];
    let mut placed = place(1, 2, "s", 0.0, 0.0);
    placed.clip_actions = clip_actions;
    let m = movie(
        vec![frame(vec![Control::PlaceObject(placed)])],
        vec![(2, sprite(vec![frame(vec![])]))],
        &[],
    );
    let mut player = Player::new(m, Box::new(NoExternal));

    assert_eq!(number(&mut player, "loaded"), 1.0);
    assert!(player.vm().get_variable("down").unwrap().is_undefined());

    player.mouse_down(5.0, 5.0);
    assert_eq!(number(&mut player, "down"), 1.0);
    assert!(player.errors().is_empty(), "{:?}", player.errors());
}

const GET_MEMBER: u8 = 0x4E;

/// `_root.dest = <variable src, visible from the running clip>`.
fn copy_variable(out: &mut Vec<u8>, dest: &str, src: &str) {
    push_str(out, "_root");
    out.push(GET_VARIABLE);
    push_str(out, dest);
    push_str(out, src);
    out.push(GET_VARIABLE);
    out.push(SET_MEMBER);
}

/// `_root.dest = _root.src`, for a clip that does not see the root's variables by name.
fn copy_root_variable(out: &mut Vec<u8>, dest: &str, src: &str) {
    push_str(out, "_root");
    out.push(GET_VARIABLE);
    push_str(out, dest);
    push_str(out, "_root");
    out.push(GET_VARIABLE);
    push_str(out, src);
    out.push(GET_MEMBER);
    out.push(SET_MEMBER);
}

#[test]
fn parent_onload_runs_first_and_sees_its_children() {
    // A parent places a child in its first frame. The parent's onLoad must run before the child's
    // (so an init the parent sets up is in place when the child initializes), and the child must
    // already be defined as a member of the parent when the parent's onLoad runs.
    const LOAD: u32 = 1 << 7;
    let mut child = place(1, 3, "child", 0.0, 0.0);
    child.clip_actions = vec![ClipAction {
        event_flags: LOAD,
        key_code: 0,
        actions: block(|out| copy_root_variable(out, "child_saw_parent_seq", "seq")),
    }];
    let mut parent = place(1, 2, "parent", 0.0, 0.0);
    parent.clip_actions = vec![ClipAction {
        event_flags: LOAD,
        key_code: 0,
        actions: block(|out| {
            set_root_number(out, "seq", 1);
            copy_variable(out, "parent_saw_child", "child");
        }),
    }];
    let m = movie(
        vec![frame(vec![Control::PlaceObject(parent)])],
        vec![
            (2, sprite(vec![frame(vec![Control::PlaceObject(child)])])),
            (3, sprite(vec![frame(vec![])])),
        ],
        &[],
    );
    let mut player = Player::new(m, Box::new(NoExternal));

    assert_eq!(number(&mut player, "child_saw_parent_seq"), 1.0);
    assert!(matches!(
        player.vm().get_variable("parent_saw_child").unwrap(),
        Value::Object(_)
    ));
    assert!(player.errors().is_empty(), "{:?}", player.errors());
}

// ---------------------------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------------------------

#[test]
fn get_bounds_and_local_to_global() {
    // A 200x50 pixel text field inside a sprite that sits at (10, 20) pixels
    let m = movie(
        vec![frame(vec![Control::PlaceObject(place(
            1, 2, "box", 200.0, 400.0,
        ))])],
        vec![
            (
                1,
                edit_text(
                    Rect {
                        x: 0,
                        y: 0,
                        width: 4000,
                        height: 1000,
                    },
                    None,
                ),
            ),
            (
                2,
                sprite(vec![frame(vec![Control::PlaceObject(place(
                    1, 1, "tf", 0.0, 0.0,
                ))])]),
            ),
        ],
        &[],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    let boxed = player
        .vm()
        .get_variable("box")
        .unwrap()
        .as_object()
        .unwrap();

    let bounds = player
        .vm()
        .call_method(boxed, "getBounds", &[])
        .unwrap()
        .as_object()
        .unwrap();
    let field = |player: &mut Player, o: ObjectId, name: &str| match player
        .vm()
        .get_member(o, name)
        .unwrap()
    {
        Value::Number(n) => n,
        other => panic!("{name}: {other:?}"),
    };
    assert_eq!(field(&mut player, bounds, "xMin"), 10.0);
    assert_eq!(field(&mut player, bounds, "yMin"), 20.0);
    assert_eq!(field(&mut player, bounds, "xMax"), 210.0);
    assert_eq!(field(&mut player, bounds, "yMax"), 70.0);
    assert_eq!(field(&mut player, bounds, "width"), 200.0);

    // Bounds in the sprite's own space
    let own = player
        .vm()
        .call_method(boxed, "getBounds", &[Value::Object(boxed)])
        .unwrap()
        .as_object()
        .unwrap();
    assert_eq!(field(&mut player, own, "xMin"), 0.0);
    assert_eq!(field(&mut player, own, "xMax"), 200.0);
    assert_eq!(field(&mut player, own, "yMax"), 50.0);

    // localToGlobal and globalToLocal change the point in place
    let point = player.vm().new_object();
    player
        .vm()
        .set_member(point, "x", Value::Number(0.0))
        .unwrap();
    player
        .vm()
        .set_member(point, "y", Value::Number(0.0))
        .unwrap();
    player
        .vm()
        .call_method(boxed, "localToGlobal", &[Value::Object(point)])
        .unwrap();
    assert_eq!(field(&mut player, point, "x"), 10.0);
    assert_eq!(field(&mut player, point, "y"), 20.0);

    player
        .vm()
        .call_method(boxed, "globalToLocal", &[Value::Object(point)])
        .unwrap();
    assert_eq!(field(&mut player, point, "x"), 0.0);
    assert_eq!(field(&mut player, point, "y"), 0.0);
}

// ---------------------------------------------------------------------------------------------
// attachMovie
// ---------------------------------------------------------------------------------------------

#[test]
fn attach_movie_finds_an_imported_symbol_by_its_linkage_name() {
    // A symbol imported by ImportAssets2 is attachable by its name, as the movies of the install
    // do (AbilityIcon_OnAction comes from abilities.gfx into chargen.gfx)
    let mut m = movie(
        vec![frame(vec![])],
        vec![(2, sprite(vec![frame(vec![])]))],
        &[],
    );
    m.imports.insert("Lib".to_string(), 2);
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
    assert!(
        attached.as_object().is_some(),
        "an imported symbol attaches"
    );
}

#[test]
fn attach_movie_copies_the_init_object() {
    let m = movie(
        vec![frame(vec![])],
        vec![(2, sprite(vec![frame(vec![])]))],
        &[("Lib", 2)],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    let root = player.vm().clip_object(ClipId::ROOT);
    let init = player.vm().new_object();
    player
        .vm()
        .set_member(init, "label", Value::from("x"))
        .unwrap();

    let attached = player
        .vm()
        .call_method(
            root,
            "attachMovie",
            &[
                Value::from("Lib"),
                Value::from("c"),
                Value::Number(1.0),
                Value::Object(init),
            ],
        )
        .unwrap();
    assert!(
        attached.as_object().is_some(),
        "attachMovie returns the clip"
    );
    assert_eq!(string(&mut player, "c.label"), "x");
}

// ---------------------------------------------------------------------------------------------
// Depths: a timeline's children are below the ones scripts make
// ---------------------------------------------------------------------------------------------

/// The minimap's `MovieUtils.RemoveAllChildren` removes the children of a clip whose `getDepth()`
/// is not negative, which are the ones scripts made. With the SWF depth reported as it is, the
/// timeline-placed `MapImage_mc` counted as script-made and was removed with the icons.
#[test]
fn timeline_children_have_negative_depths_and_script_children_do_not() {
    let m = movie(
        vec![frame(vec![Control::PlaceObject(place(
            1, 2, "keep", 0.0, 0.0,
        ))])],
        vec![(2, sprite(vec![frame(vec![])]))],
        &[("Lib", 2)],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    let root = player.vm().clip_object(ClipId::ROOT);
    let number = |v: Value| match v {
        Value::Number(n) => n,
        other => panic!("{other:?}"),
    };
    let attach = |player: &mut Player, name: &str, depth: f64| {
        player
            .vm()
            .call_method(
                root,
                "attachMovie",
                &[Value::from("Lib"), Value::from(name), Value::Number(depth)],
            )
            .unwrap()
            .as_object()
            .expect("attached")
    };
    let dynamic = attach(&mut player, "dyn", 0.0);
    // The same number as the timeline child's SWF depth: they must not collide
    let dynamic_at_one = attach(&mut player, "dyn1", 1.0);

    let keep = player.find_by_name("keep");
    assert_eq!(
        keep.len(),
        1,
        "the timeline child survives an attachMovie at its depth"
    );
    let keep_object = player.vm().clip_object(keep[0]);
    assert_eq!(
        number(
            player
                .vm()
                .call_method(keep_object, "getDepth", &[])
                .unwrap()
        ),
        -16383.0
    );
    assert_eq!(
        number(player.vm().call_method(dynamic, "getDepth", &[]).unwrap()),
        0.0
    );
    assert_eq!(
        number(
            player
                .vm()
                .call_method(dynamic_at_one, "getDepth", &[])
                .unwrap()
        ),
        1.0
    );
    // The next free depth is above the script-made ones, not -16382
    assert_eq!(
        number(
            player
                .vm()
                .call_method(root, "getNextHighestDepth", &[])
                .unwrap()
        ),
        2.0
    );

    // The RemoveAllChildren rule: remove what has a depth of 0 or more
    for child in [dynamic, dynamic_at_one] {
        player
            .vm()
            .call_method(child, "removeMovieClip", &[])
            .unwrap();
    }
    assert_eq!(player.find_by_name("keep").len(), 1);
    assert!(player.find_by_name("dyn").is_empty());
    assert!(player.find_by_name("dyn1").is_empty());
}

/// `MovieUtils.RemoveAllChildren` removes a child and sets `parent[child._name] = null`, and
/// `Element.AddChild` refuses a name when `parent[name]` is truthy.
#[test]
fn a_removed_child_is_no_longer_a_member_of_its_parent() {
    let m = movie(
        vec![frame(vec![])],
        vec![(2, sprite(vec![frame(vec![])]))],
        &[("Lib", 2)],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    let root = player.vm().clip_object(ClipId::ROOT);
    let child = player
        .vm()
        .call_method(
            root,
            "attachMovie",
            &[Value::from("Lib"), Value::from("icon"), Value::Number(0.0)],
        )
        .unwrap()
        .as_object()
        .expect("attached");
    assert!(player
        .vm()
        .get_member(root, "icon")
        .unwrap()
        .as_object()
        .is_some());
    player
        .vm()
        .call_method(child, "removeMovieClip", &[])
        .unwrap();
    let after = player.vm().get_member(root, "icon").unwrap();
    assert!(
        !matches!(after, Value::Object(_)),
        "the removed child is still a member: {after:?}"
    );
    // The name is free to attach again
    let again = player
        .vm()
        .call_method(
            root,
            "attachMovie",
            &[Value::from("Lib"), Value::from("icon"), Value::Number(0.0)],
        )
        .unwrap();
    assert!(again.as_object().is_some());
}

// ---------------------------------------------------------------------------------------------
// fscommand return values
// ---------------------------------------------------------------------------------------------

struct Answer;

impl ExternalHandler for Answer {
    fn fscommand(&mut self, command: &str, _argument: &str) -> HostValue {
        if command == "GetTlkString" {
            HostValue::String("from the talk table".into())
        } else {
            HostValue::Undefined
        }
    }
}

#[test]
fn fscommand_return_value_is_fsc_retval() {
    let mut player = Player::new(movie(vec![frame(vec![])], vec![], &[]), Box::new(Answer));
    player
        .vm()
        .call_global(
            "fscommand",
            &[Value::from("GetTlkString"), Value::from("12 default")],
        )
        .unwrap();
    assert_eq!(string(&mut player, "fsc_retval"), "from the talk table");
}

// ---------------------------------------------------------------------------------------------
// Tessellation cache and draw item scale
// ---------------------------------------------------------------------------------------------

#[test]
fn tessellation_cache_shares_meshes_within_a_tolerance_bucket() {
    let shape = Shape {
        bounds: Rect::default(),
        uses_fill_winding_rule: false,
        fill_styles: Vec::new(),
        line_styles: Vec::new(),
        shape_records: Vec::new(),
    };
    let m = movie(
        vec![frame(vec![])],
        vec![
            (5, Character::Shape(shape)),
            (3, Character::Font(font("F"))),
        ],
        &[],
    );
    let mut cache = TessCache::default();

    let a = cache.shape(&m, 5, 1.0).unwrap();
    let near = cache.shape(&m, 5, 1.01).unwrap();
    assert!(Rc::ptr_eq(&a, &near), "nearby tolerances share one mesh");
    let coarse = cache.shape(&m, 5, 4.0).unwrap();
    assert!(
        !Rc::ptr_eq(&a, &coarse),
        "a different tolerance is a different mesh"
    );
    assert_eq!(cache.len(), 2);

    assert!(cache.shape(&m, 3, 1.0).is_none(), "a font is not a shape");
    assert!(cache.shape(&m, 99, 1.0).is_none());
    assert!(
        cache.glyph(&m, 3, 65, 1.0).is_none(),
        "the font has no glyph for it"
    );
}

#[test]
fn pixels_per_unit_scales_shapes_and_glyphs() {
    let transform = Affine {
        a: 0.05,
        b: 0.0,
        c: 0.0,
        d: 0.05,
        tx: 0.0,
        ty: 0.0,
    };
    let shape = DrawItem {
        clip: ClipId::ROOT,
        transform,
        color: ColorTransform::default(),
        blend: 0,
        depth: 0,
        masks: Vec::new(),
        grid: None,
        content: Content::Shape(5),
    };
    assert!((shape.pixels_per_unit() - 0.05).abs() < 1e-6);

    // Text: 12 pixels high, so one glyph unit (of 20480 per em) is 12 / 20480 pixels
    let text = DrawItem {
        content: Content::Text(TextContent {
            text: "A".into(),
            font: Some(3),
            font_name: Some("F".into()),
            size: 12.0,
            color: [0, 0, 0, 255],
            shadow_offsets: Rc::from([]),
            shadow_color: [0, 0, 0, 255],
            colours: Vec::new(),
            images: Vec::new(),
            width: 0.0,
            height: 0.0,
            align: 0,
            word_wrap: false,
            scroll: 1,
        }),
        ..shape
    };
    let expected = 12.0 / 20480.0;
    assert!(
        (text.pixels_per_unit() - expected).abs() < 1e-9,
        "{}",
        text.pixels_per_unit()
    );
}

// ---------------------------------------------------------------------------------------------
// Masks
// ---------------------------------------------------------------------------------------------

const CALL_METHOD: u8 = 0x52;
const POP: u8 = 0x17;

/// Bytecode for `object.setMask(mask)`, where both are variable names.
fn set_mask(out: &mut Vec<u8>, object: &str, mask: &str) {
    push_str(out, mask);
    out.push(GET_VARIABLE);
    push_int(out, 1);
    push_str(out, object);
    out.push(GET_VARIABLE);
    push_str(out, "setMask");
    out.push(CALL_METHOD);
    out.push(POP);
}

/// A root with the controls given. Character 2 is a sprite holding one shape, and 5 is the shape.
fn mask_test_movie(controls: Vec<Control>) -> Movie {
    let shape = Shape {
        bounds: Rect::default(),
        uses_fill_winding_rule: false,
        fill_styles: Vec::new(),
        line_styles: Vec::new(),
        shape_records: Vec::new(),
    };
    movie(
        vec![frame(controls)],
        vec![
            (5, Character::Shape(shape)),
            (
                2,
                sprite(vec![frame(vec![Control::PlaceObject(place(
                    1, 5, "s", 0.0, 0.0,
                ))])]),
            ),
        ],
        &[],
    )
}

#[test]
fn set_mask_clips_the_clip_and_leaves_the_mask_out_of_the_content() {
    let mut actions = Vec::new();
    set_mask(&mut actions, "target", "mask");
    let controls = vec![
        Control::PlaceObject(place(1, 2, "target", 100.0, 0.0)),
        Control::PlaceObject(place(2, 2, "mask", 500.0, 0.0)),
        do_action(block(|out| out.extend_from_slice(&actions))),
    ];
    let player = Player::new(mask_test_movie(controls), Box::new(NoExternal));

    let items = player.draw_list();
    assert_eq!(items.len(), 1, "the mask's shape is not drawn as content");
    // Placements are in twips, and the item transforms are in pixels (20 twips to a pixel)
    assert_eq!(
        items[0].transform.tx,
        100.0 / 20.0,
        "the masked clip's own shape"
    );
    let [mask] = items[0].masks.as_slice() else {
        panic!("the clip has one mask");
    };
    assert_eq!(mask.len(), 1);
    assert_eq!(
        mask[0].transform.tx,
        500.0 / 20.0,
        "the mask's shape, at the mask's place"
    );
}

#[test]
fn static_mask_clips_the_siblings_up_to_its_clip_depth() {
    // The mask at depth 1 clips depths 2 and 3. Depth 4 is above its clip depth, so it is not clipped.
    let mask = PlaceObject {
        clip_depth: Some(3),
        ..place(1, 2, "mask", 0.0, 0.0)
    };
    let controls = vec![
        Control::PlaceObject(mask),
        Control::PlaceObject(place(2, 5, "inside", 100.0, 0.0)),
        Control::PlaceObject(place(3, 5, "inside2", 200.0, 0.0)),
        Control::PlaceObject(place(4, 5, "above", 300.0, 0.0)),
    ];
    let player = Player::new(mask_test_movie(controls), Box::new(NoExternal));

    let masked: Vec<(i32, bool)> = player
        .draw_list()
        .iter()
        .map(|item| (item.depth, !item.masks.is_empty()))
        .collect();
    // The depths scripts see: the SWF depth minus 16384
    assert_eq!(
        masked,
        vec![(2 - 16384, true), (3 - 16384, true), (4 - 16384, false)]
    );
}

#[test]
fn an_inner_timeline_mask_keeps_the_scroll_viewport_mask() {
    let outer = PlaceObject {
        clip_depth: Some(2),
        ..place(1, 2, "viewport", 100.0, 0.0)
    };
    let inner = PlaceObject {
        clip_depth: Some(2),
        ..place(1, 2, "gradient_mask", 300.0, 0.0)
    };
    let mut movie = mask_test_movie(vec![
        Control::PlaceObject(outer),
        Control::PlaceObject(place(2, 3, "scrolling_list", 0.0, 0.0)),
        Control::PlaceObject(place(3, 5, "button", 0.0, 0.0)),
    ]);
    movie.characters.insert(
        3,
        sprite(vec![frame(vec![
            Control::PlaceObject(inner),
            Control::PlaceObject(place(2, 5, "gradient", 0.0, 0.0)),
            Control::PlaceObject(place(3, 5, "label", 0.0, 0.0)),
        ])]),
    );
    let player = Player::new(movie, Box::new(NoExternal));

    let masks: Vec<Vec<_>> = player
        .draw_list()
        .iter()
        .map(|item| item.masks.iter().map(|mask| mask[0].transform.tx).collect())
        .collect();
    assert_eq!(masks, [vec![5.0, 15.0], vec![5.0], vec![]]);
}

/// Bytecode for `_root.name = new Object()`: the object the frame before holds becomes garbage.
fn new_object_into_root(out: &mut Vec<u8>, name: &str) {
    push_str(out, "_root");
    out.push(GET_VARIABLE);
    push_str(out, name);
    push_int(out, 0);
    push_str(out, "Object");
    out.push(0x40); // NewObject
    out.push(SET_MEMBER);
}

/// A movie that makes an object every frame must not keep them all: the movies run their
/// garbage collection between host updates, so the heap stays about as big as it was at the start
/// (before, one object was added per frame for ever).
#[test]
fn a_movie_that_makes_an_object_each_frame_keeps_the_heap_bounded() {
    // Long enough for several sweeps: a sweep runs once 512 objects are allocated (see
    // `Vm::collect_garbage`), so the heap grows by at most that many between two sweeps.
    const FRAMES: usize = 1200;
    let timeline: Vec<Frame> = (0..FRAMES)
        .map(|_| frame(vec![do_action(block(|out| new_object_into_root(out, "o")))]))
        .collect();
    let mut player = Player::new(movie(timeline, vec![], &[]), Box::new(NoExternal));
    let mut counts = Vec::new();
    for _ in 0..FRAMES {
        player.update(34);
        counts.push(player.vm().object_count());
    }
    let settled = counts[10];
    let most = *counts.iter().max().unwrap();
    assert!(
        most <= settled + 520,
        "the heap grew from {settled} to {most} objects over {FRAMES} frames"
    );
}

/// A text field that wraps words and sizes itself to its text (`wordWrap = true; autoSize = "left"`, which the movies'
/// `SetAutoSize` does) keeps its width and grows down to its lines: the tooltips lay their frame out by `_height`
/// (pass 224: `wordWrap` was not a property of the field, and the quickbar's tooltip stayed one line of 17 pixels).
#[test]
fn a_wrapping_auto_sized_field_grows_to_its_lines() {
    let glyph = |code: u16| flash::gfx::Glyph {
        code,
        advance: Some(10240),
        bounds: None,
        shape_records: Vec::new(),
    };
    let mut face = font("Wide");
    face.glyphs = vec![glyph(u16::from(b'a')), glyph(u16::from(b' '))];
    let m = movie(
        vec![frame(vec![Control::PlaceObject(place(
            1, 1, "t", 0.0, 0.0,
        ))])],
        vec![
            (
                1,
                edit_text(
                    Rect {
                        x: 0,
                        y: 0,
                        width: 60 * 20,
                        height: 17 * 20,
                    },
                    Some(3),
                ),
            ),
            (3, Character::Font(face)),
        ],
        &[],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    let t = player.vm().get_variable("t").unwrap().as_object().unwrap();
    // 12 pixel text, a glyph 6 pixels wide: "aaaa " is 30 pixels, so two words fit a 56 pixel line
    player
        .vm()
        .set_member(t, "text", Value::from("aaaa aaaa aaaa aaaa"))
        .unwrap();
    player
        .vm()
        .set_member(t, "wordWrap", Value::Boolean(true))
        .unwrap();
    player
        .vm()
        .set_member(t, "autoSize", Value::from("left"))
        .unwrap();
    assert_eq!(number(&mut player, "t._width"), 60.0, "the width is kept");
    // two lines of 12 * 1.2 pixels, and the 2 pixel gutters
    let height = number(&mut player, "t._height");
    assert!((height - 32.8).abs() < 0.01, "height {height}");
    assert!(matches!(
        player.vm().get_member(t, "wordWrap").unwrap(),
        Value::Boolean(true)
    ));
}

/// An auto-sized field that does not wrap is as wide as its longest paragraph and as high as its paragraphs
/// (pass 650: the fixed tooltip of an effect icon, "<header>" + a body, was one line high and showed only the header).
#[test]
fn a_non_wrapping_auto_sized_field_grows_to_its_paragraphs() {
    let glyph = |code: u16| flash::gfx::Glyph {
        code,
        advance: Some(10240),
        bounds: None,
        shape_records: Vec::new(),
    };
    let mut face = font("Wide");
    face.glyphs = vec![glyph(u16::from(b'a')), glyph(u16::from(b'\n'))];
    let m = movie(
        vec![frame(vec![Control::PlaceObject(place(
            1, 1, "t", 0.0, 0.0,
        ))])],
        vec![
            (
                1,
                edit_text(
                    Rect {
                        x: 0,
                        y: 0,
                        width: 60 * 20,
                        height: 17 * 20,
                    },
                    Some(3),
                ),
            ),
            (3, Character::Font(face)),
        ],
        &[],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    let t = player.vm().get_variable("t").unwrap().as_object().unwrap();
    player
        .vm()
        .set_member(t, "text", Value::from("aa\n\naaaa"))
        .unwrap();
    player
        .vm()
        .set_member(t, "autoSize", Value::from("left"))
        .unwrap();
    // the longest paragraph is four glyphs of 6 pixels, not the nine characters in all
    assert_eq!(number(&mut player, "t._width"), 24.0);
    // three paragraphs of 12 * 1.2 pixels, and the 2 pixel gutters
    let height = number(&mut player, "t._height");
    assert!((height - 47.2).abs() < 0.01, "height {height}");
}

/// Setting a text field's `_width` sizes its box and does not scale its glyphs (pass 224: the tooltips set the field
/// to their width, and the quickbar's came out squeezed to a third).
#[test]
fn a_text_fields_width_sizes_the_box_and_not_the_glyphs() {
    let m = movie(
        vec![frame(vec![Control::PlaceObject(place(
            1, 1, "t", 0.0, 0.0,
        ))])],
        vec![
            (
                1,
                edit_text(
                    Rect {
                        x: 0,
                        y: 0,
                        width: 40 * 20,
                        height: 17 * 20,
                    },
                    Some(3),
                ),
            ),
            (3, Character::Font(font("Plain"))),
        ],
        &[],
    );
    let mut player = Player::new(m, Box::new(NoExternal));
    let t = player.vm().get_variable("t").unwrap().as_object().unwrap();
    player
        .vm()
        .set_member(t, "text", Value::from("hello"))
        .unwrap();
    let before = player.draw_list().remove(0).transform.a;
    player
        .vm()
        .set_member(t, "_width", Value::Number(232.0))
        .unwrap();
    assert_eq!(number(&mut player, "t._width"), 232.0);
    let texts = text_items(&player);
    assert_eq!(texts[0].width, 232.0, "the box is 232 wide");
    let after = player.draw_list().remove(0).transform.a;
    assert!(
        (after - before).abs() < 1e-9,
        "the glyphs keep their scale: {before} then {after}"
    );
}
