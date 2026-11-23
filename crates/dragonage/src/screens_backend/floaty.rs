//! The floaty text: the requests `DisplayFloatyMessage` and `DisplayStatusMessage` decoded into what the
//! floaty layer (`floatylayer.gfx`) shows.
//!
//! The script signatures are `DisplayFloatyMessage(oObject, sMessage, nStyle, nColour, fDuration)` and
//! `DisplayStatusMessage(sMessage, nColour)` (`script/tables.rs`). The style is the movie's own
//! `FloatyMessage.MESSAGE_STYLE_*`: 0 default, 1 hit, 2 critical hit, 3 ambient dialogue, 4 description
//! (verified in the movie's constant pool). The colour is 0xRRGGBB. The duration is in seconds, and the
//! movie's own default is used when it is 0 (the movie's `DisplayMessage` takes it as given: unverified).

use nwscript::{ObjectId, Variable};

/// White, the colour a status message has when the script gives none (`DisplayStatusMessage`'s default).
pub const COLOUR_WHITE: i32 = 0xFF_FFFF;

/// A floaty message above an object.
#[derive(Debug, Clone, PartialEq)]
pub struct FloatyMessage {
    pub object: ObjectId,
    pub text: String,
    pub style: i32,
    pub colour: i32,
    pub duration: f32,
}

/// The squared XY distance (metres) inside which a floaty is shown: 50 m, the constant the engine tests (`0xb22b0c`,
/// 2500.0) in `0x7c4ae0`.
pub const FLOATY_RANGE_SQUARED: f32 = 2500.0;

/// Whether a floaty above an object at `object` (its X and Y) is shown for a camera at `camera` (its X and Y): the
/// engine's test in `0x7c4ae0`, the squared XY distance below [`FLOATY_RANGE_SQUARED`]. A floaty out of range is
/// dropped at the request, not queued (the engine does not keep it for when the object comes into range).
pub fn in_floaty_range(object: [f32; 2], camera: [f32; 2]) -> bool {
    let (dx, dy) = (object[0] - camera[0], object[1] - camera[1]);
    dx * dx + dy * dy < FLOATY_RANGE_SQUARED
}

/// `FloatyMessage.MESSAGE_STYLE_HIT` and `_CRITICAL_HIT`: the styles the damage numbers use.
const STYLE_HIT: i32 = 1;
const STYLE_CRITICAL_HIT: i32 = 2;

/// Whether the damage-number options let a floaty through: a hit or critical hit style is a damage number, shown over
/// a party member only with `ShowPartyDamageNumbers` and over anything else with `ShowHostileDamageNumbers` (the other
/// styles are not damage numbers and always pass). GUESSED: the exe registers the two options (`0x5e7dd0`, names at
/// `0xb01404` and `0xb013e8`) and gates `DisplayFloatyMessage` on two flags (`0x7c4ae0`: object `+0x1ac`, sub-object
/// `+0xcfc`); that those flags are where the options land, and that the style picks them, is the port's reading.
pub fn damage_number_shown(style: i32, over_party: bool, party_on: bool, hostile_on: bool) -> bool {
    if style != STYLE_HIT && style != STYLE_CRITICAL_HIT {
        return true;
    }
    if over_party {
        party_on
    } else {
        hostile_on
    }
}

/// A status message: the line the status roller shows (no object).
#[derive(Debug, Clone, PartialEq)]
pub struct StatusMessage {
    pub text: String,
    pub colour: i32,
}

fn int(arg: Option<&Variable>) -> Option<i32> {
    match arg {
        Some(Variable::Int(i)) => Some(*i),
        _ => None,
    }
}

