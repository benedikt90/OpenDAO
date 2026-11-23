//! Placeable state changes: the animation a placeable plays when its state changes (a door
//! opening, a chest closing, a trap going off).
//!
//! `SetPlaceableState` stores the state of a placeable (see [`crate::script::funcs_query`]), and
//! [`crate::game_state`] queues a [`PlaceableChange`] for each change. The state table of the
//! placeable's kind gives the animations: `placeable_types` names it in `StateController` (such
//! as `StateCnt_Door`, the table `statecnt_door.gda`). Its rows are states (`ID` is the state
//! number, `Label` its name), and the column named after a state is the animation of the change
//! to that state from the row's state: the diagonal is the row's own idle, the other cells are
//! the transitions (verified on `statecnt_door`: Closed_Unlocked to Open is `door_closetoopen`
//! 1013, and Open to Closed_Unlocked is `door_opentoclose` 1014). The animation ids are rows of
//! `anim_placeables.gda`, whose `Type` is 1 for a looping state and 0 for a transition.

use nwscript::ObjectId;

use aurora::filetype;
use aurora::gda::Table;
use aurora::resman::ResMan;

/// A placeable's state changed from `from` to `to` (both state numbers of its state table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaceableChange {
    pub object: ObjectId,
    pub from: i32,
    pub to: i32,
}

/// The state table of one kind of placeable.
pub struct StateTable {
    table: Table,
}

impl StateTable {
    /// Load a state table by its `StateController` name, such as `StateCnt_Door`.
    pub fn load(rm: &ResMan, controller: &str) -> Option<StateTable> {
        let ty = filetype::from_extension("gda")?;
        let data = rm.get(&controller.to_ascii_lowercase(), ty).ok()?;
        Some(StateTable {
            table: Table::from_gda(&data).ok()?,
        })
    }

