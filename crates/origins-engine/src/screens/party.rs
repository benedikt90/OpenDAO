//! The party picker (`partypicker.gfx`, the `ShowPartyPickerGUI` routine) over the world. Its data and the
//! party change are `dragonage::screens_backend::party`; this module opens the movie, feeds it every frame
//! and answers its messages.
//!
//! The movie loads a candidate's picture when the candidate's `.ID` token changes (its observer is on the
//! `.ID`), so a picture rendered after the movie started is never loaded. The picker therefore opens once its
//! candidates' pictures are rendered, or after [`PICTURE_WAIT`] frames (the candidate then shows no picture).
//!
//! Accept (`SubmitPartyChanges`) applies the selection and closes the screen. Escape closes the screen without
//! applying anything. Either way PARTYPICKER_CLOSED fires once.

use anyhow::Result;
use dragonage::guibackend::Message;
use dragonage::screens_backend::party::{self, Picker, PORTRAIT_SLOTS};
use dragonage::world::World;
use flash::avm::HostValue;
use nwscript::ObjectId;

use super::game::GameScreens;
use crate::portrait;

/// The screen's name for `gui_manager::screen_movie`.
pub const SCREEN: &str = "PartyPicker";

/// The frames a picker waits for its candidates' pictures before it opens without them.
pub const PICTURE_WAIT: u32 = 240;

/// A picker that is waiting for its pictures, and the frames it has waited.
struct Waiting {
    picker: Picker,
    frames: u32,
}

/// The picker on display, if one is open, and the one waiting for its pictures.
#[derive(Default)]
pub struct PartyPicker {
    picker: Option<Picker>,
    waiting: Option<Waiting>,
    /// The feeds since the picker was shown (see `feed`).
    frames: u32,
    /// The selection changes the scene has not played yet: a member and whether it joined (true) or left the selection
    /// (pass 796; the animation, sound and effect of its `partypicker` row, see `Play::play_picker_changes`).
    changes: Vec<(ObjectId, bool)>,
}

/// The feeds during which an empty candidate's `.ID` is 0 before it becomes null (see `PartyPicker::feed`).
const EMPTY_ID_PRIMING_FRAMES: u32 = 2;

/// Whether `name` is the `.ID` token of a candidate slot (`PartyPicker.SelectedPartyMember.<i>.ID`).
fn is_empty_candidate_id(name: &str) -> bool {
    name.starts_with("PartyPicker.SelectedPartyMember.") && name.ends_with(".ID")
}

impl PartyPicker {
    /// Ask for the picker for the party as it is now, with the status the script set. It opens at once when its
    /// candidates' pictures are rendered, else once they are (see the module note). A picker already asked for is
    /// left as it is.
    pub fn open(&mut self, game: &mut GameScreens, world: &World, status: i32) -> Result<()> {
        if self.picker.is_some() || self.waiting.is_some() {
            return Ok(());
        }
        let picker = Picker::new(world, status);
        if pictures_ready(&picker, world) {
            return self.show(game, world, picker);
        }
        self.waiting = Some(Waiting { picker, frames: 0 });
        Ok(())
    }

    /// Show the movie for `picker`. The values are the movie's defaults while it starts (it reads its status and
    /// its portraits then), and the per-frame feed takes over.
    fn show(&mut self, game: &mut GameScreens, world: &World, picker: Picker) -> Result<()> {
        let values = values_of(&picker, world);
        for (name, value) in &values {
            match value {
                Some(value) => game.set_default(name, value.clone()),
                None => game.remove_default(name),
            }
        }
        let result = game.open(SCREEN);
        for (name, _) in &values {
            game.remove_default(name);
        }
        result?;
        self.picker = Some(picker);
        self.frames = 0;
        Ok(())
    }

    /// Whether a picker is on display or waiting for its pictures (the world waits for it).
    pub fn is_pending(&self) -> bool {
        self.picker.is_some() || self.waiting.is_some()
    }

    /// Whether the picker's screen is on display.
    pub fn is_shown(&self) -> bool {
        self.picker.is_some()
    }

    /// Feed the open picker from the world, once a frame, and open a waiting one when its pictures are ready. A
    /// picker whose screen is no longer on display was closed without Accept: its selection is dropped and
    /// PARTYPICKER_CLOSED fires.
    pub fn feed(&mut self, game: &mut GameScreens, world: &mut World) {
        if let Some(waiting) = self.waiting.as_mut() {
            waiting.frames += 1;
            if pictures_ready(&waiting.picker, world) || waiting.frames >= PICTURE_WAIT {
                let Some(waiting) = self.waiting.take() else {
                    return;
                };
                if let Err(e) = self.show(game, world, waiting.picker) {
                    eprintln!("error: the party picker: {e:#}");
                }
            }
            return;
        }
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        if !game.shows(SCREEN) {
            self.picker = None;
            party::closed(world);
            return;
        }
        // An empty candidate's `.ID` must reach its observer as a value and then as null, or the observer never
        // hides its portrait (the portrait starts shown): 0 for the first feeds, then null
        self.frames = self.frames.saturating_add(1);
        for (name, value) in values_of(picker, world) {
            match value {
                Some(value) => game.set_value(&name, value),
                None if is_empty_candidate_id(&name) && self.frames <= EMPTY_ID_PRIMING_FRAMES => {
                    game.set_value(&name, HostValue::Number(0.0));
                }
                None if is_empty_candidate_id(&name) => game.set_value(&name, HostValue::Null),
                None => game.remove_value(&name),
            }
        }
    }

