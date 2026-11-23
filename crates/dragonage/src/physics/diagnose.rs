//! Why a walk has no route (pass 254): the planner's reason for a goal it cannot reach, found by flooding the
//! grid with fewer and fewer of the planner's rules, until the goal is reached. The rule that had to go is the
//! cause. Used by the failed-walk log (`DAO_ROUTE_LOG`) and by the path census (`World::path_census`).

use super::{NavMesh, Vec3};
use nwscript::ObjectId;

/// What keeps a goal out of reach of a start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unreachable {
    /// The goal is off the grid, or on a cell the NAVI does not allow to walk on.
    GoalNotWalkable,
    /// The goal is on a cell a static wall (a PHY shape or a steep surface) makes solid.
    GoalInWall,
    /// The goal is under the box of a blocking placeable (the ids).
    GoalUnderPlaceable(Vec<ObjectId>),
    /// The goal is on the grid and free, but blocking placeables shut the way (the ids that touch the
    /// reachable side), and without them it is reachable.
    Placeables(Vec<ObjectId>),
    /// Without the placeables a ledge (a floor step the walker cannot take) is the only thing in the way.
    HeightStep,
    /// Only the static walls of the area are in the way (the planner's wall rule).
    StaticWall,
    /// The goal is on a part of the NAVI grid with no walkable link to the start.
    Disconnected,
}

/// A floor step the planner stops at: the cell it reaches, the cell beyond, and the rise in metres.
pub type LedgeEdge = ((usize, usize), (usize, usize), f32);

impl NavMesh {
    /// The cell a route from `start` begins in (as [`NavMesh::find_route`] picks it).
    fn route_start(&self, start: Vec3) -> Option<(usize, usize)> {
        match self.grid.cell_at(start) {
            Some((c, r)) if self.grid.is_walkable_cell(c, r) => Some((c, r)),
            _ => self.nearest_clear(start, &[]),
        }
    }

    /// The cells reachable from `from` over cells that `pass` allows, 8-connected, a diagonal not cutting the
    /// corner of a cell `pass` refuses; with `steps`, also only by steps the walker can take.
    pub(super) fn flood(
        &self,
        from: (usize, usize),
        pass: impl Fn(usize, usize) -> bool,
        steps: bool,
    ) -> Vec<bool> {
        let (cols, rows) = (self.grid.columns, self.grid.rows);
        let mut seen = vec![false; cols * rows];
        seen[from.1 * cols + from.0] = true;
        let mut stack = vec![from];
        while let Some((c, r)) = stack.pop() {
            for dr in -1isize..=1 {
                for dc in -1isize..=1 {
                    if dc == 0 && dr == 0 {
                        continue;
                    }
                    let (nc, nr) = (c as isize + dc, r as isize + dr);
                    if nc < 0 || nr < 0 || nc as usize >= cols || nr as usize >= rows {
                        continue;
                    }
                    let (nc, nr) = (nc as usize, nr as usize);
                    let i = nr * cols + nc;
                    if seen[i] || !pass(nc, nr) {
                        continue;
                    }
                    if dc != 0 && dr != 0 && (!pass(c, nr) || !pass(nc, r)) {
                        continue;
                    }
                    if steps && !self.step_ok((c, r), (nc, nr)) {
                        continue;
                    }
                    seen[i] = true;
                    stack.push((nc, nr));
                }
            }
        }
        seen
    }

    /// The cells the planner can reach from `start` (the cell it begins in included), with the rules it plans by.
    pub fn planner_reach(&self, start: Vec3) -> Option<Vec<bool>> {
        let from = self.route_start(start)?;
        Some(self.flood(from, |c, r| self.planner_ok(c, r), true))
    }

    /// Why the planner cannot take a walker at `start` to `goal`, or `None` when it can. The goal is judged by the
    /// cell it lies in (the planner's goal cell).
    pub fn why_unreachable(&self, start: Vec3, goal: Vec3) -> Option<Unreachable> {
        let from = self.route_start(start)?;
        let g = &self.grid;
        let Some((gc, gr)) = g.cell_at(goal) else {
            return Some(Unreachable::GoalNotWalkable);
        };
        let gi = gr * g.columns + gc;
        if !g.is_walkable_cell(gc, gr) {
            return Some(Unreachable::GoalNotWalkable);
        }
        if self.walls[gi] {
            return Some(Unreachable::GoalInWall);
        }
        if self.cover[gi] != self.door_cover[gi] {
            let ids = self
                .placeables
                .iter()
                .filter(|(id, cells)| cells.contains(&gi) && !self.doors.contains(id))
                .map(|(id, _)| *id)
                .collect();
            return Some(Unreachable::GoalUnderPlaceable(ids));
        }
        let planner = self.flood(from, |c, r| self.planner_ok(c, r), true);
        if planner[gi] {
            return None;
        }
        let walls_only =
            |c: usize, r: usize| g.is_walkable_cell(c, r) && !self.walls[r * g.columns + c];
        let no_cover = self.flood(from, walls_only, true);
        if no_cover[gi] {
            return Some(Unreachable::Placeables(
                self.boundary_placeables(&planner, &no_cover),
            ));
        }
        if self.flood(from, walls_only, false)[gi] {
            return Some(Unreachable::HeightStep);
        }
        if self.flood(from, |c, r| g.is_walkable_cell(c, r), false)[gi] {
            return Some(Unreachable::StaticWall);
        }
        Some(Unreachable::Disconnected)
    }

