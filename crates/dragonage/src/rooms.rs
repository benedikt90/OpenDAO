//! Party room visibility and the persistent SAVEGAME_AREA_ROOMS_VIEWED (16018).
use std::collections::{BTreeMap, BTreeSet};

use aurora::{
    filetype,
    gff4::{FieldType, Gff4},
    gff4_write::{Record, Value},
    resman::ResMan,
};
use nwscript::ObjectId;

use crate::{area::Area, placeable_state::StateTable, world::World};

const ROOMS_VIEWED: u32 = 16018;

#[derive(Default)]
struct Room {
    visible: Vec<i32>,
    links: Vec<i32>,
}

struct Portal {
    object: ObjectId,
    pair: (i32, i32),
    blocked_states: Vec<i32>,
}

fn pair(a: i32, b: i32) -> (i32, i32) {
    (a.min(b), a.max(b))
}

#[derive(Default)]
pub(crate) struct RoomVisibility {
    area: String,
    rooms: BTreeMap<i32, Room>,
    portals: Vec<Portal>,
    viewed: BTreeMap<String, Vec<i32>>,
    current: Vec<i32>,
    positions: Vec<[f32; 3]>,
    occupied: Vec<i32>,
    blocked: BTreeSet<(i32, i32)>,
}

impl Room {
    fn load(rm: &ResMan, file: &str) -> Self {
        let layout = filetype::from_extension("rml")
            .and_then(|ty| rm.get(file, ty).ok())
            .and_then(|bytes| Gff4::parse(bytes).ok());
        // 0x5d3b0a and 0x5d3bbe read ordered arrays from the room layout.
        let ids = |field| {
            layout
                .as_ref()
                .and_then(|g| g.top_level().get_sint_list(field).ok().flatten())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|n| i32::try_from(n).ok())
                .collect()
        };
        Room {
            visible: ids(3047),
            links: ids(3099),
        }
    }
}

impl RoomVisibility {
    // Prefer open routes, even when the direct doorway is closed. An acoustic
    // path may go around a corner outside the visual portal's sight set.
    fn path(&self, x: i32, y: i32) -> (f32, f32) {
        if x == y || !self.rooms.contains_key(&x) || !self.rooms.contains_key(&y) {
            return (1., 0.);
        }
        let mut queue = std::collections::BinaryHeap::from([(0i32, x)]);
        let mut seen = BTreeSet::new();
        while let Some((score, id)) = queue.pop() {
            if !seen.insert(id) {
                continue;
            }
            if id == y {
                let cost = -score as f32;
                return (0.91f32.powf(cost), (0.095 * cost).min(0.94));
            }
            if score <= -25 {
                continue;
            }
            if let Some(room) = self.rooms.get(&id) {
                for &next in &room.links {
                    if !seen.contains(&next) {
                        let cost = if self.blocked.contains(&pair(id, next)) {
                            9
                        } else {
                            1
                        };
                        queue.push((score - cost, next));
                    }
                }
            }
        }
        (0.18, 0.95)
    }

