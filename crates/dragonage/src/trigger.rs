//! Instance triggers: the ARE `TriggerList`, the UTT blueprints behind them, and the enter and
//! exit events the world fires as creatures move in and out of them.
//!
//! What the data says (verified on the install): an ARE trigger has `TemplateResRef`, `Tag`, a
//! position and quaternion, `Active`, a `Geometry` polygon of `XPoint`/`YPoint`/`ZPoint` in its own
//! frame, and a `VarTable` that overrides the blueprint's. The UTT has `EventScript`, which runs for
//! ENTER (8) and EXIT (9). `trigger_core` reads `TRIGGER_AT_DEST_TAG` and `TRIGGER_AT_DEST_AREA_TAG`
//! from the trigger's variables and calls `UT_DoAreaTransition` when both are set (see NOTES).
//!
//! Read from the exe (pass 774, `0x7993c0`, the trigger loader): the polygon's world points are the trigger's position plus the
//! local `XPoint`/`YPoint`/`ZPoint`, with no turn by the orientation; all 9,551 ARL triggers of the install have an identity
//! orientation, so [`Volume::new`]'s turn changes nothing there. The loader keeps the points as given and the height band is
//! the physics body's, not read.
//!
//! Pass 782 (REA/Ghidra): the exe's own trigger geometry reads `Geometry` XPoint/YPoint/ZPoint and `HighlightHeight`
//! (`0x7993c0`, vtable of the area trigger class at `0xb20b54`), keeps an XY bounding box (`0x799010`) and tests a point
//! against the polygon in XY only (`0x799130`, an even-odd crossing count on x and y, vtable slot `0x180`): no height
//! compare in either. Who calls it, and the height rule of the PhysX trigger body (the ENTER/EXIT path), was not found, so
//! the 2.0 m band below stays GUESSED.
//! Not verified against the exe: the containment test. Points are tested in the XY plane against
//! the polygon, and the height is accepted within [`Z_TOLERANCE`] of the polygon's own height
//! band. Triggers are not extruded by the engine's own code, which this tree does not contain for
//! DA (no `trigger.cpp`). The first update after an area loads only records who stands inside
//! each trigger, so a party that arrives on a trigger's footprint does not fire it. An EXIT is fired
//! only for a creature whose ENTER fired, so a creature that arrived inside and walks out fires nothing
//! (the exe's trigger path is PhysX: whether it reports an initial overlap as ENTER is not settled, see NOTES).

use std::collections::BTreeMap;

use aurora::gff3::{Gff3, Struct};
use aurora::Result;
use nwscript::{ObjectId, VariableContainer};

use crate::events::{Event, EventType};
use crate::object;
use crate::world::{object_type, Object, World};

/// Height tolerance, in metres, around a trigger's geometry when a creature is tested. Guessed.
const Z_TOLERANCE: f32 = 2.0;

/// The ENTER or EXIT event of `trigger` for `creature`. The trigger's script runs for it (OBJECT_SELF is the trigger),
/// and the event's creator and target are both the creature that came in or went out: `GetEventTarget` is the creature
/// in the scripts that read it (`cir300tr_firey_death` asks `IsHero` of it, `cir230tr_shade_ambush` `IsFollower`,
/// `cir200tr_wounded_bark` compares the creator with the main controlled creature). Round 97: the port made the
/// trigger the target, so those scripts' own tests never held.
fn trigger_event(trigger: ObjectId, event: EventType, creature: ObjectId) -> Event {
    Event::new(event, creature, creature).delivered_to(trigger)
}

/// One element of an ARE `TriggerList`.
#[derive(Debug, Clone, PartialEq)]
pub struct TriggerInstance {
    pub tag: String,
    /// The UTT blueprint.
    pub template_resref: String,
    pub position: [f32; 3],
    /// Quaternion `[x, y, z, w]`.
    pub orientation: [f32; 4],
    /// `Active`. Triggers without the field are active.
    pub active: bool,
    /// The `Geometry` polygon, as points in the trigger's frame.
    pub geometry: Vec<[f32; 3]>,
}

impl TriggerInstance {
    /// Read one element of an ARE `TriggerList`.
    pub fn from_gff3(gff: &Struct<'_>) -> Result<TriggerInstance> {
        let mut geometry = Vec::new();
        if gff.has_field("Geometry") {
            for point in gff.list("Geometry")?.iter() {
                geometry.push([
                    point.get_double_or("XPoint", 0.0)? as f32,
                    point.get_double_or("YPoint", 0.0)? as f32,
                    point.get_double_or("ZPoint", 0.0)? as f32,
                ]);
            }
        }
        Ok(TriggerInstance {
            tag: gff.get_string("Tag")?.unwrap_or_default(),
            template_resref: gff.get_string("TemplateResRef")?.unwrap_or_default(),
            position: object::position(gff)?,
            orientation: object::orientation(gff)?,
            active: gff.get_sint_or("Active", 1)? != 0,
            geometry,
        })
    }

    /// The footprint of this trigger in the world.
    pub fn volume(&self) -> Volume {
        Volume::new(self.position, self.orientation, &self.geometry)
    }
}

/// A trigger's footprint in the world: its polygon on the ground and its height band.
#[derive(Debug, Clone, PartialEq)]
pub struct Volume {
    /// Authored vertices in the trigger's own frame, as the save stores them.
    geometry: Vec<[f32; 3]>,
    polygon: Vec<[f32; 2]>,
    /// Lowest and highest accepted height.
    z: [f32; 2],
}

impl Volume {
    /// The footprint of `geometry` placed at `position` and turned by `orientation`.
    pub fn new(position: [f32; 3], orientation: [f32; 4], geometry: &[[f32; 3]]) -> Volume {
        let world: Vec<[f32; 3]> = geometry
            .iter()
            .map(|&p| add(rotate(orientation, p), position))
            .collect();
        let (mut low, mut high) = (f32::MAX, f32::MIN);
        for p in &world {
            low = low.min(p[2]);
            high = high.max(p[2]);
        }
        Volume {
            geometry: geometry.to_vec(),
            polygon: world.iter().map(|p| [p[0], p[1]]).collect(),
            z: [low - Z_TOLERANCE, high + Z_TOLERANCE],
        }
    }

