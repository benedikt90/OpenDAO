//! The chanters' board (`chanters.gfx`, ShowChantersGUI): the plots a board lists, and the accept of one.
//!
//! The install's two tables hold the data. `jobboardplots` has a row per plot a board can list: `BoardID` is the board
//! (ShowChantersGUI's argument; Redcliffe is 13), `PlotRef` the plot's resref (its `plt_<resref>.plo`), and `VisibleFlag`
//! and `AcceptedFlag` are flag IDs of that plot. `jobboards` has each board's header talk reference (`HeaderStrID`).
//!
//! The two flags are the plot's own, verified in the install's `.plo` files (the real-data test below): for board 13's
//! five plots, `VisibleFlag` 0 is the plot's `*_CHANTER_BOARD` flag and `AcceptedFlag` 1 its `*_ACCEPTED` flag. In the
//! 21 real saves (`DAO_SAVES`) the visible bit and the accepted bit of these plots are never both set, and a plot whose
//! closing flag is set has its visible bit clear.
//!
//! The exe's Accept (`AcceptChantersQuestMessage`, the Journal's handler `FUN_006eb850`, pass 646): it takes the board's
//! entry at the message's index (a vector of `ChanterEntry`, null entries skipped), flips the entry's own state through its
//! vtable (+0x54, argument 1), and when the plot exists sets the plot flag `*(entry+0xf8)` to 1 with the hero as the
//! setter (`FUN_0075f7e0`, the plot setter): the entry's accepted flag, as the screen's accept sets it (`screens/chanters.rs`). The
//! donation has no sender in the exe: the only stores of 0x45 (CHANTERS_DONATION) are in the event-name registration
//! table of `FUN_00882680`, and `jobboards` names `donate.ncs`, which the install does not have.
//!
//! ponytail: the list rule is a reading of those saves, not of the engine's board code (not traced). A row is listed
//! while its visible flag or its accepted flag is set, and no flag that ends the plot is set. An accepted row stays
//! listed, so the movie's Accepted seal and its disabled Accept button have a row to show.

use aurora::gda::Table;
use aurora::resman::ResMan;

use crate::plot::{Plot, PlotFlags, TalkText};
use crate::world::World;

/// The board table: a row per board, with its header.
pub const BOARDS: &str = "jobboards";
/// The plot table: a row per plot a board can list.
pub const BOARD_PLOTS: &str = "jobboardplots";

/// One plot of a board, as `jobboardplots` gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardPlot {
    pub plot_ref: String,
    pub visible_flag: i64,
    pub accepted_flag: i64,
}

/// A row the board lists now: the plot, its title and journal text, and the flag it is accepted by.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardRow {
    pub plot_ref: String,
    /// The plot's GUID, the key its flags are stored under.
    pub guid: String,
    /// The title. Its text is empty until [`World::chanter_rows`] has the talk table; then the resref when the talk
    /// table has none (as the journal shows a quest with no title).
    pub name: TalkText,
    /// The journal text of the visible flag. Empty when the flag has none.
    pub description: TalkText,
    pub visible_flag: i64,
    pub accepted_flag: i64,
}

/// The rows of `table` for board `board`, in table order.
pub fn board_plots(table: &Table, board: i32) -> Vec<BoardPlot> {
    (0..table.row_count())
        .filter_map(|i| table.row(i))
        .filter(|row| row.int("BoardID") == board)
        .map(|row| BoardPlot {
            plot_ref: row.string("PlotRef").to_string(),
            visible_flag: i64::from(row.int("VisibleFlag")),
            accepted_flag: i64::from(row.int("AcceptedFlag")),
        })
        .collect()
}

/// The header talk reference of board `board` (`jobboards` HeaderStrID), None when the table has no such board.
pub fn header_strref(boards: &Table, board: i32) -> Option<u32> {
    (0..boards.row_count())
        .filter_map(|i| boards.row(i))
        .find(|row| row.int("ID") == board)
        .map(|row| row.int("HeaderStrID") as u32)
}

