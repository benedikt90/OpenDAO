//! The melee ring: where the attackers of one creature stand.
//!
//! Verified from `DAOrigins.exe` (the creature's melee ring component at `creature + 0xb44`, a vector of rings of
//! 0x50-byte records, built by `0x6ac2a0` and filled by `0x7cb400`):
//! - A creature has one ring, plus one more for each body part the tables `MeleeRing1` .. `MeleeRing9` (m2da ids
//!   125 to 133) list for its appearance (the dragons and the archdemon; ported in pass 777, see below).
//! - Ring 0 has 40 slots (the ints at `0xb230f8` are 40 and then the table ids 125 to 133), 9 degrees apart
//!   (`360 / 40`, `0x7cb400`), at a radius of `1.2 + 0.6 * clamp(MeleeRingOffset, -0.5, 0.5)` plus 0.1
//!   (`0x6ac2a0` reads the `MeleeRingOffset` column of the appearance table, hash `0xed58b0c9`, clamps it with the
//!   constant 0.5 at `0xc02204`, scales by 0.6 (`0xb0f500`) and adds 1.2 (`0xafebc0`); `0x7cb400` adds 0.1 (`0xae7d70`)).
//! - The appearance's `MeleeRingDisabledStart` and `MeleeRingDisabledEnd` (degrees) mark an arc of slots as disabled
//!   (`0x7cb240` sets the byte at record `+0x8`), and `0x6ac510` marks a slot blocked (record `+0x9`) when a query from
//!   the slot position to the creature fails (`0xa46fc0`). Only the Broodmother and the dragons use the arc.
//! - An attacker asks the target for the slot nearest to itself (`0x6a4ea0`, `0x7cc1a0`) and walks to that position.
//!
//! Body-part rings (pass 777): `0x6ac2a0` builds ring 0 and then, for each of the nine tables with a row for the appearance,
//! another ring (`0x7ccc30`, the same `0x7cb400` slot fill) with the same radius formula but no `MeleeRingOffset` (record
//! `+0x24` stays 0). Guessed: the ring is centred on the hook of the creature's model with that body part (`CrustID`),
//! the hook offsets below were read from the MMH of the two models (`cn_bdy_hdga_0`, `cn_dwg_adma_0`; both have the
//! same four), the radius is `BASE_RADIUS` plus the table's `Radius`, the disabled arc is in degrees from the model's
//! +X, counter-clockwise, turned with the creature, and an attacker takes the nearest free slot of the ring whose
//! centre is nearest to it. With body-part rings, ring 0 is not used (its slots would lie inside the dragon).
//!
//! Guessed (not read from the exe): how many slots an attacker occupies. Here an attacker takes
//! `ceil(PerSpace / (radius * 9 degrees))` neighbouring slots, `PerSpace` being the appearance's column of that name
//! (0.2 for a large rat, 0.35 for a human or an elf, 0.45 for the dog). With these numbers the ring holds 40 rats or
//! about 13 humans, so six rats do fit around the dog: the engine's ring does not cap the swarm at a few attackers.
//! An attacker that finds no free run of slots waits outside the ring ([`WAIT_DISTANCE`] beyond it).

use crate::det::HashMap;
use nwscript::ObjectId;

use crate::world::World;

/// Slots in a ring (verified).
pub const RING_SLOTS: usize = 40;
/// The radius of a ring at offset 0 (verified: 1.2 plus 0.1).
pub const BASE_RADIUS: f32 = 1.3;
/// What `MeleeRingOffset` (clamped to +-0.5) scales (verified).
pub const OFFSET_SCALE: f32 = 0.6;
/// `PerSpace` when the appearance has no row (the human's).
const DEFAULT_PER_SPACE: f32 = 0.35;
/// A claim is dropped when its attacker is this far from the target (metres): it has left the fight.
const CLAIM_RANGE: f32 = 8.0;
/// How far outside the ring an attacker without a slot waits (a guess).
pub const WAIT_DISTANCE: f32 = 1.2;

