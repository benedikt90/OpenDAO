//! Script dialog boxes use the installed popups table for labels and an editable
//! field for the mabari’s name. ShowPopup (0x663810) registers a result callback
//! on each button. ScriptDialogResult (0x7098c0) delivers the answer to the module.

use flash::avm::HostValue;
use nwscript::{ObjectId, Variable};

use crate::events::{Event, EventType};

/// `GUIPopupLayer.DialogBoxText`: the text of the box.
pub const TEXT: &str = "GUIPopupLayer.DialogBoxText";
/// `GUIPopupLayer.NumButtons`: how many buttons the box shows.
pub const NUM_BUTTONS: &str = "GUIPopupLayer.NumButtons";

/// The label of the one button a kind with no `popups.gda` row shows.
pub const OK: &str = "OK";

/// The arguments of one `ShowPopup` call.
#[derive(Debug, Clone, PartialEq)]
pub struct Popup {
    /// The string reference of the talk table that is the box's text.
    pub text: i32,
    /// The second argument: the row in popups.gda.
    pub kind: i32,
    /// The third argument: the owner, `ObjectId::INVALID` for none.
    pub owner: ObjectId,
    /// The fourth and fifth arguments, which the handler reads when they are given.
    pub flags: (i32, i32),
}

/// The arguments of a `ShowPopup` call, or None when the text is not an integer string reference.
pub fn from_args(args: &[Variable]) -> Option<Popup> {
    let int = |n: usize| match args.get(n) {
        Some(Variable::Int(v)) => Some(*v),
        _ => None,
    };
    let text = int(0)?;
    let kind = int(1).unwrap_or(1);
    let owner = match args.get(2) {
        Some(Variable::Object(id)) => *id,
        _ => ObjectId::INVALID,
    };
    let flags = (int(3).unwrap_or(0), int(4).unwrap_or(0));
    Some(Popup {
        text,
        kind,
        owner,
        flags,
    })
}

/// `GUIPopupLayer.InputBox`: whether the box has a text field. Unset, the layer shows an empty one.
pub const INPUT_BOX: &str = "GUIPopupLayer.InputBox";
pub const INPUT_TEXT: &str = "GUIPopupLayer.InputText";

#[derive(Debug, PartialEq)]
pub struct Answer {
    pub owner: ObjectId,
    pub kind: i32,
    pub button: i32,
    pub text: String,
}

pub const SCRIPT_RESULT: &str = "GUIPopupLayer.ScriptDialogResult";
pub const DISMISS: &str = "GUIPopupLayer.Dismiss";

impl Answer {
    /// The signed decimal arguments installed by ShowPopup, including -1 for no owner.
    pub fn parse(kind: &str, button: &str, owner: &str) -> Option<Self> {
        Some(Self {
            owner: ObjectId(owner.parse::<i32>().ok()? as u32),
            kind: kind.parse().ok()?,
            button: button.parse().ok()?,
            text: String::new(),
        })
    }
}
/// `GUIPopupLayer.Checkbox`: whether the box has a checkbox. Unset, the layer treats it as shown.
pub const CHECKBOX: &str = "GUIPopupLayer.Checkbox";

/// `GUIPopupLayer.PickerList`: the `;`-separated entries of the box's drop-down. `ShowDialogBox` shows the
/// picker when this string's length is not 0 (`m_bShowPicker`, popuplayer.gfx 0x7169 in the dump); unset, its
/// `length` is undefined, `undefined == 0` is false, and the picker showed as an empty white field (pass 653).
pub const PICKER_LIST: &str = "GUIPopupLayer.PickerList";

/// The button labels of a popup kind, as talk-table string references: `popups.gda` (`Button1` to `Button4`, 0 for
/// no button; the install's six rows). Kind 1 (Area Transition) is Yes (321168) and No (321169), kind 2 (Dog Name
/// Input) Confirm (374937), kinds 3 (Blocking Placeable), 4 (Welcome to PRC) and 5 (Pre-chargen) OK (325483). A kind
/// the table lacks (0, Invalid, or an unknown one) shows one OK. This answers the old open item "which buttons a
/// kind shows": the table, not the handler (`0x663810` does not interpret the kind), names them.
pub fn button_strrefs(kind: i32) -> &'static [u32] {
    match kind {
        1 => &[321168, 321169],
        2 => &[374937],
        _ => &[325483],
    }
}

/// The title and text string references of a training step (`trainingsteps.gda`, the 11 rows of the install: `Title`
/// and `StrRef`): the Ostagar tutorials `BeginTrainingStep` starts. None for a step the table lacks.
pub fn training_step(step: i32) -> Option<(u32, u32)> {
    Some(match step {
        1 => (398579, 398580),
        2 => (398581, 398582),
        3 => (398583, 398584),
        4 => (398583, 398592),
        5 => (398585, 398586),
        6 => (398587, 398588),
        7 => (398587, 398941),
        8 => (398589, 398590),
        9 => (398581, 398940),
        10 => (398587, 398595),
        11 => (398583, 398942),
        _ => return None,
    })
}

/// Whether the kind's box has a text field: kind 2, the dog's name (`popups.gda` row 2, "Dog Name Input"). The movie returns its text to the module’s POPUP_RESULT handler.
pub fn has_input(kind: i32) -> bool {
    kind == 2
}

