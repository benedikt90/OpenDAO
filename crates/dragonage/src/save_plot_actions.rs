//! The campaign's plot actions (16840): the switch (16841), the action set (16842) and the entries (16843), one per action the
//! plot manager holds, each with its id (16844), state (16845), count (16846, -1 when no count was set) and updated flag
//! (16847). Measured on the 21 retail saves (pass 783): every one holds the same 11 entries, ids 1 and 3 to 12, the state 0
//! for 1 and 3 to 8 and 1 for 9 to 12, the count -1 and updated 0 (the army HUD's actions); the switch is 1, the set 0.
//! The reader is `0x6fd0b0` (`PTAI`, the schema); `SetPlotActionState` is `0x665980` -> `0x6fd150`.
//!
use crate::game_state::GLOBAL;
use crate::world::World;
use aurora::gff4::FieldType;
use aurora::gff4_write::{Record, Value};

pub(crate) const PLOT_ACTIONS: u32 = 16840;
const ENABLED: u32 = 16841;
const ACTION_SET: u32 = 16842;
const ENTRIES: u32 = 16843;
const ID: u32 = 16844;
const STATE: u32 = 16845;
const COUNT: u32 = 16846;
const UPDATED: u32 = 16847;

fn int(r: &Record, label: u32) -> Option<i64> {
    r.get(label).and_then(crate::save_session::int_of)
}

fn actions_of(campaign: &Record) -> Option<&Record> {
    match campaign.get(PLOT_ACTIONS)? {
        Value::Struct(r) | Value::Generic(r) => Some(r),
        _ => None,
    }
}

impl World {
    /// Read the properties of registered entries before rebuilding the saved set (0x6fdd00).
    pub(crate) fn restore_plot_actions(&mut self, campaign: &Record) {
        let Some(actions) = actions_of(campaign) else {
            return;
        };
        if let Some(on) = int(actions, ENABLED) {
            self.game
                .set_int(GLOBAL, "PlotActionsEnabled", i32::from(on != 0));
        }
        if let Some(Value::List(_, entries)) = actions.get(ENTRIES) {
            for entry in entries {
                let Value::Struct(entry) = entry else {
                    continue;
                };
                let Some(id) = int(entry, ID).and_then(|id| i32::try_from(id).ok()) else {
                    continue;
                };
                let Some(action) = self.game.plot_actions.entry_mut(id) else {
                    continue;
                };
                action.state = int(entry, STATE).unwrap_or(0) as i32;
                action.count = int(entry, COUNT).unwrap_or(-1) as i32;
                action.updated = int(entry, UPDATED).unwrap_or(0) != 0;
            }
        }
        if let Some(set) = int(actions, ACTION_SET) {
            self.select_plot_action_set(set as i32);
        }
    }

    /// The save holds every registered entry, even when its set is hidden.
    pub(crate) fn plot_actions_record(&self, loaded: Option<&Record>) -> Option<Record> {
        let enabled = self.game.int_set(GLOBAL, "PlotActionsEnabled");
        let set = self.game.int_set(GLOBAL, "PlotActionSet");
        let entries = &self.game.plot_actions.entries;
        if enabled.is_none() && set.is_none() && entries.is_empty() {
            return None;
        }
        let mut actions = loaded.cloned().unwrap_or_default();
        if let Some(on) = enabled {
            actions.set(ENABLED, Value::Uint16(on as u16));
        }
        if let Some(set) = set {
            actions.set(ACTION_SET, Value::Uint16(set as u16));
        }
        if !entries.is_empty() {
            let rows = entries
                .iter()
                .map(|entry| {
                    let mut row = Record::new();
                    row.set(ID, Value::Uint16(entry.id as u16));
                    row.set(STATE, Value::Uint16(entry.state as u16));
                    row.set(COUNT, Value::Sint32(entry.count));
                    row.set(UPDATED, Value::Sint8(i8::from(entry.updated)));
                    Value::Struct(row)
                })
                .collect();
            actions.set(ENTRIES, Value::List(FieldType::Struct, rows));
        }
        Some(actions)
    }
}