    fn restored(record: Option<&Record>) -> Vec<i32> {
        match record.and_then(|r| r.get(ROOMS_VIEWED)) {
            Some(Value::List(FieldType::Sint32, entries)) => entries
                .iter()
                .filter_map(|v| {
                    if let Value::Sint32(room) = v {
                        Some(*room)
                    } else {
                        None
                    }
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn write(&self, record: &mut Record, name: &str) {
        if let Some(viewed) = self.viewed.get(name) {
            record.set(
                ROOMS_VIEWED,
                Value::List(
                    FieldType::Sint32,
                    viewed.iter().copied().map(Value::Sint32).collect(),
                ),
            );
        }
    }

    /// 0x687ec0 accepts an authored view to a destination without connectivity;
    /// otherwise 0x686a70 walks connected rooms visible from the source. A portal
    /// with several placeables is open when at least one of them permits sight.
    fn can_see(&self, source: i32, dest: i32) -> bool {
        let Some(room) = self.rooms.get(&source) else {
            return false;
        };
        let Some(target) = self.rooms.get(&dest) else {
            return false;
        };
        if target.links.is_empty() {
            return room.visible.contains(&dest);
        }
        let mut pending = vec![source];
        let mut seen = BTreeSet::from([source]);
        while let Some(at) = pending.pop() {
            for &next in &self.rooms[&at].links {
                if self.blocked.contains(&pair(at, next)) {
                    continue;
                }
                if next == dest {
                    return true;
                }
                if room.visible.contains(&next)
                    && self.rooms.contains_key(&next)
                    && seen.insert(next)
                {
                    pending.push(next);
                }
            }
        }
        false
    }

    fn update(&mut self, occupied: Vec<i32>, blocked: BTreeSet<(i32, i32)>) {
        if self.occupied == occupied && self.blocked == blocked {
            return;
        }
        self.occupied = occupied;
        self.blocked = blocked;
        self.current.clear();
        for &source in &self.occupied {
            let Some(room) = self.rooms.get(&source) else {
                continue;
            };
            if !self.current.contains(&source) {
                self.current.push(source);
            }
            for &dest in &room.visible {
                if !self.current.contains(&dest) && self.can_see(source, dest) {
                    self.current.push(dest);
                }
            }
        }
        let viewed = self.viewed.entry(self.area.clone()).or_default();
        for &room in &self.current {
            if !viewed.contains(&room) {
                viewed.push(room);
            }
        }
    }
}

impl World {
    pub(crate) fn enter_room_layout(&mut self, area: &Area) {
        let saved = self
            .loaded
            .tree
            .as_ref()
            .and_then(|root| crate::save_session::current_area_entry(root, &area.resref));
        let state = &mut self.room_visibility;
        state
            .viewed
            .entry(area.resref.clone())
            .or_insert_with(|| RoomVisibility::restored(saved));
        state.area.clone_from(&area.resref);
        state.rooms = area
            .rooms
            .iter()
            .filter_map(|room| {
                let id = i32::try_from(room.id).ok().filter(|id| *id >= 0)?;
                Some((id, Room::load(&self.resources, &room.file)))
            })
            .collect();
        state.portals.clear();
        state.positions.clear();
        state.occupied.clear();
        state.current.clear();
        state.blocked.clear();
    }

    pub(crate) fn register_room_portal(&mut self, id: ObjectId, a: i32, b: i32) {
        let table = crate::script::funcs_query::placeable_controller(self, id)
            .and_then(|name| StateTable::load(&self.resources, &name));
        let blocked_states = table.map_or_else(Vec::new, |states| {
            (0..states.row_count())
                .filter(|s| states.blocks_visibility(*s))
                .collect()
        });
        self.room_visibility.portals.push(Portal {
            object: id,
            pair: pair(a, b),
            blocked_states,
        });
    }

    pub(crate) fn restore_viewed_rooms(&mut self) {
        let state = &mut self.room_visibility;
        state.viewed.clear();
        let saved = self
            .loaded
            .tree
            .as_ref()
            .and_then(|root| crate::save_session::current_area_entry(root, &state.area));
        state
            .viewed
            .insert(state.area.clone(), RoomVisibility::restored(saved));
        state.positions.clear();
        state.occupied.clear();
        state.current.clear();
        state.blocked.clear();
    }

    pub(crate) fn update_room_visibility(&mut self) {
        if self.room_visibility.rooms.is_empty() || self.current_area.is_none() {
            return;
        }
        let positions: Vec<_> = self
            .party()
            .into_iter()
            .filter_map(|id| self.object(id).map(|o| o.position))
            .collect();
        let occupied = if positions == self.room_visibility.positions {
            self.room_visibility.occupied.clone()
        } else {
            let mut occupied = Vec::new();
            if let Some(collision) = self.area_collision() {
                for &position in &positions {
                    // 0x695d70 samples the creature's head height. 0x6a1b5c
                    // uses 1.75 m without a model head transform.
                    let p = [position[0], position[1], position[2] + 1.75];
                    if let Some(room) = collision.room_below(p) {
                        if !occupied.contains(&room) {
                            occupied.push(room);
                        }
                    }
                }
            }
            self.room_visibility.positions = positions;
            occupied
        };
        let mut portals = BTreeMap::new();
        for door in &self.room_visibility.portals {
            if let Some(o) = self.object(door.object) {
                let closed = o.active
                    && door
                        .blocked_states
                        .contains(&o.overrides.placeable_state.unwrap_or(0));
                *portals.entry(door.pair).or_insert(true) &= closed;
            }
        }
        let blocked = portals
            .into_iter()
            .filter_map(|(pair, closed)| closed.then_some(pair))
            .collect();
        self.room_visibility.update(occupied, blocked);
    }

    /// Gain and high-frequency loss along the least obstructed room path.
    pub fn sound_path(&self, a: [f32; 3], b: [f32; 3]) -> (f32, f32) {
        let Some(c) = self.loaded_area_collision() else {
            return (1., 0.);
        };
        let (Some(x), Some(y)) = (c.room_below(a), c.room_below(b)) else {
            return (1., 0.);
        };
        self.room_visibility.path(x, y)
    }

    /// Current and historically viewed room IDs in their original discovery order.
    pub fn area_rooms(&self) -> (&[i32], &[i32]) {
        let state = &self.room_visibility;
        (
            &state.current,
            state.viewed.get(&state.area).map_or(&[], Vec::as_slice),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_follows_open_detours_and_muffles_closed_doors() {
        let mut r = RoomVisibility::default();
        for (id, links) in [(1, vec![2, 3]), (2, vec![]), (3, vec![2])] {
            r.rooms.insert(
                id,
                Room {
                    links,
                    ..Default::default()
                },
            );
        }
        assert_eq!(r.path(1, 1), (1., 0.));
        let open = r.path(1, 2);
        r.blocked.insert((1, 2));
        let detour = r.path(1, 2);
        r.blocked.insert((1, 3));
        let shut = r.path(1, 2);
        assert!(shut.0 < detour.0 && detour.0 < open.0 && shut.1 > detour.1);
    }
    #[test]
    fn a_closed_connection_hides_the_far_room_without_forgetting_it() {
        let mut layout = RoomVisibility::default();
        layout.rooms.insert(
            1,
            Room {
                visible: vec![2, 3],
                links: vec![2],
            },
        );
        layout.rooms.insert(
            2,
            Room {
                visible: vec![1, 3],
                links: vec![1, 3],
            },
        );
        layout.rooms.insert(
            3,
            Room {
                visible: vec![2, 1],
                links: vec![2],
            },
        );
        layout.update(vec![1], BTreeSet::from([(2, 3)]));
        assert_eq!(layout.current, [1, 2]);
        layout.update(vec![1], BTreeSet::new());
        assert_eq!(layout.current, [1, 2, 3]);
        layout.update(vec![3], BTreeSet::from([(2, 3)]));
        assert_eq!(layout.current, [3]);
        assert_eq!(layout.viewed[""], [1, 2, 3]);
    }
}