/// The floaty message of a `DisplayFloatyMessage` request. None when the object or the text is missing
/// (an empty message shows nothing).
pub fn floaty_message(args: &[Variable]) -> Option<FloatyMessage> {
    let Some(Variable::Object(object)) = args.first() else {
        return None;
    };
    let Some(Variable::String(text)) = args.get(1) else {
        return None;
    };
    if text.is_empty() {
        return None;
    }
    let duration = match args.get(4) {
        Some(Variable::Float(f)) => *f,
        Some(Variable::Int(i)) => *i as f32,
        _ => 0.0,
    };
    Some(FloatyMessage {
        object: *object,
        text: text.clone(),
        style: int(args.get(2)).unwrap_or(0),
        colour: int(args.get(3)).unwrap_or(COLOUR_WHITE),
        duration,
    })
}

/// The status message of a `DisplayStatusMessage` request. None when the text is empty.
pub fn status_message(args: &[Variable]) -> Option<StatusMessage> {
    let Some(Variable::String(text)) = args.first() else {
        return None;
    };
    if text.is_empty() {
        return None;
    }
    Some(StatusMessage {
        text: text.clone(),
        colour: int(args.get(1)).unwrap_or(COLOUR_WHITE),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Variable {
        Variable::String(text.to_string())
    }

    /// Pass 796: the two damage-number options gate the hit styles by who the number is over; other styles pass.
    #[test]
    fn the_damage_number_options_gate_hit_floaties() {
        // (style, over party): a hit over a party member needs the party option, over anyone else the hostile one
        assert!(damage_number_shown(1, true, true, false));
        assert!(!damage_number_shown(1, true, false, true));
        assert!(damage_number_shown(2, false, false, true));
        assert!(!damage_number_shown(2, false, true, false));
        // a script's plain message (style 0) or ambient talk (3) is no damage number
        assert!(damage_number_shown(0, true, false, false));
        assert!(damage_number_shown(3, false, false, false));
    }

    #[test]
    fn floaty_message_reads_the_script_arguments() {
        let args = vec![
            Variable::Object(ObjectId(42)),
            s("Miss!"),
            Variable::Int(1),
            Variable::Int(0xFF_0000),
            Variable::Float(2.5),
        ];
        let message = floaty_message(&args).unwrap();
        assert_eq!(message.object, ObjectId(42));
        assert_eq!(message.text, "Miss!");
        assert_eq!(message.style, 1);
        assert_eq!(message.colour, 0xFF_0000);
        assert_eq!(message.duration, 2.5);
    }

    #[test]
    fn floaty_message_needs_an_object_and_text() {
        assert!(floaty_message(&[s("no object")]).is_none());
        assert!(floaty_message(&[Variable::Object(ObjectId(1)), s("")]).is_none());
        assert!(floaty_message(&[Variable::Object(ObjectId(1))]).is_none());
    }

    #[test]
    fn missing_style_and_colour_take_the_defaults() {
        let message = floaty_message(&[Variable::Object(ObjectId(7)), s("14")]).unwrap();
        assert_eq!(message.style, 0);
        assert_eq!(message.colour, COLOUR_WHITE);
        assert_eq!(message.duration, 0.0);
    }

    /// The engine shows a floaty only when its object is within 50 m of the camera, on the ground (`0x7c4ae0`).
    #[test]
    fn a_floaty_needs_its_object_within_fifty_metres_of_the_camera() {
        let camera = [0.0, 0.0];
        assert!(in_floaty_range([0.0, 0.0], camera));
        assert!(in_floaty_range([49.9, 0.0], camera));
        assert!(
            in_floaty_range([30.0, 40.0 - 0.01], camera),
            "50 m is just inside"
        );
        assert!(!in_floaty_range([50.0, 0.0], camera), "50 m exactly is out");
        assert!(
            !in_floaty_range([30.0, 40.0], camera),
            "50 m in the XY plane is out"
        );
        assert!(!in_floaty_range([60.0, 0.0], camera));
    }

    #[test]
    fn status_message_has_a_white_default() {
        let message = status_message(&[s("You gained 10 experience")]).unwrap();
        assert_eq!(message.colour, COLOUR_WHITE);
        assert!(status_message(&[s("")]).is_none());
        assert!(status_message(&[]).is_none());
    }
}
