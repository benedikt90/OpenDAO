//! The portrait text: the request `DisplayPortraitMessage(oObject, sMessage, nColour)` decoded into what the party bar
//! (`portraits.gfx`) shows next to a member's portrait.
//!
//! The movie's `SharedLibrary.Portrait.DisplayPortraitMessage` takes one string, `"<id> <colour> <text>"`: it splits
//! it on spaces, takes the first two as the character id (the value of the member's `Party.Members.N.ID` token) and
//! the colour (`ToNumber`), and joins the rest back as the text. It finds the member's portrait with
//! `GetPortraitByCharacterID` and sets the text and colour of its `PortraitTextContainer_mc`, which it then plays.
//! The script's default colour is white (`16777215`, the table's default in `script/tables.rs`).

use nwscript::{ObjectId, Variable};

use super::floaty::COLOUR_WHITE;

/// A message above a party member's portrait.
#[derive(Debug, Clone, PartialEq)]
pub struct PortraitMessage {
    pub object: ObjectId,
    pub text: String,
    pub colour: i32,
}

/// The portrait message of a `DisplayPortraitMessage` request. None when the object or the text is missing
/// (an empty message shows nothing).
pub fn portrait_message(args: &[Variable]) -> Option<PortraitMessage> {
    let Some(Variable::Object(object)) = args.first() else {
        return None;
    };
    let Some(Variable::String(text)) = args.get(1) else {
        return None;
    };
    if text.is_empty() {
        return None;
    }
    let colour = match args.get(2) {
        Some(Variable::Int(colour)) => *colour,
        _ => COLOUR_WHITE,
    };
    Some(PortraitMessage {
        object: *object,
        text: text.clone(),
        colour,
    })
}

/// The string the movie's `DisplayPortraitMessage` takes: the character id, the colour and the text, space separated.
pub fn portrait_argument(message: &PortraitMessage) -> String {
    format!("{} {} {}", message.object.0, message.colour, message.text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Variable {
        Variable::String(text.to_string())
    }

    #[test]
    fn portrait_message_reads_the_script_arguments() {
        let args = vec![
            Variable::Object(ObjectId(42)),
            s("Level up!"),
            Variable::Int(0xFF_0000),
        ];
        let message = portrait_message(&args).unwrap();
        assert_eq!(message.object, ObjectId(42));
        assert_eq!(message.text, "Level up!");
        assert_eq!(message.colour, 0xFF_0000);
    }

    #[test]
    fn portrait_message_needs_an_object_and_text() {
        assert!(portrait_message(&[s("no object")]).is_none());
        assert!(portrait_message(&[Variable::Object(ObjectId(1)), s("")]).is_none());
        assert!(portrait_message(&[Variable::Object(ObjectId(1))]).is_none());
    }

    #[test]
    fn a_missing_colour_is_white() {
        let message = portrait_message(&[Variable::Object(ObjectId(7)), s("Approval")]).unwrap();
        assert_eq!(message.colour, COLOUR_WHITE);
    }

    /// The movie splits the argument on spaces: the first token is the id, the second the colour, and the rest
    /// (joined back with spaces) the text, so a text with spaces comes through whole.
    #[test]
    fn the_movie_argument_keeps_the_text_whole() {
        let message = PortraitMessage {
            object: ObjectId(7),
            text: "Lost  two points of approval".to_string(),
            colour: 0x00_FF00,
        };
        let argument = portrait_argument(&message);
        assert_eq!(argument, "7 65280 Lost  two points of approval");
        let mut parts = argument.splitn(3, ' ');
        assert_eq!(parts.next(), Some("7"));
        assert_eq!(parts.next(), Some("65280"));
        assert_eq!(parts.next(), Some("Lost  two points of approval"));
    }
}
