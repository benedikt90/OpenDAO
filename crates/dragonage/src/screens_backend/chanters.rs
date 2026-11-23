//! The chanters' board screen (`chanters.gfx`, ShowChantersGUI): what it reads from the game, and what it asks of it.
//!
//! What the movie reads (verified in its ActionScript, `tools gfx-as chanters`): the header `Journal.ChanterBoard.Header`
//! (a text), and the entries `Journal.ChanterBoard.ChanterEntries`, a list whose members are the `<list>.<i>` values
//! (the movie counts them with GetNumMembers). Each entry reads `.PlotName`, `.JournalText` and `.PlotResRef` (texts)
//! and `.Accepted` (a number, 1 when the quest is accepted; the movie then shows its seal and disables Accept).
//!
//! What it sends: `Journal.AcceptChantersQuest` with the index of the entry the player accepts (`nPlotIndex`, the
//! `nIndex` the row was given), and `Journal.ClearChanterBoard` when the screen finishes.

use flash::avm::HostValue;

use super::inventory::text;
use crate::chanters::BoardRow;
use crate::world::World;

/// The movie of the screen.
pub const MOVIE: &str = "chanters";
/// The header token (the board's HeaderStrID text).
pub const HEADER: &str = "Journal.ChanterBoard.Header";
/// The list token of the entries.
pub const ENTRIES: &str = "Journal.ChanterBoard.ChanterEntries";
/// The message of the movie's accept button.
pub const ACCEPT: &str = "Journal.AcceptChantersQuest";
/// The message the movie sends when it finishes.
pub const CLEAR: &str = "Journal.ClearChanterBoard";

/// What the screen asked the game to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Accept the entry at `index` (its position in the list the screen was fed).
    Accept { index: usize },
    /// The screen finished.
    Clear,
}

/// The values the screen reads: the header, and each row with its texts and its accepted state. The accepted state is
/// read from the plot flags each time, so an accept shows on the next feed.
pub fn values(world: &World, header: &str, rows: &[BoardRow]) -> Vec<(String, HostValue)> {
    let mut out = vec![(HEADER.into(), text(header))];
    for (i, row) in rows.iter().enumerate() {
        let prefix = format!("{ENTRIES}.{i}");
        let accepted = world.plot_flags().get(&row.guid, row.accepted_flag);
        out.push((prefix.clone(), number(i as f64)));
        out.push((format!("{prefix}.PlotName"), text(&row.name.text)));
        out.push((format!("{prefix}.JournalText"), text(&row.description.text)));
        out.push((format!("{prefix}.PlotResRef"), text(&row.plot_ref)));
        out.push((
            format!("{prefix}.Accepted"),
            number(f64::from(u8::from(accepted))),
        ));
    }
    out
}

/// The command a message of the chanters' screen asks for. None for a message it does not handle, or an accept whose
/// index is not a whole number.
pub fn command(name: &str, args: &[String]) -> Option<Command> {
    match name {
        ACCEPT => {
            let index = args.first()?.trim().parse::<f64>().ok()?;
            (index >= 0.0 && index.fract() == 0.0).then_some(Command::Accept {
                index: index as usize,
            })
        }
        CLEAR => Some(Command::Clear),
        _ => None,
    }
}

/// Carry out `command` for the rows the screen shows. Returns a line for the log.
///
/// An accept sets the row's accepted flag with notify (the plot's script hears the SET_PLOT of it). A row that is
/// already accepted is refused, as the movie already disables its Accept button then.
pub fn apply(world: &mut World, rows: &[BoardRow], command: Command) -> String {
    match command {
        Command::Accept { index } => {
            let Some(row) = rows.get(index) else {
                return format!("accept {index}: no such row");
            };
            if world.plot_flags().get(&row.guid, row.accepted_flag) {
                return format!("accept {}: already accepted", row.plot_ref);
            }
            if world.set_party_plot_flag_notify(&row.guid, row.accepted_flag) {
                format!(
                    "accepted {} (flag {} of {})",
                    row.plot_ref, row.accepted_flag, row.guid
                )
            } else {
                format!("accept {}: the plot does not resolve", row.plot_ref)
            }
        }
        Command::Clear => "closed".into(),
    }
}