/// The model-space offsets (x right, y front, metres) of the crust hooks of the dragon and archdemon models for body
/// parts 40 to 43 (front right, front left, back right, back left), read from their MMHs by walking the node tree
/// (the same four in `cn_bdy_hdga_0` and `cn_dwg_adma_0`).
const BODY_PART_HOOKS: [(i32, [f32; 2]); 4] = [
    (40, [3.9271, 2.6048]),
    (41, [-3.9271, 2.6048]),
    (42, [2.0662, -1.6490]),
    (43, [-2.0662, -1.6490]),
];

/// The model-space centre of a body part's ring, if the port knows the hook.
fn body_part_hook(part: i32) -> Option<[f32; 2]> {
    BODY_PART_HOOKS.iter().find(|h| h.0 == part).map(|h| h.1)
}

/// Whether slot `slot` of an extra ring lies in its disabled arc (`MeleeRingDisabledStart` .. `End`, degrees).
fn slot_disabled(ring: &ExtraRing, slot: usize) -> bool {
    let (start, end) = ring.disabled;
    if start == end {
        return false;
    }
    let angle = slot as f32 * 360.0 / RING_SLOTS as f32;
    let start = start.rem_euclid(360.0);
    let span = (end - ring.disabled.0).rem_euclid(360.0);
    (angle - start).rem_euclid(360.0) <= span
}

/// One extra ring of an appearance: the ring of a body part, from the tables `MeleeRing1` to `MeleeRing9`
/// (m2da ids 125 to 133, a row by appearance id). Dragons and the archdemon have them (NOTES, combat third pass).
#[derive(Clone, Debug, PartialEq)]
pub struct ExtraRing {
    /// The body part (`CrustID`): the crust the ring is round.
    pub body_part: i32,
    /// The ring's radius in metres (`Radius`).
    pub radius: f32,
    /// Whether the ring is updated every frame (`MeleeRingUpdateAlways`).
    pub update_always: bool,
    /// The disabled arc in degrees (`MeleeRingDisabledStart`, `MeleeRingDisabledEnd`); (0, 0) for none.
    pub disabled: (f32, f32),
}

/// The extra rings of appearance `appearance`, in the order of the tables (`MeleeRing1` first).
pub fn extra_rings(
    rm: &aurora::resman::ResMan,
    registry: &mut crate::script::funcs_m2da::TwoDaRegistry,
    appearance: i32,
) -> Vec<ExtraRing> {
    (125..=133)
        .filter_map(|sheet| {
            let table = crate::script::funcs_m2da::sheet_in(registry, rm, sheet, "")?;
            let row = table.find_row("ID", &appearance.to_string())?;
            Some(ExtraRing {
                body_part: row.int("CrustID"),
                radius: row.float("Radius"),
                update_always: row.int("MeleeRingUpdateAlways") != 0,
                disabled: (
                    row.float("MeleeRingDisabledStart"),
                    row.float("MeleeRingDisabledEnd"),
                ),
            })
        })
        .collect()
}

#[cfg(test)]
mod extra_ring_tests {
    use super::*;

    /// The archdemon (appearance 82) has four extra rings: front right, front left, back right, back left
    /// (body parts 40 to 43), the front ones with a disabled arc of 180 to 270 degrees (real data).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_archdemon_has_four_extra_rings() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut registry = crate::script::funcs_m2da::TwoDaRegistry::for_names(&names);
        let rings = extra_rings(&rm, &mut registry, 82);
        let parts: Vec<i32> = rings.iter().map(|r| r.body_part).collect();
        assert_eq!(parts, vec![40, 41, 42, 43], "{rings:?}");
        assert_eq!(rings[0].disabled, (180.0, 270.0));
        assert!(rings[0].update_always);
    }
}

