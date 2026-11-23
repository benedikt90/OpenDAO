//! Pathing diagnostics (pass 254): the reason a walk failed (`DAO_ROUTE_LOG`), and the path census, which plans
//! walks from one start to random walkable points of the current area and counts what fails and why.

use super::{advance_along, dist2, quantize, Follow, Goal, RepeatLimiter, Run, MAX_REPLANS};
use crate::physics::{Unreachable, Vec3};
use crate::world::{object_type, Object, World};
use nwscript::ObjectId;

/// What one census goal came to.
#[derive(Debug, Clone, PartialEq)]
pub enum CensusOutcome {
    /// The planner's route reaches the goal and the walker follows it to the end.
    Ok,
    /// The planner has no route (its reason, with the tags of the placeables it names).
    NoRoute(String),
    /// The route runs through a closed door that the walker would use (the walk goes on once it is open).
    ThroughDoor,
    /// The planner's route is not walkable: the walker is blocked at this cell.
    WalkerBlocked((usize, usize), String),
}

/// One goal of the census.
#[derive(Debug, Clone, PartialEq)]
pub struct CensusRow {
    pub goal: Vec3,
    pub outcome: CensusOutcome,
}

/// A small deterministic generator (xorshift64*), so a census with a seed is the same census.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

impl World {
    /// The tag of `id`, or its id when it has none.
    fn tag_or_id(&self, id: ObjectId) -> String {
        match self.object(id) {
            Some(o) if !o.tag.is_empty() => format!("{} ({})", o.tag, id.0),
            _ => format!("{}", id.0),
        }
    }