/// The rows `board` lists, given its plots and the plot flags: each plot of `board` that is in `plots`, when its
/// visible or its accepted flag is set and no flag that ends the plot is set. In the order of `board`.
pub fn select(board: &[BoardPlot], plots: &[Plot], flags: &PlotFlags) -> Vec<BoardRow> {
    let entries: Vec<_> = plots.iter().flat_map(|plot| &plot.entries).collect();
    board
        .iter()
        .filter_map(|row| {
            let entry = entries
                .iter()
                .find(|e| e.resref.eq_ignore_ascii_case(&row.plot_ref))?;
            let visible = flags.get(&entry.guid, row.visible_flag);
            let accepted = flags.get(&entry.guid, row.accepted_flag);
            let ended = entry
                .flags
                .iter()
                .any(|f| f.ends_plot && flags.get(&entry.guid, f.id));
            if ended || !(visible || accepted) {
                return None;
            }
            let description = entry
                .flags
                .iter()
                .find(|f| f.id == row.visible_flag)
                .map(|f| f.journal.clone())
                .unwrap_or_default();
            Some(BoardRow {
                plot_ref: entry.resref.clone(),
                guid: entry.guid.clone(),
                name: entry.name.clone(),
                description,
                visible_flag: row.visible_flag,
                accepted_flag: row.accepted_flag,
            })
        })
        .collect()
}

/// The table `name` of the install, None when it is missing or unreadable.
fn load_table(resources: &ResMan, name: &str) -> Option<Table> {
    let ty = aurora::filetype::from_extension("gda")?;
    let data = resources.get(name, ty).ok()?;
    Table::from_gda(&data).ok()
}

impl World {
    /// The header text of board `board`: its talk reference's text (`jobboards`), empty when the install has none.
    pub fn chanter_header(&mut self, board: i32) -> String {
        let Some(table) = load_table(&self.resources, BOARDS) else {
            return String::new();
        };
        header_strref(&table, board)
            .and_then(|strref| self.string_table_text(strref as i32))
            .unwrap_or_default()
    }