    /// A point inside the footprint (the sweep walks a creature onto it): the polygon's centroid, else a point on
    /// the way from a vertex to the centroid. None for an empty or degenerate polygon.
    #[cfg(test)]
    pub(crate) fn interior_point(&self) -> Option<[f32; 3]> {
        let n = self.polygon.len();
        if n == 0 {
            return None;
        }
        let c = [
            self.polygon.iter().map(|p| p[0]).sum::<f32>() / n as f32,
            self.polygon.iter().map(|p| p[1]).sum::<f32>() / n as f32,
        ];
        let z = (self.z[0] + self.z[1]) / 2.0;
        std::iter::once(c)
            .chain(self.polygon.iter().flat_map(|v| {
                [0.02f32, 0.1, 0.3].map(|t| [v[0] + (c[0] - v[0]) * t, v[1] + (c[1] - v[1]) * t])
            }))
            .map(|p| [p[0], p[1], z])
            .find(|&p| self.contains(p))
    }

    /// Whether `point` lies inside the footprint and within the height band. A trigger with no
    /// geometry contains nothing.
    pub fn contains(&self, point: [f32; 3]) -> bool {
        point[2] >= self.z[0]
            && point[2] <= self.z[1]
            && point_in_polygon([point[0], point[1]], &self.polygon)
    }
}