    /// The reason of an [`Unreachable`], in words, with the tags of the placeables it names.
    pub(crate) fn describe_unreachable(&self, why: &Unreachable) -> String {
        let tags = |ids: &[ObjectId]| {
            ids.iter()
                .map(|&id| {
                    let door = self
                        .actions
                        .placeable_boxes
                        .get(&id)
                        .is_some_and(|b| b.3 && !self.door_openable(id));
                    format!(
                        "{}{}",
                        self.tag_or_id(id),
                        if door { " [locked door]" } else { "" }
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        match why {
            Unreachable::GoalNotWalkable => {
                "the goal is off the NAVI grid or on a blocked cell".into()
            }
            Unreachable::GoalInWall => "the goal is inside a static wall".into(),
            Unreachable::GoalUnderPlaceable(ids) => {
                format!("the goal is under placeable(s) {}", tags(ids))
            }
            Unreachable::Placeables(ids) => format!("placeable(s) shut the way: {}", tags(ids)),
            Unreachable::HeightStep => {
                "a ledge (a floor step the walker cannot take) is in the way".into()
            }
            Unreachable::StaticWall => "static walls of the area are in the way".into(),
            Unreachable::Disconnected => "no walkable link on the NAVI grid".into(),
        }
    }

    /// `DAO_ROUTE_LOG`: why walker `id`'s walk failed, one block of lines starting `[walk-fail]`: the kind of
    /// failure, where the walker stands and where it was going, the planner's reason for the goal, the placeable
    /// boxes and the creatures (living or dead) near the walker and near the goal.
    pub(super) fn log_walk_failure(&mut self, id: ObjectId, run: &Run, goals: &[Goal]) {
        let Some(me) = self.object(id).map(|o| o.position) else {
            return;
        };
        let owner = self.tag_or_id(id);
        let Some(goal) = goals.get(run.goal) else {
            eprintln!(
                "[walk-fail] {owner} at {me:?}: no goal {} of {}",
                run.goal,
                goals.len()
            );
            return;
        };
        let point = self.goal_point(me, goal);
        let kind = if point.is_none() {
            "the goal object is gone"
        } else if run.partial {
            "partial route: the planner has no route to the goal"
        } else if run.replans > MAX_REPLANS {
            "blocked: the walker met an obstacle on every replan"
        } else {
            "the planner found no cell to start from"
        };
        // The same failure again (a follower re-ordered to a place it cannot reach) is written at the 1st, 2nd, 4th
        // ... time only, with its count: the block below floods the whole grid and filled a disk (pass 299).
        let key = format!(
            "{owner} {kind} {:?} {:?}",
            point.map(quantize),
            quantize(me)
        );
        let Some(times) = self.actions.walk_fail_log.should_log(&key) else {
            return;
        };
        eprintln!(
            "[walk-fail] {owner} at ({:.1},{:.1},{:.1}): {kind}; goal {goal:?} point {:?}; replans {}, avoided cells {}{}",
            me[0],
            me[1],
            me[2],
            point.map(|p| [p[0], p[1], p[2]]),
            run.replans,
            run.avoid.len(),
            RepeatLimiter::suffix(times)
        );
        let Some(point) = point else {
            return;
        };
        self.ensure_navmesh();
        let area = self.current_area();
        let reason = self
            .actions
            .navmesh_for(area)
            .and_then(|nav| nav.why_unreachable(me, point))
            .map(|why| self.describe_unreachable(&why));
        match reason {
            Some(text) => eprintln!("[walk-fail]   planner: {text}"),
            None => {
                eprintln!("[walk-fail]   planner: the goal is reachable by the planner from here")
            }
        }
        // A goal nobody can stand on is planned to the cell beside it (`NavMesh::find_route`): say why that one is
        // out of reach, which is the reason that counts.
        let beside = self
            .actions
            .navmesh_for(area)
            .and_then(|nav| nav.snapped_goal(point))
            .and_then(|p| {
                let nav = self.actions.navmesh_for(area)?;
                Some((p, nav.why_unreachable(me, p)?))
            })
            .map(|(p, why)| (p, self.describe_unreachable(&why)));
        if let Some((p, text)) = beside {
            eprintln!(
                "[walk-fail]   planner, to the cell beside the goal ({:.1},{:.1}): {text}",
                p[0], p[1]
            );
        }
        if let Some(nav) = self.actions.navmesh_for(area) {
            let cells = |p: Vec3| {
                nav.grid().cell_at(p).map(|(c, r)| {
                    let i = r * nav.grid().columns + c;
                    (
                        c,
                        r,
                        nav.grid().cells[i],
                        nav.grid().heights.get(i).copied(),
                    )
                })
            };
            eprintln!(
                "[walk-fail]   cells: walker {:?} goal {:?} (column, row, NAVI value, height units)",
                cells(me),
                cells(point)
            );
        }
        // Placeable boxes within 3 m (planar) of the walker or the goal.
        let near_box = |min: Vec3, max: Vec3, p: Vec3| {
            let dx = (min[0] - p[0]).max(p[0] - max[0]).max(0.0);
            let dy = (min[1] - p[1]).max(p[1] - max[1]).max(0.0);
            dx.hypot(dy) <= 3.0
        };
        let mut boxes: Vec<_> = self
            .actions
            .placeable_boxes
            .iter()
            .filter(|(_, (min, max, ..))| near_box(*min, *max, me) || near_box(*min, *max, point))
            .map(|(&b, (_, _, blocking, door, _))| (b, *blocking, *door))
            .collect();
        boxes.sort_by_key(|(b, ..)| b.0);
        for (b, blocking, door) in boxes {
            let active = self.object(b).is_some_and(|o| o.active);
            let state = self.object(b).and_then(|o| o.overrides.placeable_state);
            eprintln!(
                "[walk-fail]   box {} blocking {blocking} active {active} door {door} openable {} state {state:?}",
                self.tag_or_id(b),
                self.door_openable(b)
            );
        }
        // Creatures within 2 m of the walker or the goal.
        for other in self.area_instances() {
            if other == id {
                continue;
            }
            let Some(o) = self.object(other) else {
                continue;
            };
            if o.object_type & object_type::CREATURE == 0 {
                continue;
            }
            if dist2(o.position, me).min(dist2(o.position, point)) <= 2.0 {
                eprintln!(
                    "[walk-fail]   creature {} at ({:.1},{:.1}) dead {}",
                    self.tag_or_id(other),
                    o.position[0],
                    o.position[1],
                    self.is_dead(other)
                );
            }
        }
    }

    /// The path census (HARNESS): `goals` random walkable points of the current area, planned from `start`, and
    /// for each whether the planner reaches it and the walker can follow the route (a walker blocked on a route
    /// the planner called clear is a disagreement of the two). A goal the planner cannot reach is explained
    /// (see [`crate::physics::NavMesh::why_unreachable`]). Nothing in the world changes: the walker is a copy.
    pub fn path_census(&mut self, start: Vec3, goals: usize, seed: u64) -> Vec<CensusRow> {
        self.ensure_navmesh();
        let area = self.current_area();
        let Some(nav) = self.actions.navmesh_for(area) else {
            return Vec::new();
        };
        let grid = nav.grid();
        // The goals are cells a walker may stand on: walkable on the NAVI and not solid (a click on a wall is no census case).
        let free: Vec<(usize, usize)> = (0..grid.rows)
            .flat_map(|r| (0..grid.columns).map(move |c| (c, r)))
            .filter(|&(c, r)| nav.is_walkable(grid.cell_center(c, r)))
            .collect();
        if free.is_empty() {
            return Vec::new();
        }
        if let Some(reach) = nav.planner_reach(start) {
            let n = reach.iter().filter(|&&b| b).count();
            let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
            for (i, _) in reach.iter().enumerate().filter(|(_, &r)| r) {
                let p = grid.cell_center(i % grid.columns, i / grid.columns);
                b = [
                    b[0].min(p[0]),
                    b[1].min(p[1]),
                    b[2].max(p[0]),
                    b[3].max(p[1]),
                ];
            }
            eprintln!(
                "[census] start ({:.1},{:.1},{:.1}) reaches {n} of {} walkable cells, x {:.0}..{:.0} y {:.0}..{:.0}",
                start[0],
                start[1],
                start[2],
                grid.walkable_count(),
                b[0],
                b[2],
                b[1],
                b[3]
            );
        }
        // The floor steps between neighbouring cells a walker may stand on (4-neighbours), by size in metres.
        let (cols, rows_n) = (grid.columns, grid.rows);
        let mut buckets = [0usize; 8];
        let limits = [0.25f32, 0.5, 0.75, 1.0, 1.5, 2.0, 4.0, f32::MAX];
        for r in 0..rows_n {
            for c in 0..cols {
                if !nav.is_walkable(grid.cell_center(c, r)) {
                    continue;
                }
                for (nc, nr) in [(c + 1, r), (c, r + 1)] {
                    if nc >= cols || nr >= rows_n || !nav.is_walkable(grid.cell_center(nc, nr)) {
                        continue;
                    }
                    let h = |c: usize, r: usize| {
                        f32::from(grid.heights.get(r * cols + c).copied().unwrap_or(0))
                    };
                    let rise = (h(nc, nr) - h(c, r)).abs() * crate::physics::NAVI_HEIGHT_UNIT;
                    let k = limits.iter().position(|&l| rise <= l).unwrap_or(7);
                    buckets[k] += 1;
                }
            }
        }
        eprintln!(
            "[census-steps] neighbour floor steps <=0.25 {} <=0.5 {} <=0.75 {} <=1 {} <=1.5 {} <=2 {} <=4 {} more {}",
            buckets[0],
            buckets[1],
            buckets[2],
            buckets[3],
            buckets[4],
            buckets[5],
            buckets[6],
            buckets[7]
        );
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut rows = Vec::new();
        let mut explained: Vec<(usize, Unreachable)> = Vec::new();
        for _ in 0..goals {
            let (c, r) = free[(rng.next() % free.len() as u64) as usize];
            let centre = grid.cell_center(c, r);
            let goal = [centre[0], centre[1], start[2]];
            let route = nav.find_route(start, goal, &[]);
            let outcome = match route {
                Some(route) if route.reached => {
                    let mut walker = Object::new(object_type::CREATURE, "census");
                    walker.position = start;
                    let mut next = 1;
                    let mut steps = 0;
                    let mut blocked: Option<((usize, usize), String)> = None;
                    let mut through_door = false;
                    while next < route.points.len() {
                        steps += 1;
                        if steps > 2_000_000 {
                            blocked = Some(((c, r), String::from("does not end")));
                            break;
                        }
                        if let Follow::Blocked { cell, .. } = advance_along(
                            &mut walker,
                            Some(nav),
                            &route.points,
                            &mut next,
                            0.07,
                            &[],
                        ) {
                            if cell.is_some_and(|c| nav.door_at(c).is_some()) {
                                through_door = true;
                                break;
                            }
                            let target = route.points[next];
                            let here = walker.position;
                            let floor_to = nav.collision().floor_height(
                                target[0],
                                target[1],
                                here[2] + crate::physics::STEP_UP,
                            );
                            let detail = format!(
                                "walker ({:.2},{:.2},{:.2}) toward ({:.2},{:.2}) walkable {} solid {} floor_at_target {:?}",
                                here[0],
                                here[1],
                                here[2],
                                target[0],
                                target[1],
                                nav.is_walkable(target),
                                nav.inside_solid(target),
                                floor_to
                            );
                            blocked = Some((cell.unwrap_or((c, r)), detail));
                            break;
                        }
                    }
                    match blocked {
                        None if through_door => CensusOutcome::ThroughDoor,
                        None => CensusOutcome::Ok,
                        Some((cell, detail)) => CensusOutcome::WalkerBlocked(cell, detail),
                    }
                }
                _ => {
                    let why = nav
                        .why_unreachable(start, goal)
                        .unwrap_or(Unreachable::Disconnected);
                    if why == Unreachable::HeightStep {
                        for (a, b, rise) in nav.ledge_edges(start, 4, 6.0) {
                            eprintln!(
                                "[ledge] goal ({:.1},{:.1}): reach edge {a:?} to {b:?} rise {rise:.2} m, at ({:.1},{:.1})",
                                goal[0],
                                goal[1],
                                grid.cell_center(a.0, a.1)[0],
                                grid.cell_center(a.0, a.1)[1]
                            );
                        }
                    }
                    if why == Unreachable::StaticWall && std::env::var_os("DAO_ROUTE_LOG").is_some()
                    {
                        eprintln!(
                            "[census-wall] goal ({:.1},{:.1})\n{}",
                            goal[0],
                            goal[1],
                            nav.describe_region(goal, 14)
                        );
                    }
                    explained.push((rows.len(), why));
                    CensusOutcome::NoRoute(String::new())
                }
            };
            rows.push(CensusRow { goal, outcome });
        }
        for (index, why) in explained {
            rows[index].outcome = CensusOutcome::NoRoute(self.describe_unreachable(&why));
        }
        rows
    }
}