    /// The rows board `board` lists now (see [`select`]), with their titles and texts from the talk table. Parses every
    /// `.plo` of the install, as the journal does, so the screen reads it once when it opens, not each frame.
    pub fn chanter_rows(&mut self, board: i32) -> Vec<BoardRow> {
        let Some(table) = load_table(&self.resources, BOARD_PLOTS) else {
            return Vec::new();
        };
        let plots = self.script.plots.all_plots(&self.resources);
        let mut rows = select(
            &board_plots(&table, board),
            &plots,
            self.script.plots.flags(),
        );
        for row in &mut rows {
            for text in [&mut row.name, &mut row.description] {
                if text.text.is_empty() && text.strref != aurora::locstring::STRREF_INVALID {
                    text.text = self
                        .string_table_text(text.strref as i32)
                        .unwrap_or_default();
                }
            }
            if row.name.text.is_empty() {
                row.name.text = row.plot_ref.clone();
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::plot::{PlotEntry, PlotFlag};

    const GUID_A: &str = "0123456789ABCDEF0123456789ABCDEA";
    const GUID_B: &str = "0123456789ABCDEF0123456789ABCDEB";
    const GUID_C: &str = "0123456789ABCDEF0123456789ABCDEC";

    /// A plot with flag 0 (visible), flag 1 (accepted) and flag 2 (closing, ends the plot).
    fn plot(resref: &str, guid: &str) -> Plot {
        let flag = |id: i64, ends_plot: bool| PlotFlag {
            id,
            ends_plot,
            journal: TalkText {
                strref: 100 + id as u32,
                text: String::new(),
            },
            ..Default::default()
        };
        Plot {
            entries: vec![PlotEntry {
                resref: resref.into(),
                guid: guid.into(),
                flags: vec![flag(0, false), flag(1, false), flag(2, true)],
                ..Default::default()
            }],
        }
    }

    fn listed(plot_ref: &str) -> BoardPlot {
        BoardPlot {
            plot_ref: plot_ref.into(),
            visible_flag: 0,
            accepted_flag: 1,
        }
    }

    /// Board rows are listed in board order, only when their visible or accepted flag is set and no closing flag is.
    #[test]
    fn the_board_lists_the_visible_and_accepted_open_plots_in_board_order() {
        let plots = vec![
            plot("open_visible", GUID_A),
            plot("open_accepted", GUID_B),
            plot("hidden", GUID_C),
        ];
        let mut flags = PlotFlags::default();
        flags.set(GUID_A, 0, true);
        flags.set(GUID_B, 1, true);
        // A closed plot whose visible flag is still set is not listed.
        flags.set(GUID_C, 2, true);
        flags.set(GUID_C, 0, true);
        let board = [
            listed("open_accepted"),
            listed("open_visible"),
            listed("hidden"),
            listed("not_in_the_install"),
        ];
        let rows = select(&board, &plots, &flags);
        let refs: Vec<&str> = rows.iter().map(|r| r.plot_ref.as_str()).collect();
        assert_eq!(refs, ["open_accepted", "open_visible"]);
        assert_eq!(rows[0].guid, GUID_B);
        assert_eq!(rows[1].visible_flag, 0);
        assert_eq!(rows[1].accepted_flag, 1);
    }

    /// The resref is matched without case, as the plot table names it.
    #[test]
    fn a_plot_ref_matches_the_resref_without_case() {
        let plots = vec![plot("lite_chant_red_zombie", GUID_A)];
        let mut flags = PlotFlags::default();
        flags.set(GUID_A, 0, true);
        let rows = select(&[listed("LITE_CHANT_RED_ZOMBIE")], &plots, &flags);
        assert_eq!(rows.len(), 1);
    }

    /// The description is the visible flag's journal text, and the title is kept as the plot's talk reference.
    #[test]
    fn a_row_carries_the_title_and_the_visible_flags_text() {
        let mut p = plot("open_visible", GUID_A);
        p.entries[0].name = TalkText {
            strref: 77,
            text: String::new(),
        };
        p.entries[0].flags[0].journal.text = "Posted.".into();
        let mut flags = PlotFlags::default();
        flags.set(GUID_A, 0, true);
        let rows = select(&[listed("open_visible")], &[p], &flags);
        assert_eq!(rows[0].name.strref, 77);
        assert_eq!(rows[0].description.text, "Posted.");
    }

    /// The real install's board 13 (Redcliffe): its five plots name their flags as the rows do, and board 3 lists its own.
    /// The rows follow the plots' flags: nothing is listed in a new game, and a visible plot is listed once its bit is set.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn board_13_is_the_redcliffe_board_and_its_flags_are_the_chanter_board_and_accepted_bits() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("the install");
        let rm = Arc::new(rm);
        let table = load_table(&rm, BOARD_PLOTS).expect("jobboardplots");
        let boards = load_table(&rm, BOARDS).expect("jobboards");

        let board13 = board_plots(&table, 13);
        assert_eq!(board13.len(), 5, "{board13:?}");
        for row in &board13 {
            assert_eq!(row.visible_flag, 0, "{row:?}");
            assert_eq!(row.accepted_flag, 1, "{row:?}");
        }
        assert!(board13
            .iter()
            .any(|r| r.plot_ref == "lite_chant_red_zombie"));
        assert_eq!(header_strref(&boards, 13), Some(392140));
        let board3 = board_plots(&table, 3);
        assert!(board3.iter().any(|r| r.plot_ref == "lot100pt_bears"
            && r.visible_flag == 3
            && r.accepted_flag == 2));
        assert!(!board3.iter().any(|r| r.plot_ref == "lite_chant_red_zombie"));

        let ty = aurora::filetype::from_extension("plo").expect("plo");
        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        let plot = Plot::parse(&rm.get("plt_lite_chant_red_zombie", ty).expect("the plot"))
            .expect("parses");
        let entry = &plot.entries[0];
        let flag_name = |id: i64| {
            entry
                .flags
                .iter()
                .find(|f| f.id == id)
                .map(|f| f.name.clone())
                .unwrap_or_default()
        };
        assert!(flag_name(0).ends_with("CHANTER_BOARD"), "{}", flag_name(0));
        assert!(flag_name(1).ends_with("ACCEPTED"), "{}", flag_name(1));

        assert!(
            world.chanter_rows(13).is_empty(),
            "no flag is set in a new world"
        );
        world.plot_flags_mut().set(&entry.guid, 0, true);
        let rows = world.chanter_rows(13);
        assert_eq!(
            rows.iter().map(|r| r.plot_ref.as_str()).collect::<Vec<_>>(),
            ["lite_chant_red_zombie"]
        );
        println!("board 13 rows: {rows:?}");
        // The title is the talk text of its strref (the `tools tlk` lookup printed nothing for it).
        assert_eq!(rows[0].name.text, "Skin Deep");
        assert_eq!(world.chanter_header(13), "Chanter's Board - Redcliffe");
    }
}