fn number(n: f64) -> HostValue {
    HostValue::Number(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chanters::{select, BoardPlot};
    use crate::plot::{Plot, PlotEntry, PlotFlag, TalkText};
    use crate::world::test_world;

    /// A GUID-shaped key, so the plot's flags resolve by it with no `.plo` in the test world.
    const GUID: &str = "0123456789ABCDEF0123456789ABCDEF";

    /// A plot with a visible flag 0 and an accepted flag 1, and the visible flag set: one row on the board.
    fn board() -> (World, Vec<BoardRow>) {
        let mut world = test_world();
        world.plot_flags_mut().set(GUID, 0, true);
        let plot = Plot {
            entries: vec![PlotEntry {
                resref: "lite_test".into(),
                guid: GUID.into(),
                name: TalkText::default(),
                flags: vec![
                    PlotFlag {
                        id: 0,
                        ..Default::default()
                    },
                    PlotFlag {
                        id: 1,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
        };
        let rows = select(
            &[BoardPlot {
                plot_ref: "lite_test".into(),
                visible_flag: 0,
                accepted_flag: 1,
            }],
            &[plot],
            world.plot_flags(),
        );
        (world, rows)
    }

    /// The movie's list: the row's index is its member, and its texts and Accepted are read from the world.
    #[test]
    fn the_movie_reads_each_row_by_its_index_with_its_accepted_state() {
        let (world, rows) = board();
        assert_eq!(rows.len(), 1);
        let values = values(&world, "Chanter's Board", &rows);
        let get = |key: &str| {
            values
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(
            get(HEADER),
            Some(HostValue::String("Chanter's Board".into()))
        );
        assert_eq!(
            get("Journal.ChanterBoard.ChanterEntries.0"),
            Some(number(0.0))
        );
        assert_eq!(
            get("Journal.ChanterBoard.ChanterEntries.0.PlotResRef"),
            Some(HostValue::String("lite_test".into()))
        );
        assert_eq!(
            get("Journal.ChanterBoard.ChanterEntries.0.Accepted"),
            Some(number(0.0))
        );
        assert_eq!(get("Journal.ChanterBoard.ChanterEntries.1"), None);
    }

    /// An accept sets the accepted flag, and the next feed shows the row accepted. A second accept is refused.
    #[test]
    fn an_accept_sets_the_row_accepted_and_is_not_repeated() {
        let (mut world, rows) = board();
        let accept = command(ACCEPT, &["0".into()]);
        assert_eq!(accept, Some(Command::Accept { index: 0 }));
        let line = apply(&mut world, &rows, accept.unwrap());
        assert!(line.starts_with("accepted lite_test (flag 1 of "), "{line}");
        assert!(world.plot_flags().get(GUID, 1));
        let fed = values(&world, "", &rows);
        let accepted = fed
            .iter()
            .rev()
            .find(|(k, _)| k == "Journal.ChanterBoard.ChanterEntries.0.Accepted")
            .map(|(_, v)| v.clone());
        assert_eq!(accepted, Some(number(1.0)));
        assert_eq!(
            apply(&mut world, &rows, Command::Accept { index: 0 }),
            "accept lite_test: already accepted"
        );
        assert_eq!(
            apply(&mut world, &rows, Command::Accept { index: 3 }),
            "accept 3: no such row"
        );
    }

    /// The two messages the movie sends: an accept with a whole index, and the close. Others are not the screen's.
    #[test]
    fn the_messages_name_an_accept_index_and_the_close() {
        assert_eq!(
            command(ACCEPT, &["2".into()]),
            Some(Command::Accept { index: 2 })
        );
        assert_eq!(
            command(ACCEPT, &["2.0".into()]),
            Some(Command::Accept { index: 2 })
        );
        assert_eq!(command(ACCEPT, &["-1".into()]), None);
        assert_eq!(command(ACCEPT, &["1.5".into()]), None);
        assert_eq!(command(ACCEPT, &[]), None);
        assert_eq!(command(CLEAR, &[]), Some(Command::Clear));
        assert_eq!(command("GUI.HideFullScreenGUI", &[]), None);
    }
}