/// A run of slots an attacker holds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Claim {
    attacker: ObjectId,
    /// 0 for the creature's ring, 1.. for the body-part rings in table order.
    ring: usize,
    /// The first slot of the run; the run goes on through the following slots, wrapping at [`RING_SLOTS`].
    first: usize,
    count: usize,
}

/// The ring data of an appearance row: `PerSpace` and `MeleeRingOffset`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shape {
    per_space: f32,
    offset: f32,
}

/// The state of the melee rings, kept on the world.
#[derive(Default)]
pub struct MeleeState {
    /// The slots held around each target.
    claims: HashMap<ObjectId, Vec<Claim>>,
    /// The ring data by appearance row.
    shapes: HashMap<i32, Shape>,
    /// The body-part rings by appearance row.
    pub(crate) extras: HashMap<i32, Vec<ExtraRing>>,
}

impl MeleeState {
    pub(crate) fn forget(&mut self, id: ObjectId) {
        self.claims.remove(&id);
        for claims in self.claims.values_mut() {
            claims.retain(|c| c.attacker != id);
        }
    }

    /// The slots held around `target`, as `(attacker, first, count)`.
    pub fn held(&self, target: ObjectId) -> Vec<(ObjectId, usize, usize)> {
        self.claims
            .get(&target)
            .map(|v| v.iter().map(|c| (c.attacker, c.first, c.count)).collect())
            .unwrap_or_default()
    }

    /// Hand out a free run of `count` slots of ring `ring` around `target` to `attacker`, as near to slot `want` as
    /// one is, never over a slot `disabled` names. The attacker keeps a run it holds (on any ring). None when the
    /// ring has no free run of that size.
    fn claim(
        &mut self,
        target: ObjectId,
        attacker: ObjectId,
        ring: usize,
        want: usize,
        count: usize,
        disabled: &dyn Fn(usize) -> bool,
    ) -> Option<usize> {
        let claims = self.claims.entry(target).or_default();
        if let Some(held) = claims.iter().find(|c| c.attacker == attacker) {
            return Some(held.first);
        }
        let count = count.clamp(1, RING_SLOTS);
        let taken = |slot: usize| {
            disabled(slot)
                || claims
                    .iter()
                    .any(|c| c.ring == ring && (slot + RING_SLOTS - c.first) % RING_SLOTS < c.count)
        };
        // Look outward from the wanted slot, one step each way, for the nearest free run
        for step in 0..=RING_SLOTS / 2 {
            for first in [
                (want + step) % RING_SLOTS,
                (want + RING_SLOTS - step) % RING_SLOTS,
            ] {
                if (0..count).all(|i| !taken((first + i) % RING_SLOTS)) {
                    claims.push(Claim {
                        attacker,
                        ring,
                        first,
                        count,
                    });
                    return Some(first);
                }
            }
        }
        None
    }
}

/// The position of slot `slot` (the middle of a run of `count`) of a ring of `radius` around `center`.
pub fn slot_position(
    center: [f32; 3],
    radius: f32,
    first: usize,
    count: usize,
    facing: f32,
) -> [f32; 3] {
    let middle = first as f32 + (count as f32 - 1.0) * 0.5;
    let angle = facing + middle * std::f32::consts::TAU / RING_SLOTS as f32;
    [
        center[0] + radius * angle.cos(),
        center[1] + radius * angle.sin(),
        center[2],
    ]
}

/// The slot nearest to the bearing `angle` (radians, from the target).
fn slot_for_angle(angle: f32) -> usize {
    let turns = angle.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU;
    ((turns * RING_SLOTS as f32).round() as usize) % RING_SLOTS
}

/// Where an attacker should stand.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// The position of the slot the attacker holds.
    Slot([f32; 3]),
    /// The ring is full: wait here.
    Wait([f32; 3]),
}

impl Place {
    pub fn point(self) -> [f32; 3] {
        match self {
            Place::Slot(p) | Place::Wait(p) => p,
        }
    }
}

