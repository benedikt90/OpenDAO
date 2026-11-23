//! Area navigation grids: the `NAVI` struct of an area's ARL environment.
//!
//! Findings from the 158 ARL files of the Dragon Age: Origins install:
//!
//! - ARL top level `3020` (`ARPA`) holds `3110` (`NAVI`). 157 of 158 ARLs have one. The
//!   missing one is `den510c`.
//! - The grid is a horizontal plane in world space. `3090` is the world position of cell
//!   (0, 0) and `3091` the plane normal, which is (0, 0, 1) in every file read. `3088` is the
//!   cell size, 0.5 in every area seen. `3086` and `3087` are the column and row counts.
//!   Cell (c, r) sits at `base + (c + 0.5, r + 0.5) * cell_size` in x and y.
//! - `3092` is one byte per cell, row-major (`row * columns + column`). Across all ARLs the
//!   values are 1 (3.7 million cells), 9 (2.7 million) and 10 (22.0 million). Value 1 is open
//!   floor. Values 9 and 10 are obstacles: 9 lies on the floor next to a static obstacle (within
//!   the agent clearance `3089`, 77 percent of them under a wall of the area's collision), 10 is
//!   void. The exe's planner enters a cell only when its low nibble is below 8 (pass 299, edge test
//!   `0xa455c0`: the cell left is below 9, the cell entered below 8, the height step below 0.5 m), so
//!   both 9 and 10 are walls to it; values 5, 6, 7 and 8 are written at run time (creature and
//!   placeable stamps, `0xa469c0`, `0xa46cc0`) and never occur in the file. Pass 299 removed the
//!   earlier reading, that bit 0 made a 9 walkable.
//! - `3093` is one Sint16 per cell. Values range from -11892 to 3181 and there is no
//!   known unit, so they are kept but not used for path heights.
//! - `3094` is the abstract sector size, 16 cells. `3095` is a list of `SECT` records, one per
//!   sector, with `3115` (region count) and `3116` (offset into `3096`). This is a
//!   hierarchical pathfinding abstraction. It is not decoded here, because the flat grid
//!   is enough for A*.
//! - `3114` (Sint8 per cell) and `3117` (u8 per cell, always 255 in arena2) are light and sound
//!   subset data. Not used.

use aurora::error::format_err;
use aurora::gff4::Gff4;
use aurora::Result;

use crate::physics::{Vec3, Z_AXIS};

const fn tag(id: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*id)
}

const ARL_TYPE: u32 = tag(b"ARL ");

const F_AREA_GRID_PARENT: u32 = 3020;
const F_NAVI: u32 = 3110;
const F_COLUMNS: u32 = 3086;
const F_ROWS: u32 = 3087;
const F_CELL_SIZE: u32 = 3088;
const F_BASE_POSITION: u32 = 3090;
const F_NORMAL: u32 = 3091;
const F_CELL_DATA: u32 = 3092;
const F_CELL_HEIGHT: u32 = 3093;

/// The exe's planner enters a cell only when its low nibble is below this (`0xa455c0`): value 1 is open floor
/// (5, 6, 7 are creature and blocker stamps made at run time), 9 and 10 are obstacles.
pub const CELL_ENTER_LIMIT: u8 = 8;
/// A plain walkable cell.
pub const CELL_OPEN: u8 = 1;
/// An obstacle cell on the floor next to a static obstacle, within the agent clearance. Not enterable.
pub const CELL_NEAR_OBSTACLE: u8 = 9;
/// A blocked cell.
pub const CELL_BLOCKED: u8 = 10;

/// A flat grid of walkable cells on the horizontal plane of an area.
#[derive(Debug, Clone, PartialEq)]
pub struct NavGrid {
    pub columns: usize,
    pub rows: usize,
    /// Edge length of a cell, in world units.
    pub cell_size: f32,
    /// World position of the corner of cell (0, 0).
    pub origin: Vec3,
    /// One value per cell, row-major. See the module docs.
    pub cells: Vec<u8>,
    /// One height per cell, or empty if the grid has none. Unit unknown.
    pub heights: Vec<i16>,
}