    /// The row of state `state` (its `ID`).
    fn row(&self, state: i32) -> Option<aurora::gda::Row<'_>> {
        self.table.find_row("ID", &state.to_string())
    }

    /// Door visibility reads the current state's BlockVis (0x74bcc0, 0xa3bac0).
    pub(crate) fn blocks_visibility(&self, state: i32) -> bool {
        self.row(state).is_some_and(|row| row.int("BlockVis") != 0)
    }

    /// The name of state `state` (its `Label`), if the table has it.
    pub fn label(&self, state: i32) -> Option<String> {
        self.row(state).map(|row| row.string("Label").to_owned())
    }

    /// The animation id (a row of `anim_placeables`) of the change from `from` to `to`. With
    /// `from == to` it is the idle of that state. None when the table has no such cell.
    pub fn animation(&self, from: i32, to: i32) -> Option<i32> {
        let target = self.label(to)?;
        let id = self.row(from)?.int(target.as_str());
        (id != 0).then_some(id)
    }

    /// The idle animation of state `state`.
    pub fn idle(&self, state: i32) -> Option<i32> {
        self.animation(state, state)
    }

    /// The action a placeable in state `state` offers to a USE: the row's `Action0` (0 when it
    /// offers none). Door: Closed_Unlocked offers Open (1), Open offers Close (2). Chest:
    /// Closed_Unlocked offers Loot (11), Closed_Locked offers Unlock (3).
    pub fn action(&self, state: i32) -> Option<i32> {
        let action = self.row(state)?.int("Action0");
        (action != 0).then_some(action)
    }

    /// The state a successful `action` moves state `state` to. The row's `ActionN` column names
    /// the action and `SuccessN` the state it reaches (-1 keeps the state). None when the row has
    /// no such action, or the action keeps the state.
    pub fn success(&self, state: i32, action: i32) -> Option<i32> {
        // Action 0 is "no action" (placeable_core's result when nothing is pending). The empty
        // ActionN columns read as 0, so it would match them and move the placeable (an open door
        // closed straight after it opened, in the Prelude's pantry).
        if action == 0 {
            return None;
        }
        let row = self.row(state)?;
        (0..3)
            .find_map(|n| {
                let action_col = format!("Action{n}");
                let success_col = format!("Success{n}");
                (row.int(action_col.as_str()) == action).then(|| row.int(success_col.as_str()))
            })
            .filter(|&next| next >= 0)
    }

    /// The number of states the table has (its rows). The engine keeps a state only below this count
    /// (see `funcs_query::stored_state`).
    pub fn row_count(&self) -> i32 {
        self.table.row_count() as i32
    }

    /// The state whose `Label` is `label` (such as `Open` or `Closed_Unlocked`), if the table has one.
    pub fn state_of_label(&self, label: &str) -> Option<i32> {
        Some(self.table.find_row("Label", label)?.int("ID"))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use aurora::dao::index_dao;

    use super::*;

    /// Real data: the labels of the states the locks use (state 1 is the locked one, by the door's
    /// table: its Closed_Unlocked is 0 and its Open is 2).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn lock_state_labels_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        for controller in ["StateCnt_Door", "StateCnt_Container"] {
            let table = StateTable::load(&rm, controller).expect("state table");
            assert_eq!(
                table.label(0).as_deref(),
                Some("Closed_Unlocked"),
                "{controller}"
            );
            assert_eq!(
                table.label(1).as_deref(),
                Some("Closed_Locked"),
                "{controller}"
            );
            assert_eq!(table.label(2).as_deref(), Some("Open"), "{controller}");
        }
        // An unlock (action 3) on a locked container goes to Closed_Unlocked; looting keeps it.
        let container = StateTable::load(&rm, "StateCnt_Container").expect("state table");
        assert_eq!(container.success(1, 3), Some(0));
        assert_eq!(container.success(0, 11), None);
        assert_eq!(container.action(0), Some(11), "a closed chest offers Loot");
        assert_eq!(container.action(1), Some(3), "a locked chest offers Unlock");
        // A door's USE offers Open when closed and Close when open; a successful Open opens it.
        let door = StateTable::load(&rm, "StateCnt_Door").expect("state table");
        assert_eq!(door.action(0), Some(1), "a closed door offers Open");
        assert_eq!(door.action(2), Some(2), "an open door offers Close");
        assert_eq!(door.success(0, 1), Some(2));
        assert_eq!(door.success(2, 2), Some(0));
    }

    /// Real data: the door's transitions are the ones `anim_placeables` names.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn door_transitions_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let doors = StateTable::load(&rm, "StateCnt_Door").expect("door states");
        assert_eq!(doors.label(0).as_deref(), Some("Closed_Unlocked"));
        assert_eq!(doors.label(2).as_deref(), Some("Open"));
        // Closed to open plays the opening transition, then the open idle
        assert_eq!(doors.animation(0, 2), Some(1013));
        assert_eq!(doors.idle(2), Some(1010));
        // Open to closed plays the closing transition, then the closed idle
        assert_eq!(doors.animation(2, 0), Some(1014));
        assert_eq!(doors.idle(0), Some(1011));
        // A state the table does not have has no animation
        assert_eq!(doors.animation(0, 99), None);
        // Action 0 is "no action" (placeable_core's result when nothing is pending): an open door
        // must not close on it. The empty ActionN columns read as 0, so they must not match either.
        assert_eq!(doors.success(2, 0), None, "an open door keeps its state");
        assert_eq!(doors.success(0, 0), None, "a closed door keeps its state");
        // The rows are the states: 0 Closed_Unlocked, 1 Closed_Locked, 2 Open, 3 Dead, 4 Open_2, 5 Dead_2.
        // The Howe door's script sets state 4 (Open_2), which is an open door.
        assert_eq!(doors.row_count(), 6, "the door's states are its six rows");
        assert_eq!(doors.label(4).as_deref(), Some("Open_2"));
    }

    /// A seeded state table: a closed door (Open is ActionN 1, empty columns after it) and an open
    /// door (Close is Action0 2, the other columns empty, so they read as 0).
    fn seeded_doors() -> StateTable {
        const TABLE: &str = "2DA V2.0\n\n  ID Label Action0 Success0 Action1 Success1\n\
            0 0 Closed_Unlocked 1 2 0 0\n\
            1 2 Open 2 0 0 0\n";
        StateTable {
            table: Table::parse(TABLE.as_bytes()).expect("the seeded door table"),
        }
    }

    /// Seeded: a successful action moves the state it names, and action 0 (no action) moves
    /// nothing, even though the empty columns of the table read as 0 (an open door closed on it).
    #[test]
    fn an_action_zero_does_not_move_an_open_door_closed() {
        let doors = seeded_doors();
        assert_eq!(doors.success(0, 1), Some(2), "Open opens a closed door");
        assert_eq!(doors.success(2, 2), Some(0), "Close closes an open door");
        assert_eq!(
            doors.success(2, 0),
            None,
            "no action keeps the open door open"
        );
        assert_eq!(
            doors.success(0, 0),
            None,
            "no action keeps the closed door closed"
        );
        assert_eq!(
            doors.success(2, 3),
            None,
            "an action the row does not name keeps the state"
        );
    }
}