    /// The grid edges where the reach of `start` ends at a floor step: a cell the planner reaches next to a cell
    /// the walker could stand on, where the height difference is [`super::EDGE_STEP`] (half a metre) or more,
    /// up or down. At most `max`, as (reached cell, other cell, rise in metres).
    pub fn ledge_edges(&self, start: Vec3, max: usize, max_rise: f32) -> Vec<LedgeEdge> {
        let Some(reach) = self.planner_reach(start) else {
            return Vec::new();
        };
        let (cols, rows) = (self.grid.columns, self.grid.rows);
        let mut out = Vec::new();
        for i in (0..cols * rows).filter(|&i| reach[i]) {
            let (c, r) = (i % cols, i / cols);
            for (dc, dr) in [(1isize, 0isize), (-1, 0), (0, 1), (0, -1)] {
                let (nc, nr) = (c as isize + dc, r as isize + dr);
                if nc < 0 || nr < 0 || nc as usize >= cols || nr as usize >= rows {
                    continue;
                }
                let (nc, nr) = (nc as usize, nr as usize);
                if reach[nr * cols + nc]
                    || !self.planner_ok(nc, nr)
                    || self.step_ok((c, r), (nc, nr))
                {
                    continue;
                }
                let h = |c: usize, r: usize| f32::from(self.grid.heights[r * cols + c]);
                let rise = (h(nc, nr) - h(c, r)) * super::NAVI_HEIGHT_UNIT;
                if rise.abs() > max_rise {
                    continue;
                }
                out.push(((c, r), (nc, nr), rise));
                if out.len() >= max {
                    return out;
                }
            }
        }
        out
    }

    /// The blocking placeables with a cell next to the planner's reach and a cell next to ground that only the
    /// no-placeable flood reaches: the ones shutting the way.
    fn boundary_placeables(&self, planner: &[bool], no_cover: &[bool]) -> Vec<ObjectId> {
        let (cols, rows) = (self.grid.columns, self.grid.rows);
        let near = |i: usize, want: &dyn Fn(usize) -> bool| {
            let (c, r) = ((i % cols) as isize, (i / cols) as isize);
            (-1isize..=1).any(|dr| {
                (-1isize..=1).any(|dc| {
                    let (nc, nr) = (c + dc, r + dr);
                    nc >= 0
                        && nr >= 0
                        && (nc as usize) < cols
                        && (nr as usize) < rows
                        && want(nr as usize * cols + nc as usize)
                })
            })
        };
        let mut ids: Vec<ObjectId> = self
            .placeables
            .iter()
            .filter(|(id, cells)| {
                !self.doors.contains(id)
                    && cells.iter().any(|&i| near(i, &|j| planner[j]))
                    && cells
                        .iter()
                        .any(|&i| near(i, &|j| no_cover[j] && !planner[j] && self.cover[j] == 0))
            })
            .map(|(id, _)| *id)
            .collect();
        ids.sort_by_key(|id| id.0);
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::{Collision, NavGrid};

    fn mesh(cols: usize, rows: usize, blocked: &[(usize, usize)]) -> NavMesh {
        let mut cells = vec![1u8; cols * rows];
        for &(c, r) in blocked {
            cells[r * cols + c] = 10;
        }
        NavMesh::from_parts(
            NavGrid::from_cells(cols, rows, 1.0, [0.0; 3], cells),
            Collision::default(),
        )
    }

    /// A wall of blocked NAVI cells across a 10 by 10 grid splits it in two: no link on the grid at all.
    #[test]
    fn a_navi_wall_across_the_grid_is_a_disconnect() {
        let wall: Vec<_> = (0..10).map(|r| (5, r)).collect();
        let nav = mesh(10, 10, &wall);
        assert_eq!(
            nav.why_unreachable([1.5, 4.5, 0.0], [8.5, 4.5, 0.0]),
            Some(Unreachable::Disconnected)
        );
        assert_eq!(nav.why_unreachable([1.5, 4.5, 0.0], [3.5, 4.5, 0.0]), None);
    }

    /// A blocking placeable across the grid is named as the cause, and a goal under it is a goal under a placeable.
    #[test]
    fn a_placeable_across_the_grid_is_named() {
        let mut nav = mesh(10, 10, &[]);
        let id = ObjectId(77);
        nav.set_placeable(id, [5.0, 0.0, 0.0], [6.0, 10.0, 2.0], true, false, false);
        assert_eq!(
            nav.why_unreachable([1.5, 4.5, 0.0], [8.5, 4.5, 0.0]),
            Some(Unreachable::Placeables(vec![id]))
        );
        assert_eq!(
            nav.why_unreachable([1.5, 4.5, 0.0], [5.5, 4.5, 0.0]),
            Some(Unreachable::GoalUnderPlaceable(vec![id]))
        );
        nav.set_placeable(id, [5.0, 0.0, 0.0], [6.0, 10.0, 2.0], false, false, false);
        assert_eq!(nav.why_unreachable([1.5, 4.5, 0.0], [8.5, 4.5, 0.0]), None);
    }
}