/// The `GUIPopupLayer.*` attributes of a box that shows `text` with a button per entry of `labels` (the kind's
/// [`button_strrefs`] as text; an empty list shows one OK): `NumButtons`, `Label0` to `Label3` and `Callback0` to
/// `Callback3` (the module callback for each button). `input` shows the text
/// field; there is no checkbox or picker.
pub fn values(
    text: &str,
    labels: &[String],
    kind: i32,
    owner: Option<ObjectId>,
) -> Vec<(String, HostValue)> {
    let labels: Vec<String> = if labels.is_empty() {
        vec![OK.to_string()]
    } else {
        labels.iter().take(4).cloned().collect()
    };
    let mut values = vec![
        (TEXT.to_string(), HostValue::String(text.into())),
        (
            NUM_BUTTONS.to_string(),
            HostValue::Number(labels.len() as f64),
        ),
    ];
    for (n, label) in labels.iter().enumerate() {
        values.push((
            format!("GUIPopupLayer.Label{n}"),
            HostValue::String(label.as_str().into()),
        ));
        values.push((
            format!("GUIPopupLayer.Callback{n}"),
            HostValue::String(
                owner
                    .map_or_else(
                        || DISMISS.to_string(),
                        |owner| format!("{SCRIPT_RESULT} {kind} {} {}", n + 1, owner.0 as i32),
                    )
                    .into(),
            ),
        ));
    }
    values.push((INPUT_TEXT.to_string(), HostValue::String("".into())));
    values.push((INPUT_BOX.to_string(), HostValue::Boolean(has_input(kind))));
    values.push((CHECKBOX.to_string(), HostValue::Boolean(false)));
    values.push((PICKER_LIST.to_string(), HostValue::String("".into())));
    values
}

/// ScriptDialogResult (0x7098c0) sends event 76 to the module. sp_module
/// names the dog from object and string slot zero. module_core forwards a
/// kind-one confirmation to the object that requested it.
pub fn result_event(module: ObjectId, controlled: ObjectId, answer: Answer) -> Event {
    let mut event = Event::new(EventType::POPUP_RESULT, controlled, module);
    event.set_object(0, answer.owner);
    event.set_int(0, answer.kind);
    event.set_int(1, answer.button);
    event
        .variables
        .set("event:s:0", Variable::String(answer.text));
    event
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_module_receives_the_requester_button_and_text_from_the_controlled_character() {
        let owner = ObjectId(9);
        let int = |e: &Event, n: i32| e.variables.get(&format!("event:i:{n}")).cloned();
        let module = ObjectId(3);
        let controlled = ObjectId(4);
        let mut response = Answer::parse("2", "1", "9").unwrap();
        response.text = "Zed".into();
        let ok = result_event(module, controlled, response);
        assert_eq!(ok.event_type, EventType::POPUP_RESULT);
        assert_eq!((ok.creator, ok.target), (controlled, module));
        assert_eq!(
            ok.variables.get("event:o:0"),
            Some(&Variable::Object(owner))
        );
        assert_eq!(
            ok.variables.get("event:s:0"),
            Some(&Variable::String("Zed".into()))
        );
        assert_eq!(int(&ok, 0), Some(Variable::Int(2)), "integer 0 is the kind");
        assert_eq!(int(&ok, 1), Some(Variable::Int(1)), "integer 1 is 1 for OK");
        let second = result_event(module, controlled, Answer::parse("1", "2", "9").unwrap());
        assert_eq!(int(&second, 1), Some(Variable::Int(2)));
        let cancelled = result_event(module, controlled, Answer::parse("2", "0", "-1").unwrap());
        assert_eq!(int(&cancelled, 0), Some(Variable::Int(2)));
        assert_eq!(
            int(&cancelled, 1),
            Some(Variable::Int(0)),
            "no button, no answer"
        );
    }

    #[test]
    fn the_arguments_of_show_popup_are_read_in_order() {
        let args = [
            Variable::Int(321167),
            Variable::Int(1),
            Variable::Object(ObjectId::INVALID),
            Variable::Int(0),
            Variable::Int(0),
        ];
        let popup = from_args(&args).unwrap();
        assert_eq!(popup.text, 321167);
        assert_eq!(popup.kind, 1);
        assert_eq!(popup.owner, ObjectId::INVALID);
        assert_eq!(popup.flags, (0, 0));
    }

    #[test]
    fn a_call_without_a_text_reference_is_refused_and_defaults_fill_the_rest() {
        assert!(from_args(&[Variable::Object(ObjectId::INVALID)]).is_none());
        let popup = from_args(&[Variable::Int(7)]).unwrap();
        assert_eq!(
            (popup.kind, popup.owner, popup.flags),
            (1, ObjectId::INVALID, (0, 0))
        );
    }

    #[test]
    fn the_box_shows_its_text_and_the_buttons_of_its_kind() {
        let one = values("Gather your party?", &[], 3, None);
        assert_eq!(one[1], (NUM_BUTTONS.to_string(), HostValue::Number(1.0)));
        assert_eq!(
            one[2],
            (
                "GUIPopupLayer.Label0".to_string(),
                HostValue::String("OK".into())
            )
        );
        // Kind 1 (Area Transition): Yes and No, each calling its own function
        let labels: Vec<String> = button_strrefs(1).iter().map(|id| id.to_string()).collect();
        let yes_no = values("Gather your party?", &labels, 1, Some(ObjectId(9)));
        assert_eq!(yes_no[1].1, HostValue::Number(2.0));
        assert_eq!(
            yes_no[5],
            (
                "GUIPopupLayer.Callback1".to_string(),
                HostValue::String("GUIPopupLayer.ScriptDialogResult 1 2 9".into())
            )
        );
        assert_eq!(button_strrefs(1), &[321168, 321169]);
        assert_eq!(button_strrefs(5), &[325483]);
        assert!(has_input(2) && !has_input(1));
        assert_eq!(training_step(5), Some((398585, 398586)));
        assert_eq!(training_step(0), None);
    }
}
