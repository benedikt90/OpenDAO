//! The script's dialog box (`ShowPopup`): the popup layer (`popuplayer.gfx`) shows the talk-table text the
//! script named, with one OK button. The button's answer is taken by the play view (`GameScreens::take_popup_answer`).
//! The data is `dragonage::screens_backend::popup`.

use anyhow::{bail, Result};
use dragonage::screens_backend::popup;

use super::game::GameScreens;

/// Show the dialog box for the talk-table text `text` (the text the script's `ShowPopup` named) with the buttons of
/// its `kind` (`popup::button_strrefs`: Yes and No for an area transition, Confirm, OK). Fails when the text is empty
/// (the string is not in the talk table): the box is not shown then, and the caller logs why.
pub fn open(
    game: &mut GameScreens,
    text: &str,
    kind: i32,
    owner: Option<nwscript::ObjectId>,
) -> Result<()> {
    if text.is_empty() {
        bail!("the dialog box has no text");
    }
    let labels: Vec<String> = popup::button_strrefs(kind)
        .iter()
        .filter_map(|id| game.talk_text(*id))
        .collect();
    game.show_dialog_box(popup::values(text, &labels, kind, owner));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// A script's dialog box shows the talk-table text it names, over the world, with one OK button.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_script_popup_shows_its_text() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut game = GameScreens::new(Arc::new(rm), &names).unwrap();
        let text = game
            .talk_text(321167)
            .expect("string 321167 is in the talk table");
        assert!(open(&mut game, "", 3, None).is_err());
        open(&mut game, &text, 3, None).unwrap();
        assert!(game.modal() && game.has_screen("popuplayer"));
        for _ in 0..10 {
            game.update(17, (1024, 768));
        }
        let shown = game.top_texts().join("\n");
        assert!(
            shown.contains("Gather your party"),
            "the box shows its text: {shown:?}"
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dog_name_movie_submits_its_editable_field_on_enter() {
        let dir = std::env::var_os("DAO_PATH").expect("Origins install");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut game = GameScreens::new(Arc::new(rm), &names).unwrap();
        open(
            &mut game,
            "Please enter a name for the dog:",
            2,
            Some(nwscript::ObjectId(93)),
        )
        .unwrap();
        for _ in 0..10 {
            game.update(17, (1024, 768));
        }
        assert!(game.type_text("Zed"));
        assert!(
            !game.answer_dialog(0),
            "Enter must reach the editable movie"
        );
        game.key(winit::keyboard::KeyCode::Enter, true);
        game.key(winit::keyboard::KeyCode::Enter, false);
        for _ in 0..10 {
            game.update(17, (1024, 768));
        }
        let answer = game.take_popup_answer().expect("the movie sent its result");
        assert_eq!(
            (answer.kind, answer.button, answer.owner),
            (2, 1, nwscript::ObjectId(93))
        );
        assert_eq!(answer.text, "Zed");
    }
}