impl NavGrid {
    /// Read the grid of an ARL environment. `Ok(None)` if the ARL has no `NAVI` struct.
    pub fn from_arl(arl: &[u8]) -> Result<Option<NavGrid>> {
        let gff = Gff4::parse_with_type(arl, ARL_TYPE)?;
        let top = gff.top_level();
        let Some(parent) = top.get_struct(F_AREA_GRID_PARENT)? else {
            return Ok(None);
        };
        let Some(navi) = parent.get_struct(F_NAVI)? else {
            return Ok(None);
        };

        let columns = usize::try_from(navi.get_sint(F_COLUMNS)?.unwrap_or(0)).unwrap_or(0);
        let rows = usize::try_from(navi.get_sint(F_ROWS)?.unwrap_or(0)).unwrap_or(0);
        let cell_size = navi.get_f32(F_CELL_SIZE)?.unwrap_or(0.0);
        if columns == 0 || rows == 0 || cell_size <= 0.0 {
            return format_err("NAVI: empty grid");
        }

        let normal = navi.get_vector3(F_NORMAL)?.unwrap_or(Z_AXIS);
        if (normal[0].abs() > 1e-3) || (normal[1].abs() > 1e-3) || ((normal[2] - 1.0).abs() > 1e-3)
        {
            return format_err("NAVI: only horizontal grids are supported");
        }

        let count = columns * rows;
        let cells: Vec<u8> = navi
            .get_uint_list(F_CELL_DATA)?
            .unwrap_or_default()
            .into_iter()
            .map(|v| v as u8)
            .collect();
        if cells.len() != count {
            return format_err(format!(
                "NAVI: {} cells for a {columns}x{rows} grid",
                cells.len()
            ));
        }

        let heights: Vec<i16> = navi
            .get_sint_list(F_CELL_HEIGHT)?
            .unwrap_or_default()
            .into_iter()
            .map(|v| v as i16)
            .collect();
        let heights = if heights.len() == count {
            heights
        } else {
            Vec::new()
        };

        Ok(Some(NavGrid {
            columns,
            rows,
            cell_size,
            origin: navi.get_vector3(F_BASE_POSITION)?.unwrap_or([0.0; 3]),
            cells,
            heights,
        }))
    }

    /// Build a grid from its cell values, for tests and synthetic areas.
    pub fn from_cells(
        columns: usize,
        rows: usize,
        cell_size: f32,
        origin: Vec3,
        cells: Vec<u8>,
    ) -> NavGrid {
        assert_eq!(cells.len(), columns * rows, "one value per cell");
        NavGrid {
            columns,
            rows,
            cell_size,
            origin,
            cells,
            heights: Vec::new(),
        }
    }

    /// Whether the planner may enter cell (`column`, `row`): its low nibble is below [`CELL_ENTER_LIMIT`]
    /// (the exe's rule, `0xa455c0`). Values 9 and 10 are not enterable. Out of range cells are not.
    pub fn is_walkable_cell(&self, column: usize, row: usize) -> bool {
        if column >= self.columns || row >= self.rows {
            return false;
        }
        self.cells[row * self.columns + column] & 0xf < CELL_ENTER_LIMIT
    }

    /// The cell containing a point, or `None` if the point is off the grid.
    pub fn cell_at(&self, point: Vec3) -> Option<(usize, usize)> {
        let u = (point[0] - self.origin[0]) / self.cell_size;
        let v = (point[1] - self.origin[1]) / self.cell_size;
        if u < 0.0 || v < 0.0 {
            return None;
        }
        let (column, row) = (u as usize, v as usize);
        (column < self.columns && row < self.rows).then_some((column, row))
    }

    /// Center of a cell, at the grid's base height.
    pub fn cell_center(&self, column: usize, row: usize) -> Vec3 {
        [
            self.origin[0] + (column as f32 + 0.5) * self.cell_size,
            self.origin[1] + (row as f32 + 0.5) * self.cell_size,
            self.origin[2],
        ]
    }

    /// Number of walkable cells.
    pub fn walkable_count(&self) -> usize {
        self.cells
            .iter()
            .filter(|&&v| v & 0xf < CELL_ENTER_LIMIT)
            .count()
    }

    /// Bounds of the grid in x and y: `[min_x, min_y, max_x, max_y]`.
    pub fn bounds_xy(&self) -> [f32; 4] {
        let w = self.columns as f32 * self.cell_size;
        let h = self.rows as f32 * self.cell_size;
        [
            self.origin[0],
            self.origin[1],
            self.origin[0] + w,
            self.origin[1] + h,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_lookup() {
        let grid = NavGrid::from_cells(3, 2, 0.5, [10.0, 20.0, 0.0], vec![1, 10, 9, 1, 1, 10]);
        assert_eq!(grid.cell_at([10.0, 20.0, 5.0]), Some((0, 0)));
        assert_eq!(grid.cell_at([10.6, 20.6, 0.0]), Some((1, 1)));
        assert_eq!(grid.cell_at([9.9, 20.0, 0.0]), None);
        assert_eq!(grid.cell_at([11.5, 20.0, 0.0]), None);
        assert!(
            !grid.is_walkable_cell(2, 0),
            "value 9 is an obstacle (exe 0xa455c0)"
        );
        assert!(!grid.is_walkable_cell(1, 0), "value 10 is blocked");
        assert_eq!(grid.walkable_count(), 3);
        assert_eq!(grid.cell_center(1, 0), [10.75, 20.25, 0.0]);
    }
}