impl World {
    /// The ring data of the appearance of creature `id`.
    fn melee_shape(&mut self, id: ObjectId) -> Shape {
        let appearance = crate::script::funcs_state::appearance_of(self, id);
        if let Some(&shape) = self.melee.shapes.get(&appearance) {
            return shape;
        }
        let rm = self.resources.clone();
        let shape = crate::script::funcs_m2da::sheet_in(&mut self.script.twodas, &rm, 2, "")
            .and_then(|table| {
                let row = table.find_row("ID", &appearance.to_string())?;
                Some(Shape {
                    per_space: row.float("PerSpace"),
                    offset: row.float("MeleeRingOffset"),
                })
            })
            .unwrap_or(Shape {
                per_space: DEFAULT_PER_SPACE,
                offset: 0.0,
            });
        self.melee.shapes.insert(appearance, shape);
        shape
    }

    /// The body radius the party follow test uses for `id` (the engine's vcall +0x9c; the appearance's `PerSpace`
    /// stands in).
    pub(crate) fn body_radius(&mut self, id: ObjectId) -> f32 {
        self.melee_shape(id).per_space
    }

    /// The radius of the melee ring of `target`.
    pub fn melee_ring_radius(&mut self, target: ObjectId) -> f32 {
        BASE_RADIUS + OFFSET_SCALE * self.melee_shape(target).offset.clamp(-0.5, 0.5)
    }

    /// The slot positions `attacker` should walk to for a melee attack on `target`: the position of its slot on
    /// the target's ring (taken at the bearing it comes from when it first asks), or a waiting position outside
    /// the ring when every run is held. The claim lasts while the attacker keeps attacking and stays near.
    pub fn melee_place(&mut self, attacker: ObjectId, target: ObjectId) -> Option<Place> {
        let center = self.object(target)?.position;
        let from = self.object(attacker)?.position;
        self.drop_stale_claims(target, center);
        let radius = self.melee_ring_radius(target);
        let per_space = self.melee_shape(attacker).per_space.max(0.05);
        let step = radius * std::f32::consts::TAU / RING_SLOTS as f32;
        let count = (per_space / step).ceil().max(1.0) as usize;
        let bearing = (from[1] - center[1]).atan2(from[0] - center[0]);
        let want = slot_for_angle(bearing);
        if let Some(place) = self.body_part_place(attacker, target, from, count) {
            return Some(place);
        }
        match self
            .melee
            .claim(target, attacker, 0, want, count, &|_| false)
        {
            Some(first) => {
                let held = self
                    .melee
                    .claims
                    .get(&target)
                    .and_then(|v| v.iter().find(|c| c.attacker == attacker))
                    .map_or(count, |c| c.count);
                Some(Place::Slot(slot_position(center, radius, first, held, 0.0)))
            }
            None => {
                let wait = radius + WAIT_DISTANCE;
                Some(Place::Wait([
                    center[0] + wait * bearing.cos(),
                    center[1] + wait * bearing.sin(),
                    center[2],
                ]))
            }
        }
    }

    /// The body-part rings of creature `id`'s appearance that the port can place (a hook offset is known).
    fn body_part_rings(&mut self, id: ObjectId) -> Vec<(ExtraRing, [f32; 2])> {
        let appearance = crate::script::funcs_state::appearance_of(self, id);
        if !self.melee.extras.contains_key(&appearance) {
            let rm = self.resources.clone();
            let rings = extra_rings(&rm, &mut self.script.twodas, appearance);
            self.melee.extras.insert(appearance, rings);
        }
        self.melee.extras[&appearance]
            .iter()
            .filter_map(|r| Some((r.clone(), body_part_hook(r.body_part)?)))
            .collect()
    }