    /// The index a click on the candidate `id` sends (`UnselectPartyMember`), in the picker on display, if it is one.
    pub fn candidate_index(&self, id: ObjectId) -> Option<usize> {
        self.picker
            .as_ref()?
            .candidates
            .iter()
            .position(|&c| c == id)
    }

    /// The portrait slot the member `id` is in, in the picker on display, if it is selected.
    pub fn slot_of(&self, id: ObjectId) -> Option<usize> {
        self.picker.as_ref()?.slots().iter().position(|&m| m == id)
    }

    /// Answer the picker's messages: a click on a portrait, a click on a candidate in the scene, Remove All and
    /// Accept. Returns the lines for the log.
    pub fn handle(
        &mut self,
        game: &mut GameScreens,
        world: &mut World,
        messages: &[Message],
    ) -> Vec<String> {
        let mut lines = Vec::new();
        for message in messages {
            let Some(picker) = self.picker.as_mut() else {
                break;
            };
            let before = picker.selected.clone();
            match message.name.as_str() {
                // A click on a portrait: the member of that slot leaves the selection
                "GameModeController.UnselectPartyMember" => {
                    if let Some(slot) = index_arg(message) {
                        let member = picker.slots().get(slot).copied();
                        let changed = picker.unselect_slot(slot);
                        lines.push(format!(
                            "picker: portrait {slot} {member:?} out (changed: {changed})"
                        ));
                        // An empty portrait takes the next candidate: the pick of a pool member outside the camp
                        if member.is_none() {
                            let put = picker.fill_empty_slot(slot);
                            lines.push(format!("picker: empty portrait {slot} takes {put:?}"));
                        }
                    }
                }
                // A click on a candidate in the 3D view (the port's own message: the exe's scene picks the model under
                // the cursor, `SelectPartyMemberUnderCursorMessage`); the argument is the candidate's index
                "GameModeController.SelectPartyMemberUnderCursor" => {
                    if let Some(index) = index_arg(message) {
                        let member = picker.candidates.get(index).copied();
                        let changed = member.is_some_and(|id| picker.select(id));
                        lines.push(format!(
                            "picker: candidate {index} {member:?} in (changed: {changed})"
                        ));
                    }
                }
                "GameModeController.ClearPartyPicker" => {
                    let changed = picker.clear();
                    lines.push(format!("picker: remove all (changed: {changed})"));
                }
                "GameModeController.SubmitPartyChanges" => {
                    let Some(picker) = self.picker.take() else {
                        break;
                    };
                    if picker.in_use() {
                        let done = party::submit(world, &picker);
                        lines.push(format!(
                            "picker: accepted, added {:?}, dropped {:?}",
                            done.added, done.dropped
                        ));
                    } else {
                        // Read only: the screen closes, the party does not change
                        party::closed(world);
                        lines.push("picker: closed without a change (not in use)".to_string());
                    }
                    game.close_top(SCREEN);
                    // Nothing after an Accept belongs to this picker
                    break;
                }
                _ => {}
            }
            let (joined, left) = party::selection_diff(&before, &picker.selected);
            self.changes.extend(left.into_iter().map(|id| (id, false)));
            self.changes.extend(joined.into_iter().map(|id| (id, true)));
        }
        lines
    }

    /// The selection changes since the last call, in the order they happened.
    pub fn take_changes(&mut self) -> Vec<(ObjectId, bool)> {
        std::mem::take(&mut self.changes)
    }
}

/// The first argument of a picker message as a non-negative index.
fn index_arg(message: &Message) -> Option<usize> {
    message
        .args
        .first()
        .and_then(|a| a.parse::<f64>().ok())
        .filter(|i| *i >= 0.0)
        .map(|i| i as usize)
}

/// Whether every candidate of `picker` has its picture rendered.
fn pictures_ready(picker: &Picker, world: &World) -> bool {
    picker
        .candidates
        .iter()
        .all(|&id| portrait::member_picture(world, id).is_some())
}

/// The values of the picker: the party's attributes, and the picture of the member in each portrait slot (`?` until
/// rendered, the movie's value for no picture).
fn values_of(picker: &Picker, world: &World) -> Vec<(String, Option<HostValue>)> {
    let mut values = party::values(picker, world);
    for i in 0..PORTRAIT_SLOTS {
        let name = format!("PartyPicker.SelectedPartyMember.{i}.Portrait");
        let value = picker.slots().get(i).map(|&id| {
            let picture = portrait::member_picture(world, id).unwrap_or_else(|| "?".to_string());
            HostValue::String(picture.as_str().into())
        });
        values.push((name, value));
    }
    values
}
