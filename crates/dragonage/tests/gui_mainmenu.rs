//! Headless tests of the Dragon Age GUI backend against the real `mainmenu.gfx`.
//!
//! They are ignored by default. Set DAO_PATH to the game directory and run:
//!   cargo test -p dragonage --test gui_mainmenu -- --ignored --nocapture
//!
//! The standalone main menu does not wire its buttons: after the scene starts, no button clip has
//! a press handler, because the GUI classes are never registered without the game's own screen
//! pushes. So these tests check the scene start and the talk table path, not clicks. Clicks are
//! covered by `a_click_on_a_menu_clip_reaches_the_game` in guibackend.rs.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use aurora::dao::index_dao_with_names;
use aurora::filetype;
use aurora::resman::ResMan;
use dragonage::guibackend::{load_talk_table, start_scene, GuiBackend, NoGameCallbacks, SharedGui};
use flash::avm::Value;
use flash::gfx::Movie;
use flash::movie::{Content, Player};

fn game_dir() -> PathBuf {
    PathBuf::from(
        std::env::var_os("DAO_PATH").expect("DAO_PATH must point at a Dragon Age: Origins install"),
    )
}

fn load_movie(rm: &ResMan, name: &str) -> Movie {
    let t = filetype::from_extension("gfx").expect("the gfx file type is known");
    let data = rm.get(name, t).expect("reading the movie");
    Movie::parse_with_resolver(&data, &mut |import: &str| rm.get(import, t).ok())
        .expect("parsing the movie")
}

/// Start the movie as the game does, and run it for a while: the GUI scripts then set up.
fn start(rm: &ResMan, name: &str) -> (Player, Rc<RefCell<GuiBackend>>) {
    let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
    backend.set_talk_table(load_talk_table(rm).expect("the talk table"));
    let gui = Rc::new(RefCell::new(backend));
    let mut player = Player::new(load_movie(rm, name), Box::new(SharedGui(Rc::clone(&gui))));
    start_scene(&mut player);
    for _ in 0..60 {
        player.update(40);
    }
    (player, gui)
}

#[test]
#[ignore = "needs DAO_PATH"]
fn mainmenu_starts_without_script_errors() {
    let (rm, _) = index_dao_with_names(&game_dir()).expect("indexing the install");
    let (mut player, gui) = start(&rm, "mainmenu");

    assert!(
        player.errors().is_empty(),
        "script errors: {:?}",
        player.errors()
    );
    assert!(
        matches!(player.vm().get_variable("GUISystem"), Ok(Value::Object(_))),
        "StartSceneFromGame must define GUISystem through the package scripts"
    );
    let text_fields = player
        .draw_list()
        .iter()
        .filter(|item| matches!(item.content, Content::Text(_)))
        .count();
    assert!(text_fields > 0, "the menu draws text fields");
    assert!(
        gui.borrow().messages().is_empty(),
        "the menu sends nothing before a click"
    );
}

#[test]
#[ignore = "needs DAO_PATH"]
fn talk_table_strings_reach_text_fields() {
    let (rm, _) = index_dao_with_names(&game_dir()).expect("indexing the install");
    let (mut player, gui) = start(&rm, "mainmenu");

    // The first string reference the talk table has a text for
    let id = (0..5_000_000u32)
        .find(|&id| gui.borrow().talk_string(id).is_some())
        .expect("the talk table has entries");
    let expected = gui.borrow().talk_string(id).expect("an entry");

    // The script asks for it with fscommand; the answer comes back in _root.fsc_retval
    player
        .vm()
        .call_global(
            "fscommand",
            &[
                Value::from("GetTlkString"),
                Value::from(format!("{id} fallback")),
            ],
        )
        .expect("fscommand");
    match player.vm().get_variable("fsc_retval").expect("fsc_retval") {
        Value::String(s) => assert_eq!(&*s, expected),
        other => panic!("fsc_retval is not a string: {other:?}"),
    }
    assert_eq!(gui.borrow().lookups().last(), Some(&id));

    // A text field shows it, once a script sets its text
    let field = player
        .draw_list()
        .iter()
        .find(|item| matches!(item.content, Content::Text(_)))
        .map(|item| item.clip)
        .expect("a text field");
    let object = player.vm().clip_object(field);
    player
        .vm()
        .set_member(object, "text", Value::from(expected.as_str()))
        .expect("setting the text");
    let shown = player
        .draw_list()
        .into_iter()
        .find_map(|item| match item.content {
            Content::Text(text) if item.clip == field => Some(text.text),
            _ => None,
        })
        .expect("the field is drawn");
    assert_eq!(shown, expected);
}