    /// The place of `attacker` on one of `target`'s body-part rings (dragons, the archdemon), or None for a creature
    /// without them. The ring whose centre is nearest to the attacker is tried first; a ring with no free run sends
    /// it to the next, and when every ring is full it waits outside the nearest.
    fn body_part_place(
        &mut self,
        attacker: ObjectId,
        target: ObjectId,
        from: [f32; 3],
        count: usize,
    ) -> Option<Place> {
        let rings = self.body_part_rings(target);
        if rings.is_empty() {
            return None;
        }
        let object = self.object(target)?;
        let centre = object.position;
        let [fx, fy, _] = crate::facing::forward(object.orientation);
        // The yaw that turns the model's +Y onto the creature's front
        let yaw = (-fx).atan2(fy);
        let (sin, cos) = yaw.sin_cos();
        let turn = |x: f32, y: f32| [x * cos - y * sin, x * sin + y * cos];
        let ring_centre = |i: usize| {
            let [dx, dy] = turn(rings[i].1[0], rings[i].1[1]);
            [centre[0] + dx, centre[1] + dy, centre[2]]
        };
        let place_of = |ring: usize, first: usize, count: usize| {
            let radius = BASE_RADIUS + rings[ring].0.radius;
            Place::Slot(slot_position(ring_centre(ring), radius, first, count, yaw))
        };
        // A run held already stays
        if let Some(c) = self
            .melee
            .claims
            .get(&target)
            .and_then(|v| v.iter().find(|c| c.attacker == attacker))
        {
            if c.ring >= 1 && c.ring <= rings.len() {
                return Some(place_of(c.ring - 1, c.first, c.count));
            }
        }
        let distance = |i: usize| {
            let c = ring_centre(i);
            (from[0] - c[0]).hypot(from[1] - c[1])
        };
        let mut order: Vec<usize> = (0..rings.len()).collect();
        order.sort_by(|&a, &b| distance(a).total_cmp(&distance(b)));
        for &i in &order {
            let c = ring_centre(i);
            // The attacker's bearing from the ring's centre, in the model's frame
            let bearing = (from[1] - c[1]).atan2(from[0] - c[0]) - yaw;
            let ring = &rings[i].0;
            let disabled = |slot: usize| slot_disabled(ring, slot);
            if let Some(first) = self.melee.claim(
                target,
                attacker,
                i + 1,
                slot_for_angle(bearing),
                count,
                &disabled,
            ) {
                return Some(place_of(i, first, count));
            }
        }
        // Every ring is full: wait outside the nearest
        let nearest = order[0];
        let c = ring_centre(nearest);
        let wait = BASE_RADIUS + rings[nearest].0.radius + WAIT_DISTANCE;
        let bearing = (from[1] - c[1]).atan2(from[0] - c[0]);
        Some(Place::Wait([
            c[0] + wait * bearing.cos(),
            c[1] + wait * bearing.sin(),
            centre[2],
        ]))
    }

    /// The attackers that hold a slot of `target`'s ring between the angles `from` and `to` (degrees, counted from the
    /// ring's slot 0 as [`slot_position`] places it), in slot order from the first slot of the range, each once. A
    /// range of 360 degrees or more is the whole ring. With `hostile` the ones the target is not hostile to are
    /// dropped (`GetCreaturesInMeleeRing`, 0x6712f0).
    pub fn melee_ring_occupants(
        &mut self,
        target: ObjectId,
        from: f32,
        to: f32,
        hostile: bool,
    ) -> Vec<ObjectId> {
        let step = 360.0 / RING_SLOTS as f32;
        let first = (from.rem_euclid(360.0) / step).floor() as usize % RING_SLOTS;
        let span = ((to - from).clamp(0.0, 360.0) / step).ceil() as usize;
        let held = self.melee.held(target);
        let mut out = Vec::new();
        for i in 0..span.min(RING_SLOTS) {
            let slot = (first + i) % RING_SLOTS;
            let Some(&(attacker, _, _)) = held
                .iter()
                .find(|&&(_, start, count)| (slot + RING_SLOTS - start) % RING_SLOTS < count)
            else {
                continue;
            };
            if !out.contains(&attacker) {
                out.push(attacker);
            }
        }
        if hostile {
            out.retain(|&id| self.hostility(target, id) == Some(crate::ai::HOSTILE));
        }
        out
    }

