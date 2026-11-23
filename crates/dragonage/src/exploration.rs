//! The area map stored in SAVEGAME_AREA_MAP (16016).
use aurora::gff4::FieldType;
use aurora::gff4_write::{Record, Value};

use crate::{area::Area, world::World};

pub(crate) const AREA_MAP: u32 = 16016;

const PLAYER_MAP_ZOOM: u32 = 16295;
const PLAYER_MAP_LEGEND: u32 = 16296;

#[derive(Clone, Copy, Debug)]
pub struct AreaMapView {
    pub zoom: f32,
    pub legend: bool,
}

impl Default for AreaMapView {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            legend: false,
        }
    }
}

impl AreaMapView {
    pub(crate) fn write(self, player: &mut Record) {
        player.set(PLAYER_MAP_ZOOM, Value::Float32(self.zoom));
        player.set(PLAYER_MAP_LEGEND, Value::Uint8(u8::from(self.legend)));
    }

    fn from_record(player: Option<&Value>) -> Self {
        let mut view = Self::default();
        if let Some(Value::Struct(player) | Value::Generic(player)) = player {
            if let Some(Value::Float32(zoom)) = player.get(PLAYER_MAP_ZOOM) {
                view.zoom = *zoom;
            }
            if let Some(Value::Uint8(legend)) = player.get(PLAYER_MAP_LEGEND) {
                view.legend = *legend != 0;
            }
        }
        view
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExplorationMap {
    lower: [f32; 2],
    upper: [f32; 2],
    dimensions: [usize; 2],
    bits: Vec<u8>,
}

impl ExplorationMap {
    /// 0x7c9580 uses the minimap bounds, a six-metre divisor, truncated dimensions,
    /// and an extra byte even when the cell count is a multiple of eight.
    pub(crate) fn new(lower: [f32; 2], upper: [f32; 2]) -> Option<Self> {
        let span = [upper[0] - lower[0], upper[1] - lower[1]];
        if !span.iter().all(|n| n.is_finite() && *n >= 0.0) {
            return None;
        }
        let dimensions = span.map(|n| (n / 6.0) as usize);
        let cells = dimensions[0].checked_mul(dimensions[1])?;
        if cells > i32::MAX as usize {
            return None;
        }
        Some(Self {
            lower,
            upper,
            dimensions,
            bits: vec![0; cells / 8 + 1],
        })
    }

    pub fn dimensions(&self) -> [usize; 2] {
        self.dimensions
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bits
    }

    /// World coordinates become the nearest cell in each dimension (0x7c9740). The
    /// upper edge clamps to the dimension itself, which the bit writer rejects (0x7c9690).
    fn visit(&mut self, position: [f32; 3]) {
        if self.dimensions.contains(&0) || !position[..2].iter().all(|v| v.is_finite()) {
            return;
        }
        let cell = [self.cell(0, position[0]), self.cell(1, position[1])];
        if cell[0] >= self.dimensions[0] || cell[1] >= self.dimensions[1] {
            return;
        }
        let index = cell[1] * self.dimensions[0] + cell[0];
        self.bits[index / 8] |= 1 << (index % 8);
    }

    fn cell(&self, axis: usize, coordinate: f32) -> usize {
        let fraction = (coordinate - self.lower[axis]) / (self.upper[axis] - self.lower[axis]);
        ((f64::from(fraction) * self.dimensions[axis] as f64 + 0.5) as usize)
            .min(self.dimensions[axis])
    }

    /// The marker visibility query (0x7c9a50 and 0x7c9bf0) searches for any
    /// explored cell strictly within 95% of the 36-metre reveal distance.
    pub fn reveals(&self, position: [f32; 3]) -> bool {
        const RADIUS: f32 = 36.0 * 0.95;
        if self.dimensions.contains(&0) || !position[..2].iter().all(|v| v.is_finite()) {
            return false;
        }
        let range = |axis| {
            self.cell(axis, position[axis] - RADIUS)
                ..=self
                    .cell(axis, position[axis] + RADIUS)
                    .min(self.dimensions[axis] - 1)
        };
        let centre = |axis: usize, cell: usize| {
            self.lower[axis]
                + cell as f32 / self.dimensions[axis] as f32 * (self.upper[axis] - self.lower[axis])
        };
        for y in range(1) {
            for x in range(0) {
                let bit = y * self.dimensions[0] + x;
                if self.bits[bit / 8] & (1 << (bit % 8)) != 0 {
                    let dx = centre(0, x) - position[0];
                    let dy = centre(1, y) - position[1];
                    if dx * dx + dy * dy < RADIUS * RADIUS {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn restore(&mut self, record: Option<&Record>) {
        self.bits.fill(0);
        // The native copy (0x7c9620) requires the exact byte count.
        if let Some(Value::List(FieldType::Uint8, values)) = record.and_then(|r| r.get(AREA_MAP)) {
            if values.len() == self.bits.len() {
                for (byte, value) in self.bits.iter_mut().zip(values) {
                    if let Value::Uint8(v) = value {
                        *byte = *v;
                    }
                }
            }
        }
    }
}

impl World {
    pub(crate) fn enter_exploration_map(&mut self, area: &Area) {
        let mut map = match self.exploration.remove(&area.resref) {
            Some(map) => map,
            None => {
                let bounds = crate::hud_backend::map_info(&self.resources, &area.environment)
                    .map(|(_, lower, upper)| (lower, upper))
                    .or_else(|| {
                        area.minimap
                            .map(|(low, high)| ([low[0], low[1]], [high[0], high[1]]))
                    });
                let Some(mut map) = bounds.and_then(|(low, high)| ExplorationMap::new(low, high))
                else {
                    return;
                };
                let saved =
                    self.loaded.tree.as_ref().and_then(|root| {
                        crate::save_session::current_area_entry(root, &area.resref)
                    });
                map.restore(saved);
                map
            }
        };
        self.merge_linked_maps(&area.resref, &mut map);
        self.exploration.insert(area.resref.clone(), map);
    }

    /// Area entry compares the name to both members of every registered pair
    /// (0x68bc81, 0x68bd04). It ORs the other area's saved bits only when the
    /// byte counts match (0x68bdc0 -> 0x7c9640).
    fn merge_linked_maps(&self, name: &str, map: &mut ExplorationMap) {
        for (a, b) in &self.game.minimap_links {
            let other = if a.eq_ignore_ascii_case(name) {
                b
            } else if b.eq_ignore_ascii_case(name) {
                a
            } else {
                continue;
            };
            if let Some(existing) = self.exploration.get(other) {
                if existing.bits.len() == map.bits.len() {
                    for (to, from) in map.bits.iter_mut().zip(&existing.bits) {
                        *to |= from;
                    }
                }
            } else if let Some(Value::List(FieldType::Uint8, bytes)) = self
                .loaded
                .tree
                .as_ref()
                .and_then(|root| crate::save_session::current_area_entry(root, other))
                .and_then(|area| area.get(AREA_MAP))
            {
                if bytes.len() == map.bits.len() {
                    for (to, from) in map.bits.iter_mut().zip(bytes) {
                        if let Value::Uint8(value) = from {
                            *to |= value;
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn restore_exploration_map(&mut self) {
        self.restore_viewed_rooms();
        self.area_map_view =
            AreaMapView::from_record(self.loaded.tree.as_ref().and_then(|root| root.get(16002)));
        let current = self
            .current_area()
            .and_then(|id| self.object(id))
            .map(|o| o.resref.clone());
        let current =
            current.and_then(|name| self.exploration.remove(&name).map(|map| (name, map)));
        self.exploration.clear();
        if let Some((name, mut map)) = current {
            let saved = self
                .loaded
                .tree
                .as_ref()
                .and_then(|root| crate::save_session::current_area_entry(root, &name));
            map.restore(saved);
            self.merge_linked_maps(&name, &mut map);
            self.exploration.insert(name, map);
        }
    }

    /// The current area's exploration, shared by both map movies.
    pub fn exploration_map(&self) -> Option<&ExplorationMap> {
        let name = &self.object(self.current_area()?)?.resref;
        self.exploration.get(name)
    }

    /// The movement handler (0x6b6031) tracks the first selected character. The area
    /// activation path also visits that character's position (0x6881c4).
    pub fn visit_controlled_map_position(&mut self) {
        self.update_room_visibility();
        if self.exploration.is_empty() {
            return;
        }
        let Some(area) = self.current_area().and_then(|id| self.objects.get(id)) else {
            return;
        };
        let Some(id) = self.selected_members().first().copied() else {
            return;
        };
        let Some(position) = self.object(id).map(|o| o.position) else {
            return;
        };
        if let Some(map) = self.exploration.get_mut(&area.resref) {
            map.visit(position);
        }
    }

    pub(crate) fn write_exploration_map(&self, record: &mut Record, name: &str) {
        self.room_visibility.write(record, name);
        if let Some(map) = self.exploration.get(name) {
            record.set(
                AREA_MAP,
                Value::List(
                    FieldType::Uint8,
                    map.bits.iter().copied().map(Value::Uint8).collect(),
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        actions::{new_command, Body, CommandType, Goal},
        world::{object_type, Object},
    };

    #[test]
    #[ignore = "needs DAO_PATH pointing at the original single-player campaign"]
    fn singleplayer_module_registers_its_linked_maps_on_start_and_restore() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&game).unwrap();
        let campaigns = crate::campaigns::Campaigns::discover(&game);
        let campaign = campaigns.campaign("Single Player").unwrap();
        let rm = std::sync::Arc::new(rm);
        for restore in [false, true] {
            let mut world = World::new(rm.clone());
            world.set_resource_names(&names);
            world.load_module(campaign).unwrap();
            let hero = world.create_fake_pc();
            if restore {
                world.enter_module_from_save(hero);
            } else {
                world.enter_module(hero);
            }
            assert_eq!(world.game.minimap_links.len(), 21, "restore={restore}");
            assert!(world
                .game
                .minimap_linked("pre100ar_kings_camp", "pre100ar_kings_camp_night"));
        }
    }

    #[test]
    fn linked_areas_merge_matching_byte_counts_on_entry() {
        let mut world = crate::world::test_world();
        let new = || ExplorationMap::new([0.0; 2], [48.0, 12.0]).unwrap();
        let mut meadow = new();
        meadow.visit([6.0, 6.0, 0.0]);
        world.exploration.insert("meadow".into(), meadow);
        world
            .game
            .minimap_links
            .push(("meadow".into(), "camp".into()));
        let mut camp = new();
        camp.visit([0.0; 3]);
        world.merge_linked_maps("camp", &mut camp);
        assert_eq!(camp.bytes(), [1, 2, 0]);
        let mut short = ExplorationMap::new([0.0; 2], [6.0, 12.0]).unwrap();
        world.merge_linked_maps("camp", &mut short);
        assert_eq!(short.bytes(), [0]);
    }

    #[test]
    fn a_note_is_revealed_within_34_2_metres_of_a_visited_sample() {
        let mut map = ExplorationMap::new([10.0, 20.0], [130.0, 140.0]).unwrap();
        assert!(!map.reveals([70.0, 80.0, 0.0]));
        map.visit([70.0, 80.0, 0.0]);
        assert!(map.reveals([104.19, 80.0, 1000.0]));
        assert!(!map.reveals([104.21, 80.0, 0.0]));
        assert!(!map.reveals([95.0, 105.0, 0.0]));
    }

    /// Every map record has this allocation size. In each active area, the
    /// original already set the exact bit that visiting the saved hero would set.
    #[test]
    #[ignore = "needs DAO_PATH and the 21 original sample saves"]
    fn original_slots_match_the_grid_and_contain_the_heros_position() {
        use aurora::gff3::Gff3;
        use std::{collections::HashMap, path::PathBuf};
        let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let saves = std::env::var_os("DAO_SAVES")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap())
                    .join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
            });
        let rm = aurora::dao::index_dao(&game).unwrap();
        let mut maps = HashMap::new();
        let (mut count, mut active) = (0, 0);
        for slot in 1..=21 {
            let tree = crate::das::parse(
                &std::fs::read(saves.join(format!("Slot_{slot}/savegame.das"))).unwrap(),
            )
            .unwrap();
            let Some(Value::Struct(campaign)) = tree.get(16000) else {
                panic!("campaign")
            };
            let Some(Value::String(current)) = campaign.get(17101) else {
                panic!("current area")
            };
            let Some(Value::Struct(player)) = tree.get(16002) else {
                panic!("player")
            };
            let Some(Value::Struct(hero)) = player.get(16208) else {
                panic!("hero")
            };
            let Some(Value::Vector3f(position)) = hero.get(4) else {
                panic!("hero position")
            };
            let Some(Value::Generic(areas)) = tree.get(16001) else {
                panic!("areas")
            };
            for (_, value) in areas.fields() {
                let Value::Struct(area) = value else { continue };
                let Some(Value::List(_, bits)) = area.get(AREA_MAP) else {
                    continue;
                };
                let Some(Value::String(name)) = area.get(1) else {
                    panic!("area name")
                };
                let map = maps.entry(name.clone()).or_insert_with(|| {
                    let are = Gff3::parse(
                        &rm.get(name, aurora::filetype::from_extension("are").unwrap())
                            .unwrap(),
                    )
                    .unwrap();
                    let layout = are.top().get_string("Layout").unwrap().unwrap();
                    let (_, low, high) = crate::hud_backend::map_info(&rm, &layout).unwrap();
                    ExplorationMap::new(low, high).unwrap()
                });
                assert_eq!(bits.len(), map.bytes().len(), "slot {slot} {name}");
                count += 1;
                if name == current {
                    let mut expected = map.clone();
                    expected.restore(Some(area));
                    let mut after = expected.clone();
                    after.visit(*position);
                    assert_eq!(after, expected, "slot {slot} {name} saved hero position");
                    let mut single = map.clone();
                    single.visit(*position);
                    assert_eq!(
                        single.bytes().iter().map(|b| b.count_ones()).sum::<u32>(),
                        1
                    );
                    active += 1;
                }
            }
        }
        assert_eq!((count, active, maps.len()), (2423, 21, 167));
    }

    #[test]
    fn normal_walking_records_only_the_selected_characters_visited_cells() {
        let mut w = crate::world::test_world();
        let hero = w.create_fake_pc();
        w.set_hero_for_tests(hero);
        let mut area = Object::new(object_type::AREA, "woods");
        area.resref = "woods".into();
        w.current_area = Some(w.insert(area));
        w.exploration.insert(
            "woods".into(),
            ExplorationMap::new([0.0, 0.0], [48.0, 12.0]).unwrap(),
        );
        let walk = |x| {
            new_command(
                CommandType::MoveToLocation,
                Body::Walk {
                    goals: vec![Goal::Point([x, 0.0, 0.0])],
                    fast: false,
                    straight: true,
                },
            )
        };
        let npc = w.insert(Object::new(object_type::CREATURE, "scout"));
        w.object_mut(npc).unwrap().position = [24.0, 6.0, 0.0];
        w.add_command(npc, &walk(36.0), false, false, None);
        w.add_command(hero, &walk(18.0), false, false, None);
        for _ in 0..160 {
            w.tick(0.1);
        }
        assert_eq!(w.object(hero).unwrap().position[0], 18.0);
        assert_eq!(w.exploration_map().unwrap().bytes(), [0b0000_1111, 0, 0]);

        let map = w.exploration.get_mut("woods").unwrap();
        map.visit([48.0, 6.0, 0.0]);
        assert_eq!(map.bytes(), [15, 0, 0]); // upper bound is outside
        map.visit([-20.0, 6.0, 0.0]);
        assert_eq!(map.bytes(), [15, 1, 0]); // lower bound clamps to zero
    }
}