/// Even-odd point in polygon test on the XY plane.
pub fn point_in_polygon(point: [f32; 2], polygon: &[[f32; 2]]) -> bool {
    let [px, py] = point;
    let mut inside = false;
    let mut j = polygon.len().wrapping_sub(1);
    for i in 0..polygon.len() {
        let [xi, yi] = polygon[i];
        let [xj, yj] = polygon[j];
        if (yi > py) != (yj > py) && px < (xj - xi) * (py - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Rotate `v` by the quaternion `[x, y, z, w]`. A zero quaternion is the identity.
fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let norm = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if norm == 0.0 {
        return v;
    }
    let [x, y, z, w] = [q[0] / norm, q[1] / norm, q[2] / norm, q[3] / norm];
    let u = [x, y, z];
    // v' = v + 2w (u x v) + 2 u x (u x v)
    let t = cross(u, v);
    let uu = cross(u, t);
    [
        v[0] + 2.0 * (w * t[0] + uu[0]),
        v[1] + 2.0 * (w * t[1] + uu[1]),
        v[2] + 2.0 * (w * t[2] + uu[2]),
    ]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

/// A trigger being watched: its footprint, the creatures inside it at the last update, and the ones
/// whose ENTER fired and whose EXIT is still owed. All are sorted raw ids. A creature that was inside when the
/// area loaded is in `inside` but not in `entered`: it never entered, so it leaves without an EXIT.
#[derive(Debug)]
struct Watched {
    volume: Volume,
    inside: Vec<u32>,
    entered: Vec<u32>,
}

/// The triggers of the current area, by object id.
#[derive(Debug, Default)]
pub(crate) struct TriggerState {
    watched: BTreeMap<u32, Watched>,
    /// Set when an area loads: the next update records who is inside, and fires nothing (for a party member, nothing but
    /// after an arrival, see `arrival`).
    seed_pending: bool,
    /// Set by `World::enter_area` just before the area loads (an arrival by a transition, as against a save's load): the
    /// first update fires ENTER for the hero when he arrives inside a trigger that is not an area transition, and seeds
    /// everyone else silently.
    arrival_next: bool,
    /// The pending seed belongs to an arrival.
    seed_is_arrival: bool,
}

impl TriggerState {
    /// Watch the trigger `id` with its footprint.
    pub(crate) fn add(&mut self, id: ObjectId, volume: Volume) {
        self.watched.insert(
            id.0,
            Watched {
                volume,
                inside: Vec::new(),
                entered: Vec::new(),
            },
        );
    }

    /// Stop watching `id`, as when it is removed.
    pub(crate) fn forget(&mut self, id: ObjectId) {
        self.watched.remove(&id.0);
    }

    pub(crate) fn geometry(&self, id: ObjectId) -> &[[f32; 3]] {
        self.watched
            .get(&id.0)
            .map_or(&[], |watched| watched.volume.geometry.as_slice())
    }

    /// The footprint of trigger `id`, if it is watched.
    #[cfg(test)]
    pub(crate) fn volume(&self, id: ObjectId) -> Option<&Volume> {
        self.watched.get(&id.0).map(|w| &w.volume)
    }

    /// Note that an area has just loaded and its triggers are new.
    pub(crate) fn expect_seed(&mut self) {
        self.seed_pending = true;
        self.seed_is_arrival = std::mem::take(&mut self.arrival_next);
    }

    /// The next area load is an arrival by a transition (not a save's load).
    pub(crate) fn expect_arrival(&mut self) {
        self.arrival_next = true;
    }
}

/// An event a trigger update decided on, fired once the watch state is released.
type Pending = (ObjectId, EventType, ObjectId);

/// The ids in `a` that are not in `b`, both sorted, in ascending order.
fn sorted_difference<'a>(a: &'a [u32], b: &'a [u32]) -> impl Iterator<Item = u32> + 'a {
    a.iter()
        .copied()
        .filter(move |id| b.binary_search(id).is_err())
}

impl World {
    /// The trigger object for one ARE instance, with its UTT's script and variables (the instance's
    /// `VarTable` entries override the blueprint's). `blueprint` is None when the UTT is missing.
    pub(crate) fn trigger_object(
        trigger: &TriggerInstance,
        blueprint: Option<&Gff3>,
        instance: &Struct<'_>,
    ) -> Result<(Object, Volume)> {
        let mut o = Object::new(object_type::TRIGGER, &trigger.tag);
        o.resref = trigger.template_resref.clone();
        o.position = trigger.position;
        o.orientation = trigger.orientation;
        o.active = trigger.active;
        let mut vars = VariableContainer::default();
        if let Some(gff) = blueprint {
            o.script = object::script(&gff.top())?;
            crate::world::read_var_table_into(&mut vars, &gff.top())?;
        }
        let mut instance_vars = VariableContainer::default();
        crate::world::read_var_table_into(&mut instance_vars, instance)?;
        // The blueprint's values the instance does not override are seeds (pass 476): the original's saves hold a trigger's
        // blueprint values only once a script sets them, while the instance's own values are saved (`saved_vars`).
        for (name, value) in vars.entries() {
            if !instance_vars.contains(name) {
                o.seeded.insert(name.to_string(), value.clone());
            }
        }
        crate::world::read_var_table_into(&mut vars, instance)?;
        o.vars = vars;
        o.enable_events(true);
        Ok((o, trigger.volume()))
    }

    /// Advance the triggers of the current area: fire ENTER and EXIT for each party member and
    /// creature whose position changed which triggers it stands in. Runs once per world tick.
    pub(crate) fn tick_triggers(&mut self) {
        let seeding = std::mem::take(&mut self.triggers.seed_pending);
        let fire = !seeding;
        // An arrival by a transition lets the hero that lands inside a trigger enter it (the Jowan trigger `bhm100tr_jowan_caught`
        // of the Circle Tower's first floor fires on the arrival from the basement, pass 734, GUESSED rule: the exe's physics
        // reports the contact on the first update); a load from a save does not (its occupants were seeded: the save holds who
        // had entered), nor does any other creature or an area transition's own trigger.
        let arriving = seeding && std::mem::take(&mut self.triggers.seed_is_arrival);
        let hero = self.hero().filter(|_| arriving);
        if self.triggers.watched.is_empty() {
            return;
        }
        crate::profile::count(
            "trigger volumes watched",
            self.triggers.watched.len() as u64,
        );
        let candidates = crate::profile::time("trigger candidates", || self.trigger_candidates());
        let mut events: Vec<Pending> = Vec::new();
        let raws: Vec<u32> = self.triggers.watched.keys().copied().collect();
        for raw in raws {
            let trigger = ObjectId(raw);
            let active = self.object(trigger).is_some_and(|o| o.active);
            // An area transition's own trigger is never entered by the arrival that lands the hero beside it.
            let transition = self.object(trigger).is_some_and(|o| {
                matches!(
                    o.vars.get("TRIGGER_AT_DEST_AREA_TAG"),
                    Some(nwscript::Variable::String(area)) if !area.is_empty()
                )
            });
            let Some(watched) = self.triggers.watched.get_mut(&raw) else {
                continue;
            };
            if !active {
                watched.inside.clear();
                watched.entered.clear();
                continue;
            }
            let now: Vec<u32> = candidates
                .iter()
                .filter(|(_, at)| watched.volume.contains(*at))
                .map(|(id, _)| id.0)
                .collect();
            if arriving && !transition {
                for &creature in &now {
                    if hero == Some(ObjectId(creature)) {
                        events.push((trigger, EventType::ENTER, ObjectId(creature)));
                        if let Err(at) = watched.entered.binary_search(&creature) {
                            watched.entered.insert(at, creature);
                        }
                    }
                }
            }
            if fire {
                // An EXIT is owed only to a creature whose ENTER fired (`entered`). One that stood inside when the
                // area loaded leaves silently, as it never entered: the port must not fire an exit without its enter.
                for creature in sorted_difference(&watched.inside, &now) {
                    if let Ok(at) = watched.entered.binary_search(&creature) {
                        watched.entered.remove(at);
                        events.push((trigger, EventType::EXIT, ObjectId(creature)));
                    }
                }
                for creature in sorted_difference(&now, &watched.inside) {
                    events.push((trigger, EventType::ENTER, ObjectId(creature)));
                    if let Err(at) = watched.entered.binary_search(&creature) {
                        watched.entered.insert(at, creature);
                    }
                }
            }
            watched.inside = now;
        }
        for (trigger, event, creator) in events {
            // A script run for an earlier event may have removed either object.
            if self.contains(trigger) && self.contains(creator) {
                self.dispatch(trigger_event(trigger, event, creator));
            }
        }
    }

    /// Whether `point` is in the footprint of an active area transition: a watched trigger whose
    /// `TRIGGER_AT_DEST_AREA_TAG` names an area (see the module's notes). The pointer shows the area transition cursor
    /// over one. Guessed: the exe's cursor test is not decoded, so this is the trigger's own footprint.
    pub fn area_transition_at(&self, point: [f32; 3]) -> bool {
        self.triggers.watched.iter().any(|(&id, watched)| {
            let destination = self.object(ObjectId(id)).is_some_and(|o| {
                o.active
                    && matches!(
                        o.vars.get("TRIGGER_AT_DEST_AREA_TAG"),
                        Some(nwscript::Variable::String(area)) if !area.is_empty()
                    )
            });
            destination && watched.volume.contains(point)
        })
    }

    /// Handler 0x66da90 tests the last physics update's trigger membership on the creature.
    pub(crate) fn is_in_trigger(&self, creature: ObjectId, trigger: ObjectId) -> bool {
        self.triggers
            .watched
            .get(&trigger.0)
            .is_some_and(|watched| watched.inside.binary_search(&creature.0).is_ok())
    }

    /// The creatures that can enter triggers: the hero, and the living creatures of the area, by
    /// id, so that the lists of ids the updates compare are sorted.
    fn trigger_candidates(&self) -> Vec<(ObjectId, [f32; 3])> {
        // A party member the save carried has no area of its own: it is in the area being played (the follow test's
        // rule, `follow_facts`). Without it a leader that walks onto a trigger fires nothing (Zevran's ambush, pass 634).
        let party = self.party_members();
        let mut candidates: Vec<(ObjectId, [f32; 3])> = self
            .objects_in_order()
            .into_iter()
            .filter_map(|id| {
                let o = self.object(id)?;
                let mine = o.area.is_some() && o.area == self.current_area;
                let carried = o.area.is_none() && party.contains(&id);
                let hero = self.hero() == Some(id);
                let creature = o.object_type & object_type::CREATURE != 0;
                (creature && (mine || carried || hero) && !self.script.state.is_dead(id))
                    .then_some((id, o.position))
            })
            .collect();
        candidates.sort_unstable_by_key(|(id, _)| id.0);
        candidates
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use aurora::gff3::Gff3Writer;
    use aurora::hash::HashAlgo;
    use aurora::locstring::LocString;
    use aurora::resman::{ArchiveEntry, ArchiveSource, ResMan};

    use super::*;
    use crate::area::Area;
    use crate::world::World;

    /// A square centred on the origin, 4 m on a side.
    const SQUARE: [[f32; 3]; 4] = [
        [-2.0, -2.0, 0.0],
        [2.0, -2.0, 0.0],
        [2.0, 2.0, 0.0],
        [-2.0, 2.0, 0.0],
    ];

    fn square_trigger(tag: &str, position: [f32; 3]) -> TriggerInstance {
        TriggerInstance {
            tag: tag.to_string(),
            template_resref: "test_trigger".to_string(),
            position,
            orientation: [0.0, 0.0, 0.0, 1.0],
            active: true,
            geometry: SQUARE.to_vec(),
        }
    }

    #[test]
    fn point_in_polygon_is_even_odd_on_the_xy_plane() {
        let square = [[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]];
        assert!(point_in_polygon([1.0, 1.0], &square));
        assert!(point_in_polygon([3.9, 0.1], &square));
        assert!(!point_in_polygon([4.5, 2.0], &square));
        assert!(!point_in_polygon([-0.1, 2.0], &square));
        assert!(!point_in_polygon([1.0, 1.0], &[]));
        // A concave outline: the notch above (2, 2) is outside.
        let notch = [[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [2.0, 2.0], [0.0, 4.0]];
        assert!(!point_in_polygon([2.0, 3.5], &notch));
        assert!(point_in_polygon([0.5, 3.0], &notch));
    }

    #[test]
    fn rotation_turns_points_about_z_and_zero_is_identity() {
        let quarter = [0.0, 0.0, 0.5f32.sqrt(), 0.5f32.sqrt()];
        let p = rotate(quarter, [1.0, 0.0, 0.0]);
        assert!(p[0].abs() < 1e-5 && (p[1] - 1.0).abs() < 1e-5 && p[2].abs() < 1e-5);
        assert_eq!(rotate([0.0; 4], [1.0, 2.0, 3.0]), [1.0, 2.0, 3.0]);
    }

    #[test]
    fn a_volume_follows_its_position_and_height_band() {
        let volume = Volume::new([10.0, 10.0, 0.0], [0.0; 4], &SQUARE);
        assert!(volume.contains([10.5, 9.0, 0.5]));
        assert!(!volume.contains([13.0, 10.0, 0.0]), "outside the square");
        assert!(
            !volume.contains([10.0, 10.0, 10.0]),
            "above the height band"
        );
        assert!(!Volume::new([0.0; 3], [0.0; 4], &[]).contains([0.0; 3]));
    }

    #[test]
    fn a_rotated_volume_turns_with_its_trigger() {
        // A strip along x, turned a quarter turn about z: it lies along y.
        let strip = [
            [-4.0, -0.5, 0.0],
            [4.0, -0.5, 0.0],
            [4.0, 0.5, 0.0],
            [-4.0, 0.5, 0.0],
        ];
        let quarter = [0.0, 0.0, 0.5f32.sqrt(), 0.5f32.sqrt()];
        let volume = Volume::new([0.0; 3], quarter, &strip);
        assert!(volume.contains([0.0, 3.0, 0.0]));
        assert!(!volume.contains([3.0, 0.0, 0.0]));
    }

    /// An ARE with the given triggers in its `TriggerList`, as the area reader expects them.
    fn are_bytes(tag: &str, triggers: &[TriggerInstance]) -> Vec<u8> {
        let mut w = Gff3Writer::new(u32::from_be_bytes(*b"ARE "), u32::from_be_bytes(*b"V3.2"));
        w.top().add_exostring("Tag", tag);
        let list = w.top().add_list("TriggerList");
        for trigger in triggers {
            let s = list.add_struct(1);
            s.add_exostring("TemplateResRef", &trigger.template_resref);
            s.add_exostring("Tag", &trigger.tag);
            s.add_float("XPosition", trigger.position[0]);
            s.add_float("YPosition", trigger.position[1]);
            s.add_float("ZPosition", trigger.position[2]);
            s.add_float("XOrientation", trigger.orientation[0]);
            s.add_float("YOrientation", trigger.orientation[1]);
            s.add_float("ZOrientation", trigger.orientation[2]);
            s.add_float("WOrientation", trigger.orientation[3]);
            s.add_sint32("Active", trigger.active as i32);
            let geometry = s.add_list("Geometry");
            for point in &trigger.geometry {
                let p = geometry.add_struct(3);
                p.add_float("XPoint", point[0]);
                p.add_float("YPoint", point[1]);
                p.add_float("ZPoint", point[2]);
            }
        }
        w.to_bytes()
    }

    fn utt_bytes(script: &str) -> Vec<u8> {
        let mut w = Gff3Writer::new(u32::from_be_bytes(*b"UTT "), u32::from_be_bytes(*b"V3.2"));
        w.top().add_exostring("Tag", "test_trigger");
        w.top().add_exostring("EventScript", script);
        w.to_bytes()
    }

    /// Blueprints held in memory, as an archive layer of the resource manager.
    struct Memory(Vec<(String, u16, Vec<u8>)>);

    impl ArchiveSource for Memory {
        fn entries(&self) -> Vec<ArchiveEntry> {
            self.0
                .iter()
                .enumerate()
                .map(|(index, (name, ty, _))| ArchiveEntry {
                    name: Some(name.clone()),
                    type_id: *ty,
                    hash: None,
                    index,
                })
                .collect()
        }

        fn read(&self, index: usize) -> aurora::Result<Vec<u8>> {
            Ok(self.0[index].2.clone())
        }
    }

    /// A world whose resources hold the given areas (ARE by resref, with their triggers) and a
    /// UTT `test_trigger` whose script is `script`.
    fn world_with(areas: &[(&str, Vec<TriggerInstance>)], script: &str) -> World {
        let are = aurora::filetype::from_extension("are").unwrap();
        let utt = aurora::filetype::from_extension("utt").unwrap();
        let mut entries: Vec<(String, u16, Vec<u8>)> = areas
            .iter()
            .map(|(name, triggers)| (name.to_string(), are, are_bytes(name, triggers)))
            .collect();
        entries.push(("test_trigger".to_string(), utt, utt_bytes(script)));
        let mut rm = ResMan::new(HashAlgo::Fnv64);
        rm.add_archive(Arc::new(Memory(entries)), 1);
        World::new(Arc::new(rm))
    }

    fn area(resref: &str, triggers: Vec<TriggerInstance>) -> Area {
        Area {
            resref: resref.into(),
            environment: String::new(),
            environment_id: -1,
            environment_name: String::new(),
            skydome: String::new(),
            start_point: String::new(),
            layout: String::new(),
            chunked: false,
            rooms: Vec::new(),
            minimap: None,
            tag: resref.into(),
            name: LocString::new(),
            script: None,
            event_scripts: Default::default(),
            north: 0,
            stages: Vec::new(),
            no_rest: false,
            waypoints: Vec::new(),
            placeables: Vec::new(),
            creatures: Vec::new(),
            triggers,
        }
    }

    #[test]
    fn a_trigger_event_is_for_the_trigger_and_names_the_creature_as_creator_and_target() {
        let event = trigger_event(ObjectId(7), EventType::ENTER, ObjectId(2));
        assert_eq!(event.recipient(), ObjectId(7));
        assert_eq!(event.creator, ObjectId(2));
        assert_eq!(event.target, ObjectId(2));
        assert_eq!(event.event_type, EventType::ENTER);
    }

    /// The events dispatched to `target` since the last call, in order.
    fn fired_for(world: &mut World, target: ObjectId) -> Vec<EventType> {
        let out = world
            .dispatched
            .iter()
            .filter(|(id, _)| *id == target)
            .map(|(_, ty)| *ty)
            .collect();
        world.dispatched.clear();
        out
    }

    #[test]
    fn a_creature_entering_a_trigger_fires_enter_once_and_exit_on_leaving() {
        let triggers = vec![square_trigger("tr_square", [10.0, 10.0, 0.0])];
        let mut world = world_with(&[("test_area", triggers.clone())], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.object_mut(hero).unwrap().position = [50.0, 50.0, 0.0];
        world.enter_area(&area("test_area", triggers)).unwrap();
        let trigger = world.objects_with_tag("tr_square")[0];

        // The first update only records who stands inside, and fires nothing.
        world.tick(0.1);
        assert!(fired_for(&mut world, trigger).is_empty());

        world.object_mut(hero).unwrap().position = [10.5, 10.0, 0.0];
        world.tick(0.1);
        assert_eq!(fired_for(&mut world, trigger), vec![EventType::ENTER]);

        world.tick(0.1);
        assert!(
            fired_for(&mut world, trigger).is_empty(),
            "no repeat while inside"
        );

        world.object_mut(hero).unwrap().position = [30.0, 10.0, 0.0];
        world.tick(0.1);
        assert_eq!(fired_for(&mut world, trigger), vec![EventType::EXIT]);
    }

    /// A companion the save carried has no area of its own, and it walks onto a trigger: the trigger fires ENTER for it
    /// (only the hero and creatures with their area set were candidates before). Zevran's ambush is started by a
    /// follower's ENTER (its script's `IsFollower` test), and the leader walked onto the trigger with no event
    /// (gaps/playthrough-blockers.md pass 634).
    #[test]
    fn a_companion_the_save_carried_fires_its_trigger_enter() {
        let triggers = vec![square_trigger("tr_square", [10.0, 10.0, 0.0])];
        let mut world = world_with(&[("test_area", triggers.clone())], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let companion = world.create_fake_pc();
        world.join_party(companion);
        world.object_mut(hero).unwrap().position = [50.0, 50.0, 0.0];
        world.object_mut(companion).unwrap().position = [50.0, 52.0, 0.0];
        world.enter_area(&area("test_area", triggers)).unwrap();
        let trigger = world.objects_with_tag("tr_square")[0];
        world.tick(0.1);
        assert!(fired_for(&mut world, trigger).is_empty());

        world.object_mut(companion).unwrap().position = [10.5, 10.0, 0.0];
        world.tick(0.1);
        assert_eq!(fired_for(&mut world, trigger), vec![EventType::ENTER]);
    }

    #[test]
    fn a_creature_standing_on_a_trigger_when_the_area_loads_fires_nothing_on_leaving() {
        let triggers = vec![square_trigger("tr_square", [10.0, 10.0, 0.0])];
        let mut world = world_with(&[("test_area", triggers.clone())], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.object_mut(hero).unwrap().position = [10.0, 10.0, 0.0];
        world
            .enter_area_from_save(&area("test_area", triggers))
            .unwrap();
        let trigger = world.objects_with_tag("tr_square")[0];
        world.tick(0.1);
        world.tick(0.1);
        assert!(fired_for(&mut world, trigger).is_empty());
        world.object_mut(hero).unwrap().position = [30.0, 10.0, 0.0];
        world.tick(0.1);
        assert!(
            fired_for(&mut world, trigger).is_empty(),
            "no EXIT without the ENTER"
        );
    }

    /// Pass 734: the hero that arrives by a transition inside a trigger enters it on the first update (the Jowan trigger),
    /// then leaves it with an EXIT; a load from a save, where the same trigger holds him, fires nothing (the tests above).
    #[test]
    fn the_hero_arriving_inside_a_trigger_enters_it_and_a_save_load_does_not() {
        let triggers = vec![square_trigger("tr_square", [10.0, 10.0, 0.0])];
        let mut world = world_with(&[("test_area", triggers.clone())], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.object_mut(hero).unwrap().position = [10.0, 10.0, 0.0];
        world.enter_area(&area("test_area", triggers)).unwrap();
        let trigger = world.objects_with_tag("tr_square")[0];
        world.tick(0.1);
        assert_eq!(fired_for(&mut world, trigger), vec![EventType::ENTER]);
        world.object_mut(hero).unwrap().position = [30.0, 10.0, 0.0];
        world.tick(0.1);
        assert_eq!(fired_for(&mut world, trigger), vec![EventType::EXIT]);
    }

    #[test]
    fn a_creature_seeded_inside_enters_again_on_return_and_exits_after_that() {
        let triggers = vec![square_trigger("tr_square", [10.0, 10.0, 0.0])];
        let mut world = world_with(&[("test_area", triggers.clone())], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.object_mut(hero).unwrap().position = [10.0, 10.0, 0.0];
        world
            .enter_area_from_save(&area("test_area", triggers))
            .unwrap();
        let trigger = world.objects_with_tag("tr_square")[0];
        world.tick(0.1);
        world.object_mut(hero).unwrap().position = [30.0, 10.0, 0.0];
        world.tick(0.1);
        assert!(
            fired_for(&mut world, trigger).is_empty(),
            "walked out, no ENTER"
        );
        world.object_mut(hero).unwrap().position = [10.5, 10.0, 0.0];
        world.tick(0.1);
        assert_eq!(fired_for(&mut world, trigger), vec![EventType::ENTER]);
        world.object_mut(hero).unwrap().position = [30.0, 10.0, 0.0];
        world.tick(0.1);
        assert_eq!(fired_for(&mut world, trigger), vec![EventType::EXIT]);
    }

    #[test]
    fn is_in_trigger_reads_the_creatures_last_overlap() {
        let triggers = vec![square_trigger("tr_square", [10.0, 10.0, 0.0])];
        let mut world = world_with(&[("test_area", triggers.clone())], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.object_mut(hero).unwrap().position = [10.0, 10.0, 0.0];
        world.enter_area(&area("test_area", triggers)).unwrap();
        let trigger = world.objects_with_tag("tr_square")[0];
        use crate::script::host::{testing::invoke, DaHost};
        use nwscript::Variable;
        let query = |world: &mut World, creature, trigger| {
            invoke(
                &mut DaHost::dao(world),
                "IsInTrigger",
                vec![Variable::Object(creature), Variable::Object(trigger)],
            )
            .as_int()
            .unwrap()
        };
        world.tick(0.1);
        assert_eq!(query(&mut world, hero, trigger), 1);
        assert_eq!(query(&mut world, trigger, hero), 0);
        world.object_mut(hero).unwrap().position = [40.0, 10.0, 0.0];
        assert_eq!(query(&mut world, hero, trigger), 1);
        world.tick(0.1);
        assert_eq!(query(&mut world, hero, trigger), 0);
        assert_eq!(query(&mut world, ObjectId::INVALID, trigger), 0);
    }

    /// The area transition cursor shows over the footprint of a trigger that names a destination area, and over no other.
    #[test]
    fn the_area_transition_cursor_is_over_a_trigger_with_a_destination() {
        let triggers = vec![square_trigger("tr_square", [10.0, 10.0, 0.0])];
        let mut world = world_with(&[("test_area", triggers.clone())], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.enter_area(&area("test_area", triggers)).unwrap();
        let trigger = world.objects_with_tag("tr_square")[0];
        // The test trigger's blueprint names no destination, so the footprint is no transition.
        assert!(!world.area_transition_at([10.0, 10.0, 0.0]));
        world.object_mut(trigger).unwrap().vars.set(
            "TRIGGER_AT_DEST_AREA_TAG",
            nwscript::Variable::String("lot100ar_lothering".into()),
        );
        assert!(world.area_transition_at([10.0, 10.0, 0.0]));
        assert!(
            !world.area_transition_at([40.0, 10.0, 0.0]),
            "outside the footprint"
        );
        world.object_mut(trigger).unwrap().active = false;
        assert!(
            !world.area_transition_at([10.0, 10.0, 0.0]),
            "an inactive trigger is no transition"
        );
    }

    #[test]
    fn an_inactive_trigger_fires_nothing() {
        let mut off = square_trigger("tr_off", [10.0, 10.0, 0.0]);
        off.active = false;
        let mut world = world_with(&[("test_area", vec![off.clone()])], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.enter_area(&area("test_area", vec![off])).unwrap();
        let trigger = world.objects_with_tag("tr_off")[0];
        world.tick(0.1);
        world.object_mut(hero).unwrap().position = [10.0, 10.0, 0.0];
        world.tick(0.1);
        assert!(fired_for(&mut world, trigger).is_empty());
    }

    #[test]
    fn entering_an_area_fires_the_exit_of_the_old_one_then_the_new_enter_and_load_events() {
        let mut world = world_with(&[("area_a", Vec::new()), ("area_b", Vec::new())], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.enter_area(&area("area_a", Vec::new())).unwrap();
        let old = world.current_area().unwrap();
        world.dispatched.clear();

        world.enter_area(&area("area_b", Vec::new())).unwrap();
        let new = world.current_area().unwrap();
        let order: Vec<(bool, EventType)> = world
            .dispatched
            .iter()
            .filter_map(|&(id, ty)| {
                if id == old {
                    Some((false, ty))
                } else if id == new {
                    Some((true, ty))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            order,
            vec![
                (false, EventType::EXIT),
                (true, EventType::ENTER),
                (true, EventType::AREA_LOAD_PRE_LOAD_EXIT),
                (true, EventType::AREA_LOAD_SPECIAL),
                (true, EventType::AREA_LOAD_POST_LOAD_EXIT),
            ]
        );
    }

    #[test]
    fn a_save_load_into_an_area_fires_enter_then_the_save_load_events_not_the_first_entry_ones() {
        let mut world = world_with(&[("area_a", Vec::new()), ("area_b", Vec::new())], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.enter_area(&area("area_a", Vec::new())).unwrap();
        let old = world.current_area().unwrap();
        world.dispatched.clear();

        world
            .enter_area_from_save(&area("area_b", Vec::new()))
            .unwrap();
        let new = world.current_area().unwrap();
        let order: Vec<(bool, EventType)> = world
            .dispatched
            .iter()
            .filter_map(|&(id, ty)| {
                if id == old {
                    Some((false, ty))
                } else if id == new {
                    Some((true, ty))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            order,
            vec![
                (false, EventType::EXIT),
                (true, EventType::ENTER),
                (true, EventType::AREA_LOAD_SAVE_PRE_LOAD_EXIT),
                (true, EventType::AREA_LOAD_SAVE_SPECIAL),
                (true, EventType::AREA_LOAD_SAVE_POST_LOAD_EXIT),
            ]
        );
    }

    #[test]
    fn a_save_load_into_a_camp_sets_the_picker_from_the_areas_locals() {
        // The camp area (cam100ar_camp_plains) has PARTY_PICKER_ENABLED = 1 in its ARE. Its picker is USE
        // on a first entry (area_core's SPECIAL block), but a save load fires the save's events, which
        // area_core does not handle, so the status stayed at 0 and the navbar's party button was greyed.
        let mut world = world_with(&[("area_a", Vec::new()), ("camp", Vec::new())], "");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world
            .pending_area_vars
            .push(("PARTY_PICKER_ENABLED".into(), nwscript::Variable::Int(1)));
        world
            .enter_area_from_save(&area("camp", Vec::new()))
            .unwrap();
        assert_eq!(
            world.ui().party_picker_status,
            2,
            "a camp save loads with the picker in use"
        );

        // The status is re-derived: a save into an area without the flag leaves no use behind.
        world
            .enter_area_from_save(&area("area_a", Vec::new()))
            .unwrap();
        assert_eq!(world.ui().party_picker_status, 0);
    }

    #[test]
    fn a_trigger_takes_its_blueprint_script_and_the_instance_variables_over_it() {
        let mut utt = Gff3Writer::new(u32::from_be_bytes(*b"UTT "), u32::from_be_bytes(*b"V3.2"));
        utt.top().add_exostring("EventScript", "trigger_core");
        let utt_bytes = utt.to_bytes();
        let blueprint = Gff3::parse_expecting(&utt_bytes, u32::from_be_bytes(*b"UTT ")).unwrap();

        let mut are = Gff3Writer::new(u32::from_be_bytes(*b"ARE "), u32::from_be_bytes(*b"V3.2"));
        let entry = are.top().add_list("VarTable").add_struct(0);
        entry.add_exostring("Name", "TRIGGER_AT_DEST_AREA_TAG");
        entry.add_uint32("Type", 3);
        entry.add_exostring("Value", "lot100ar_lothering");
        let are_bytes = are.to_bytes();
        let instance = Gff3::parse_expecting(&are_bytes, u32::from_be_bytes(*b"ARE ")).unwrap();

        let (object, _) = World::trigger_object(
            &square_trigger("tr", [0.0; 3]),
            Some(&blueprint),
            &instance.top(),
        )
        .unwrap();
        assert_eq!(object.script.as_deref(), Some("trigger_core"));
        assert_eq!(
            object.vars.get("TRIGGER_AT_DEST_AREA_TAG"),
            Some(&nwscript::Variable::String("lot100ar_lothering".into()))
        );
    }

    /// The middle of a trigger's geometry, in the world.
    fn centre(trigger: &TriggerInstance) -> [f32; 3] {
        let n = trigger.geometry.len().max(1) as f32;
        let sum = trigger
            .geometry
            .iter()
            .fold([0.0; 3], |a, &p| add(a, rotate(trigger.orientation, p)));
        add([sum[0] / n, sum[1] / n, sum[2] / n], trigger.position)
    }

    /// Real data: the triggers of Redcliffe and Lothering. Each trigger is instanced with its UTT
    /// script; the hero is put in its middle and one tick runs what ENTER runs. Prints each
    /// trigger's script and destination, and the area transitions the scripts asked for.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn redcliffe_and_lothering_triggers_on_real_data() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        for name in [
            "arl100ar_redcliffe_village",
            "lot100ar_lothering",
            "arl101ar_redcliffe_night",
        ] {
            let node = campaign.area_node(name).expect("area node");
            let area = load_area(&rm, &node.area, &node.environment).expect("area");
            let mut world = World::new(rm.clone());
            world.set_resource_names(&names);
            world.load_module(campaign).expect("module");
            let hero = world.create_fake_pc();
            world.enter_module(hero);
            world.enter_area(&area).expect("enter area");
            world.tick(0.1);
            eprintln!("== {name}: {} triggers", area.triggers.len());
            for trigger in &area.triggers {
                let Some(&id) = world.objects_with_tag(&trigger.tag).iter().find(|&&id| {
                    world
                        .object(id)
                        .is_some_and(|o| o.resref == trigger.template_resref)
                }) else {
                    eprintln!("  {}: not instanced", trigger.tag);
                    continue;
                };
                let object = world.object(id).expect("trigger object");
                let dest = object.vars.get("TRIGGER_AT_DEST_AREA_TAG").cloned();
                eprintln!(
                    "  {} ({}) script {:?} active {} points {} dest {:?}",
                    trigger.tag,
                    trigger.template_resref,
                    object.script,
                    object.active,
                    trigger.geometry.len(),
                    dest
                );
                let at = centre(trigger);
                world.object_mut(hero).expect("hero").position = at;
                world.tick(0.1);
            }
            let requests = world.take_requests();
            eprintln!(
                "  transitions asked: {:?}",
                requests
                    .iter()
                    .filter(|r| r.routine == "DoAreaTransition")
                    .map(|r| r.args.clone())
                    .collect::<Vec<_>>()
            );
            eprintln!("  VM errors: {:?}", world.stats().errors);
            eprintln!("  unimplemented: {:?}", world.stats().unimplemented);
        }
    }

    /// A point inside `trigger`'s footprint, on a quarter-metre grid over its box (the middle of a concave or thin
    /// polygon can lie outside it).
    fn inside_point(trigger: &TriggerInstance) -> [f32; 3] {
        let volume = trigger.volume();
        let at = |x: f32, y: f32| [x, y, trigger.position[2]];
        let (mut low, mut high) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in &trigger.geometry {
            let w = add(rotate(trigger.orientation, *p), trigger.position);
            for k in 0..2 {
                low[k] = low[k].min(w[k]);
                high[k] = high[k].max(w[k]);
            }
        }
        let mut x = low[0];
        while x <= high[0] {
            let mut y = low[1];
            while y <= high[1] {
                if volume.contains(at(x, y)) {
                    return at(x, y);
                }
                y += 0.25;
            }
            x += 0.25;
        }
        panic!("no point of {} lies inside it", trigger.tag);
    }

    /// Real data (pass 624): the hero's walk onto a talk trigger of the Mage Asunder sends ENTER and the trigger's
    /// `gen00tr_talk` sets its plot flag. Pass 621 read "no event 8" for the hero on the trigger at (25.1,-25.0): that one
    /// sets flag 9 (CIR_CRAZY_MAGE_ATTACK_BEGINS), not 10, and is INACTIVE once 9 is set (the scenario's mages set it
    /// first), so the script ran and did nothing. Flag 10 (CIR_MAGE_ASUNDER_INSANE_MAGES_FIGHT) is the `cir330tr_insane_mages`
    /// triggers' (-34.4,-21.3) and (-10.9,24.5), which no scenario route had walked onto. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_heros_walk_onto_the_mage_asunder_talk_triggers_sets_their_plot_flags() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;

        const PLOT: &str = "cir330pt_mage_asunder";
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node("cir330ar_fade_mage_asunder")
            .expect("area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("area");
        let near = |x: f32, y: f32| {
            area.triggers
                .iter()
                .find(|t| (t.position[0] - x).abs() < 0.5 && (t.position[1] - y).abs() < 0.5)
                .unwrap_or_else(|| panic!("no trigger at {x},{y}"))
        };
        // (position, flag it sets)
        for ((x, y), flag) in [
            ((25.1, -25.0), 9),
            ((-10.9, 24.5), 10),
            ((-34.4, -21.3), 10),
        ] {
            let trigger = near(x, y);
            let mut world = World::new(rm.clone());
            world.set_resource_names(&names);
            world.load_module(campaign).expect("module");
            let hero = world.create_fake_pc();
            world.enter_module(hero);
            world.enter_area(&area).expect("enter area");
            world.tick(0.1);
            assert_eq!(world.debug_plot_flag(PLOT, flag), Some(false), "{x},{y}");
            // Outside first, so the update after the area load has the hero's place on record.
            world.object_mut(hero).expect("hero").position = [0.0, 0.0, 0.0];
            world.tick(0.1);
            world.object_mut(hero).expect("hero").position = inside_point(trigger);
            world.tick(0.1);
            assert_eq!(
                world.debug_plot_flag(PLOT, flag),
                Some(true),
                "the hero on the {} trigger at {x},{y} sets flag {flag}: {:?}",
                trigger.tag,
                world.stats().errors
            );
        }
    }

    /// Real data: a Redcliffe trigger given the `trigger_core` script and a destination (the
    /// variables the area data gives transition triggers). Walking the hero in runs `trigger_core`,
    /// which asks for the transition through `DoAreaTransition`.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_walk_into_a_trigger_that_names_a_destination_asks_for_the_transition() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node("arl100ar_redcliffe_village")
            .expect("area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("area");
        let trigger = area
            .triggers
            .iter()
            .find(|t| t.active && !t.geometry.is_empty())
            .expect("an active trigger")
            .clone();

        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.enter_area(&area).expect("enter area");
        world.tick(0.1);

        let id = world
            .area_instances()
            .into_iter()
            .find(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.object_type == object_type::TRIGGER && o.tag == trigger.tag)
            })
            .expect("the trigger object");
        {
            let object = world.object_mut(id).expect("trigger object");
            object.script = Some("trigger_core".to_string());
            object.vars.set(
                "TRIGGER_AT_DEST_TAG",
                nwscript::Variable::String("lot100wp_start".to_string()),
            );
            object.vars.set(
                "TRIGGER_AT_DEST_AREA_TAG",
                nwscript::Variable::String("lot100ar_lothering".to_string()),
            );
        }
        // Entering Redcliffe starts game_intro (213 s), and the play layer holds the talks while it plays (ops.rs).
        // End it first, as the player's skip does; its end script is not run here.
        world.end_cutscene();
        world.object_mut(hero).expect("hero").position = centre(&trigger);
        world.tick(0.1);

        let requests = world.take_requests();
        eprintln!("requests: {requests:?}");
        eprintln!("VM errors: {:?}", world.stats().errors);
        assert!(
            requests.iter().any(|r| r.routine == "DoAreaTransition"
                && r.args.first()
                    == Some(&nwscript::Variable::String("lot100ar_lothering".into()))),
            "the trigger asks for the transition"
        );
    }
}