    /// Release the slots `attacker` holds (its attack ended).
    pub fn melee_release(&mut self, attacker: ObjectId) {
        for claims in self.melee.claims.values_mut() {
            claims.retain(|c| c.attacker != attacker);
        }
    }

    /// Drop the claims around `target` whose attacker is gone, down, far away or no longer attacking `target`.
    fn drop_stale_claims(&mut self, target: ObjectId, center: [f32; 3]) {
        let Some(claims) = self.melee.claims.get(&target) else {
            return;
        };
        let stale: Vec<ObjectId> = claims
            .iter()
            .map(|c| c.attacker)
            .filter(|&a| {
                let near = self.object(a).is_some_and(|o| {
                    (o.position[0] - center[0]).hypot(o.position[1] - center[1]) <= CLAIM_RANGE
                });
                !near || self.is_down(a) || !self.is_attacking(a, target)
            })
            .collect();
        if stale.is_empty() {
            return;
        }
        if let Some(claims) = self.melee.claims.get_mut(&target) {
            claims.retain(|c| !stale.contains(&c.attacker));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disabled_arc_covers_its_slots_and_wraps_below_zero() {
        let ring = |start, end| ExtraRing {
            body_part: 40,
            radius: 0.3,
            update_always: true,
            disabled: (start, end),
        };
        // 180 to 270 degrees: slots 20 to 30
        let fr = ring(180.0, 270.0);
        assert!(!slot_disabled(&fr, 19) && slot_disabled(&fr, 20) && slot_disabled(&fr, 30));
        assert!(!slot_disabled(&fr, 31));
        // -90 to 0 is 270 to 360: slots 30 to 39 and 0
        let br = ring(-90.0, 0.0);
        assert!(slot_disabled(&br, 35) && slot_disabled(&br, 0) && !slot_disabled(&br, 1));
        // No arc
        assert!(!slot_disabled(&ring(0.0, 0.0), 5));
    }

    fn id(n: u32) -> ObjectId {
        ObjectId(n)
    }

    #[test]
    fn the_nearest_free_run_is_handed_out_and_a_full_ring_refuses() {
        let mut state = MeleeState::default();
        let target = id(1);
        // Two attackers coming from the same bearing take neighbouring runs
        assert_eq!(state.claim(target, id(2), 0, 0, 2, &|_| false), Some(0));
        let second = state.claim(target, id(3), 0, 0, 2, &|_| false).unwrap();
        assert!(second == 2 || second == RING_SLOTS - 2, "{second}");
        // An attacker keeps the run it holds
        assert_eq!(state.claim(target, id(2), 0, 20, 2, &|_| false), Some(0));
        // Twenty runs of two fill the ring
        for n in 4..22 {
            state.claim(target, id(n), 0, 0, 2, &|_| false).unwrap();
        }
        assert_eq!(state.claim(target, id(30), 0, 0, 2, &|_| false), None);
        // Releasing frees the run
        state.forget(id(2));
        assert!(state.claim(target, id(30), 0, 0, 2, &|_| false).is_some());
    }

    #[test]
    fn slot_positions_lie_on_the_ring() {
        let p = slot_position([5.0, 5.0, 1.0], 1.3, 10, 1, 0.0);
        let r = (p[0] - 5.0).hypot(p[1] - 5.0);
        assert!((r - 1.3).abs() < 1e-5);
        assert_eq!(p[2], 1.0);
        assert_eq!(slot_for_angle(0.0), 0);
        assert_eq!(slot_for_angle(std::f32::consts::PI), RING_SLOTS / 2);
        assert_eq!(slot_for_angle(-std::f32::consts::FRAC_PI_2), 30);
    }
}
