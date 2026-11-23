//! The Tactics screen (`tactics.gfx`): the hero's tactic list, one row per slot.
//!
//! The movie reads `GUI.SelectedChar.Tactics.TacticsList.<n>.{Enabled, Target, TargetID, Condition, ConditionID,
//! Command, CommandParam, CommandItem, ItemName, ItemIcon}` (verified in the movie's bytecode); the row count is
//! `GetNumMembers` of the list token, which counts the `<n>` entries. The list is the one the evaluator runs
//! (`World::tactic_list`). Which field holds a name and which a number is a guess until the row shows on screen:
//! the target and condition are published as their numbers (the movie maps them through its tables).

use dragonage::world::World;
use flash::avm::HostValue;
use nwscript::ObjectId;

use super::game::GameScreens;

/// The movie (and screen) name.
pub const SCREEN: &str = "tactics";

/// The token prefix of the list the movie reads.
pub const LIST: &str = "GUI.SelectedChar.Tactics.TacticsList";

/// The Enabled switch of the creature's tactics: 1 on, 0 off (the movie writes it with SetValue).
pub const ENABLED: &str = "GUI.SelectedChar.Tactics.Enabled";
/// The custom preset slots (`NumCustomSlots`) and the predefined presets (`PresetIdList.<n>`, a `tacticsuserpresets` ID)
/// the movie reads.
const NUM_CUSTOM_SLOTS: &str = "GUI.SelectedChar.Tactics.NumCustomSlots";
const PRESET_LIST: &str = "GUI.SelectedChar.Tactics.PresetIdList";

/// The tokens the preset picker's button reads (`PresetPicker.UpdatePickerButtonLabel`: `GetPresetName(.PresetIndex,
/// .PresetType)`, with a "*" after it while `.Dirty` is not 0), and the movie's constants for the type
/// (`Tactics.PRESET_TYPE_CUSTOM` 1, `PRESET_TYPE_PREDEFINED` 2, from its bytecode).
const PRESET_TYPE: &str = "GUI.SelectedChar.Tactics.PresetType";
const PRESET_INDEX: &str = "GUI.SelectedChar.Tactics.PresetIndex";
const PRESET_DIRTY: &str = "GUI.SelectedChar.Tactics.Dirty";

/// Publish the same selection used by the script host and the save writer.
fn preset_values(world: &World, id: ObjectId) -> [(String, HostValue); 3] {
    let (kind, index, dirty) = world.tactic_preset_selection(id);
    [
        (PRESET_TYPE.to_string(), HostValue::Number(f64::from(kind))),
        (PRESET_INDEX.to_string(), HostValue::Number(index as f64)),
        (
            PRESET_DIRTY.to_string(),
            HostValue::Number(f64::from(u8::from(dirty))),
        ),
    ]
}

/// The value the last feed published under `name`, if the screen was fed.
fn published(game: &GameScreens, name: &str) -> Option<HostValue> {
    game.tactics_fed
        .as_ref()?
        .iter()
        .find(|(token, _)| token == name)
        .map(|(_, value)| value.clone())
}

/// The rows of creature `id`'s tactic list, as the movie reads them.
pub fn values_of(world: &World, id: ObjectId) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    for (n, tactic) in world.tactic_list(id).iter().enumerate() {
        let row = format!("{LIST}.{n}");
        let number = |v: i32| HostValue::Number(f64::from(v));
        // The member itself: GetNumMembers counts the consecutive `<list>.<n>` entries
        out.push((row.clone(), HostValue::Number(n as f64)));
        out.push((format!("{row}.Enabled"), HostValue::Boolean(tactic.enabled)));
        out.push((format!("{row}.Target"), number(tactic.target_type)));
        // The picker's object of a Follower row (`PickedTargetID`, the entry's target object; the movie's none is -1); any
        // other row's id stays its type
        let target_id = match (tactic.target_type, tactic.target_object) {
            (6, 0) => -1,
            (6, object) => object,
            (target_type, _) => target_type,
        };
        out.push((format!("{row}.TargetID"), number(target_id)));
        out.push((format!("{row}.Condition"), number(tactic.condition)));
        let condition_id = if tactic.condition_object == 0 {
            -1
        } else {
            tactic.condition_object
        };
        out.push((format!("{row}.ConditionID"), number(condition_id)));
        out.push((format!("{row}.Command"), number(tactic.command)));
        out.push((format!("{row}.CommandParam"), number(tactic.command_param)));
        out.push((format!("{row}.CommandItem"), number(tactic.command_item)));
        out.push((format!("{row}.ItemName"), HostValue::String("".into())));
        out.push((format!("{row}.ItemIcon"), HostValue::String("".into())));
    }
    out
}

/// The movie's edit messages. Its picker and row writes land in the screen's tokens (`SetValue`); a `DirtyPreset`
/// (a row was changed) or `ValidateAction` (an action was picked) makes them the creature's list, so the evaluator
/// runs what the player set. A message with no change to the list does nothing.
pub fn answer(game: &mut GameScreens, world: &mut World, message: &dragonage::guibackend::Message) {
    if !game.shows(SCREEN) {
        return;
    }
    let Some(id) = game.subject().or_else(|| world.hero()) else {
        return;
    };
    match message.name.as_str() {
        "GUI.SelectedChar.Tactics.DirtyPreset" | "GUI.SelectedChar.Tactics.ValidateAction" => {
            list_changed(game, world, id)
        }
        // SavePreset(slot), LoadPreset(index, type) and SetBehaviour(index): the movie sends its values as text
        "GUI.SelectedChar.Tactics.SavePreset" => {
            if let Some(slot) = number_arg(message, 0) {
                world.save_preset(id, slot);
            }
        }
        "GUI.SelectedChar.Tactics.LoadPreset" => {
            if let (Some(index), Some(kind)) = (number_arg(message, 0), number_arg(message, 1)) {
                if world.load_preset(id, index, kind as i32) {
                    // The movie builds each row's labels once: rebuild them from the loaded list
                    game.call_screen(SCREEN, "Tactics.TacticList.RefreshList");
                }
            }
        }
        "GUI.SelectedChar.Tactics.SetBehaviour" => {
            if let Some(index) = number_arg(message, 0) {
                world.set_behaviour(id, index as i32);
            }
        }
        _ => {}
    }
}

/// The `n`th argument of a message as a non-negative whole number (the movie sends numbers as text).
fn number_arg(message: &dragonage::guibackend::Message, n: usize) -> Option<usize> {
    let value: f64 = message.args.get(n)?.trim().parse().ok()?;
    (value >= 0.0).then_some(value as usize)
}

/// The creature's rows changed on the screen (DirtyPreset, ValidateAction): they become its list.
fn list_changed(game: &mut GameScreens, world: &mut World, id: ObjectId) {
    let current = world.tactic_list(id).to_vec();
    let rows = dragonage::screens_backend::tactics::list_from_rows(&current, &|name| {
        game.screen_value(SCREEN, name)
    });
    if std::env::var_os("ORIGINS_GUI_LOG").is_some() {
        eprintln!(
            "gui tactics answer {id:?}: now {current:?} screen {rows:?} token {:?}",
            game.screen_value(SCREEN, &format!("{LIST}.0.Target"))
        );
    }
    if rows != current {
        world.set_tactic_list(id, rows);
        // The movie builds each row's labels once, when the row is made: rebuild the rows from the list
        // (its RefreshList also tells the backend, which ignores it)
        game.call_screen(SCREEN, "Tactics.TacticList.RefreshList");
    }
}

/// Feed the Tactics screen while it is on display: the subject's list, or the hero's when no creature is set, and
/// the creature's option lists the pickers ask for (`screens_backend::tactics::options`).
pub fn feed(game: &mut GameScreens, world: &mut World) {
    if !game.shows(SCREEN) {
        game.tactics_fed = None;
        return;
    }
    let Some(id) = game.subject().or_else(|| world.hero()) else {
        return;
    };
    // The movie writes the Enabled switch (SetValue) when it is pressed. A value that differs from the one the last feed
    // published is the movie's write, and it becomes the creature's switch.
    if let Some(published) = published(game, ENABLED) {
        let token = game.screen_value(SCREEN, ENABLED);
        if token != published {
            match token {
                HostValue::Number(v) => world.set_tactics_enabled(id, v != 0.0),
                HostValue::Boolean(b) => world.set_tactics_enabled(id, b),
                _ => {}
            }
        }
    }
    let mut values = values_of(world, id);
    values.extend(dragonage::screens_backend::tactics::options(world, id));
    values.push((
        "GUI.SelectedChar.ID".to_owned(),
        HostValue::Number(f64::from(id.0)),
    ));
    values.push((
        ENABLED.to_string(),
        HostValue::Number(f64::from(u8::from(world.tactics_enabled(id)))),
    ));
    values.extend(preset_values(world, id));
    // The behaviour picker's button shows the creature's current `AI_BEHAVIOR` (property 18): the movie observes
    // `GUI.SelectedChar.Attributes.<CONST_PROPERTY_AIBEHAVIOUR>.Total` (`BehaviourPicker`, `gfx-as tactics`); the constant
    // is the property's number (GUESSED: the movie's constant table is not read, and 18 is the `GetCreatureProperty` one)
    values.push((
        format!(
            "GUI.SelectedChar.Attributes.{}.Total",
            dragonage::rules::tables::AI_BEHAVIOR
        ),
        HostValue::Number(f64::from(world.creature_property_read(
            id,
            dragonage::rules::tables::AI_BEHAVIOR,
            0,
        ))),
    ));
    values.push((
        NUM_CUSTOM_SLOTS.to_string(),
        HostValue::Number(world.custom_tactic_slots(id) as f64),
    ));
    for (i, preset) in world.predefined_presets(id).into_iter().enumerate() {
        values.push((
            format!("{PRESET_LIST}.{i}"),
            HostValue::Number(f64::from(preset)),
        ));
    }
    // The movie writes its rows (SetValue) between two feeds, and the answer reads them one frame later: a feed
    // that would write the same values again is skipped, so those writes are not overwritten first
    if game.tactics_fed.as_ref() == Some(&values) {
        return;
    }
    game.feed(&values);
    game.tactics_fed = Some(values);
}
