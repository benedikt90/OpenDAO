//! Placeable traps: the detection a party member makes of a trap placeable, the disarm, and the trap going off
//! when a creature walks onto it.
//!
//! What the shipped scripts do (verified by reading `placeable_core`'s dispatch, see NOTES "Traps"):
//! - A trap placeable's EventScript is `placeable_core`. Its ENTER (8) branch runs `sys_traps_h.Trap_HandleEventEnter`,
//!   which discards the event when the trap is disarmed (`PLC_TRAP_DEACTIVATE`) or when it was not made by the
//!   trap's area of effect. Its USE branch runs the action the placeable offers (`GetPlaceableAction`).
//! - `SetTrapDetected` (416) sets the native marker on the trap (`placeable_core` calls it).
//! - The trap's kind and effect are its `PLC_TRAP_TYPE` variable, a row ID of the `traps` table.
//! - The disarm and the detection rolls are made by the ability scripts (`skill_trap`, events 1005 to 1007), and
//!   the disarm difficulty is the UTP `TrapDisarm` (`trap_difficulty`).
//!
//! What the port does here: it decides *when* a trap is seen by its scripts, which the engine's own code does and
//! the scripts do not. The hero (with ability 4020) within [`DETECT_RANGE`] of an undetected trap finds it when its score reaches
//! the trap's difficulty (see [`World::detect_by_party`]), then `PLC_TRAP_DETECTED` is set and a floaty message shows. A creature that comes within
//! [`TRIGGER_RANGE`] of a trap is entered on it: ENTER (8) is fired once per entry, and the script makes the trap go
//! off. A blade is not entered by range: its contact is the 16 path (see the header below). The trap's offered action then follows the detection (`placeable::use_action`): a detected trap offers
//! Disarm, an undetected one Trigger Trap.
//!
//! The ENTER range is the trap's own area of effect (pass 638, read from `placeable_core` 0x26F8D and the tables):
//! `PLC_TRAP_AOE` if set, else the `AOE_Index` column of the `traps` row (2da 182) of `PLC_TRAP_TYPE`, names a row of
//! `persistent`: `C` a circle of `Radius` (5: 1.0, 12: 0.5, 13: 2.0, 21: 1.5, 205: 2.5), `R` a rectangle of `Width` by
//! `Length` (6, the tripwire: 0.2 by 4.5; 7: 2 by 2; 19: 0.2 by 8). A row of 0 makes no area of effect, so that trap is
//! never entered. The rectangle's corners are `+-Length/2` along the zone's local x and `+-Width/2` along its facing
//! (the creator `0x7e60d0` calls the corner builder `0x7e4730` with `(Length/2, Width/2)` as the local (x, y) offset,
//! local y being the +Y axis the facing rotates), the test is `0x7e4810`. Guessed: the height is ignored (the exe's
//! sphere test runs in 3D first), and the trap placeable's own facing is the zone's.
//!
//! The engine has a second trap path, which the port sends for the blades only: TRAP_TRIGGERED (16). The physics trigger reporter's
//! contact callback (`CPhysicsTriggerReporter`, vtable 0xb0d9c0, callback 0x7e96b0) sends it with `0x74f900` to the
//! placeable a creature's body begins to touch (read from its flag tests: 0x10 on the creature's body, 0x4 on the
//! placeable's, bit 1 of the last argument; what the flags are named is inferred), whichever creature it is, with the creature as object 0 and the contact point as location 0.
//! `placeable_core` runs `sys_traps_h.Trap_HandleEventTriggered` for it, which applies the `traps` row of the trap
//! (412 for placeable appearance 38, 413 for 35, any other appearance is logged "Unhandled placeable appearance")
//! to the creature at once. ENTER (8) is the other path: the script discards it unless the trap's own area of effect
//! made it. So 16 is not a rename of this module's ENTER; it is the touch of the trap's body, and for the same
//! contact the callback's mirrored branch (the two bodies in the other order) sends PLACEABLE_COLLISION (77), see
//! [`World::tick_placeable_collisions`]; that both orders occur for one contact is a guess.
//! The port sends 16 for the blades, the placed traps of appearance 35 and 38 ([`World::tick_blade_contacts`]): a
//! creature whose box contact with a blade begins, once per creature per contact. Guessed: that the blade's body is
//! the 0x4 one (its PHY shape `blade02` carries the PLACEABLES group tag, `physics::group`), and that 16 is not gated
//! by `EnableCollisionEvent` (the blades' rows have 0; what does gate it is not decoded). The other traps' PHYs are not read.
//!
//! Which placeables have a body that reports contacts: those whose `placeable_types` row sets `EnableCollisionEvent`
//! (the column's only reader in the exe is the placeable's physics setup, 0x74f7a0). Five rows do: 159, 162, 233 and 272
//! (invisible area transitions) and 523 (an invisible static object). Contact with any other placeable sends nothing.

use std::collections::{BTreeMap, BTreeSet};

use nwscript::{ObjectId, Variable};

use crate::events::{Event, EventType};
use crate::rules::stats::PROPERTY_TOTAL;
use crate::rules::tables::CUNNING;
use crate::script::funcs_query::placeable_int;
use crate::world::{object_type, World};

/// Metres from the hero within which an undetected trap is scanned for, before the rank bonus (`player_core`'s trap scan
/// 0xE7BD: `GetObjectsInShape` of radius 10.0 plus 1.0 for each of the abilities 100001 to 100004 the hero holds).
pub const DETECT_RANGE: f32 = 10.0;

/// The effect type `Trap_TryDetectTrap` adds 10 to the score for (`player_core` 0xEEDE).
const DETECT_BOOST_EFFECT: i32 = 1066;

/// Metres from a trigger plate within which a creature is entered on it. Guessed (a plate's area of effect is set in
/// the area data, not read). A trap uses its own area of effect, see [`TrapZone`].
pub const TRIGGER_RANGE: f32 = 1.0;

/// The shape of a trap's area of effect (a `persistent` row): `C` a circle, `R` a rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrapZone {
    Circle(f32),
    /// `width` along the trap's facing, `length` across it.
    Rect {
        width: f32,
        length: f32,
    },
}

impl TrapZone {
    /// Whether the offset `d` (x, y) from the trap, whose facing is `forward`, lies inside (the edge counts, `0x7e4810`).
    pub fn contains(self, d: [f32; 2], forward: [f32; 2]) -> bool {
        match self {
            TrapZone::Circle(radius) => d[0].hypot(d[1]) <= radius,
            TrapZone::Rect { width, length } => {
                let norm = forward[0].hypot(forward[1]);
                if norm < 1e-4 {
                    return false;
                }
                let f = [forward[0] / norm, forward[1] / norm];
                let along = d[0] * f[0] + d[1] * f[1];
                let across = d[0] * f[1] - d[1] * f[0];
                along.abs() <= width * 0.5 && across.abs() <= length * 0.5
            }
        }
    }
}

/// The variable a trap's detection is kept in (`SetTrapDetected`).
pub const DETECTED_VAR: &str = "PLC_TRAP_DETECTED";

/// The variable a disarmed trap has (`placeable_core`'s `PLC_TRAP_DEACTIVATE`).
pub const DISARMED_VAR: &str = "PLC_TRAP_DEACTIVATE";

/// The base type of a trap placeable (`placeable_basetypes` 7).
pub const TRAP_BASE_TYPE: i32 = 7;

/// The appearances of the blade traps (`placeable_types` rows 35, the pendulum and piercing blades, and 38, the
/// scything blade): the ones the contact callback sends TRAP_TRIGGERED (16) for, see [`World::tick_blade_contacts`].
pub const BLADE_APPEARANCES: [u32; 2] = [35, 38];

/// The trap state the world keeps for the current area.
#[derive(Debug, Default)]
pub(crate) struct TrapState {
    /// Whether each placeable is a trap, read once from its base type.
    kinds: BTreeMap<u32, bool>,
    /// The creatures standing on each trap at the last update (ENTER fires for a creature that is new there).
    on: BTreeMap<u32, BTreeSet<u32>>,
    /// Whether each placeable is a blade (its blueprint's appearance is one of [`BLADE_APPEARANCES`]), read once.
    blades: BTreeMap<u32, bool>,
    /// The creatures whose body touched each blade at the last update (TRAP_TRIGGERED fires for one that is new there).
    struck: BTreeMap<u32, BTreeSet<u32>>,
    /// Whether each placeable is a trigger plate (not a trap, but its appearance uses `StateCnt_Trap_Trigger`), read once.
    plates: BTreeMap<u32, bool>,
    /// The placeables PLACEABLE_COLLISION (77) was sent for: the exe's latch byte (placeable +0x6cd, set by `0x74daa0`),
    /// which nothing clears, so each placeable reports a touch by the hero once.
    collided: BTreeSet<u32>,
    /// Whether each placeable's appearance row sets `EnableCollisionEvent`, read once.
    collision_events: BTreeMap<u32, bool>,
}

fn flag(world: &World, id: ObjectId, name: &str) -> bool {
    matches!(
        world.object(id).and_then(|o| o.vars.get(name)),
        Some(Variable::Int(v)) if *v != 0
    )
}

impl World {
    /// Whether the placeable `id` is a trap (base type 7), read once and kept.
    pub(crate) fn is_trap(&mut self, id: ObjectId) -> bool {
        if let Some(&known) = self.traps.kinds.get(&id.0) {
            return known;
        }
        let trap =
            crate::script::funcs_audit::placeable_base_type(self, id) == Some(TRAP_BASE_TYPE);
        self.traps.kinds.insert(id.0, trap);
        trap
    }

    /// The area of effect of the trap `id` (see the module header): `PLC_TRAP_AOE`, else the `AOE_Index` of its
    /// `PLC_TRAP_TYPE` row in `traps`. `None` when that is 0 or names no `persistent` row.
    pub(crate) fn trap_zone(&mut self, id: ObjectId) -> Option<TrapZone> {
        let var = |world: &World, name: &str| match world.object(id).and_then(|o| o.vars.get(name))
        {
            Some(Variable::Int(v)) => *v,
            _ => 0,
        };
        let mut index = var(self, "PLC_TRAP_AOE");
        if index == 0 {
            let kind = var(self, "PLC_TRAP_TYPE");
            let table = self.twoda("traps")?;
            index = table.find_row("ID", &kind.to_string())?.int("AOE_Index");
        }
        if index <= 0 {
            return None;
        }
        let table = self.twoda("persistent")?;
        let row = table.find_row("ID", &index.to_string())?;
        match row.string("Shape") {
            "C" | "S" => Some(TrapZone::Circle(row.float("Radius"))),
            "R" => Some(TrapZone::Rect {
                width: row.float("Width"),
                length: row.float("Length"),
            }),
            _ => None,
        }
    }

    /// Whether the placeable `id` is a blade: its blueprint's `Appearance` is one of [`BLADE_APPEARANCES`], read once
    /// and kept.
    fn is_blade(&mut self, id: ObjectId) -> bool {
        if let Some(&known) = self.traps.blades.get(&id.0) {
            return known;
        }
        let resref = self
            .object(id)
            .map(|o| o.resref.clone())
            .unwrap_or_default();
        let appearance = self
            .blueprint(&resref, "utp", b"UTP ")
            .and_then(|utp| utp.top().get_uint("Appearance").ok().flatten())
            .map(|v| v as u32);
        let blade = appearance.is_some_and(|a| BLADE_APPEARANCES.contains(&a));
        self.traps.blades.insert(id.0, blade);
        blade
    }

    /// The creatures standing on the trap or trigger plate `id` (within its trigger range) at the last update: the
    /// creatures of its area of effect for the scripts (`GetCreaturesInAOE`). Empty for any other object.
    pub(crate) fn creatures_on_trap(&self, id: ObjectId) -> Vec<ObjectId> {
        self.traps
            .on
            .get(&id.0)
            .map(|set| {
                set.iter()
                    .map(|&c| ObjectId(c))
                    .filter(|&c| self.contains(c))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether the placeable `id` is a trigger plate: not a trap, but its appearance uses the trap trigger state
    /// (`StateCnt_Trap_Trigger`, as the pressure plates and the traps do). A plate is entered and left like a trap
    /// (ENTER and EXIT), but it is not detected or disarmed. Guessed: the engine's rule is not decoded.
    fn is_trigger_plate(&mut self, id: ObjectId) -> bool {
        if let Some(&known) = self.traps.plates.get(&id.0) {
            return known;
        }
        let plate = !self.is_trap(id)
            && crate::script::funcs_audit::placeable_state_controller(self, id).as_deref()
                == Some("StateCnt_Trap_Trigger");
        self.traps.plates.insert(id.0, plate);
        plate
    }

    /// Whether the placeable detection marker is on (native field 16259).
    pub fn trap_detected(&self, id: ObjectId) -> bool {
        self.object(id).is_some_and(|object| object.trap_detected)
    }

    /// Whether the trap `id` has been disarmed (`PLC_TRAP_DEACTIVATE`).
    pub fn trap_disarmed(&self, id: ObjectId) -> bool {
        flag(self, id, DISARMED_VAR)
    }

    /// Whether `id` is a trap a party member has found and not yet disarmed: the pointer shows the disarm cursor over it.
    pub fn found_trap(&mut self, id: ObjectId) -> bool {
        self.is_trap(id) && self.trap_detected(id) && !self.trap_disarmed(id)
    }

    /// Whether `id` is a trap no party member has found yet (it has no pointer of its own until then).
    pub fn trap_is_hidden(&mut self, id: ObjectId) -> bool {
        self.is_trap(id) && !self.trap_detected(id)
    }

    /// Advance the traps of the current area: detection by the party, and ENTER for a creature that comes
    /// inside the area of effect of a trap ([`TrapZone`]). Runs once per world tick.
    pub(crate) fn tick_traps(&mut self) {
        let area = self.current_area;
        let placeables: Vec<ObjectId> = self
            .objects_in_order()
            .into_iter()
            .filter(|&id| {
                self.object(id).is_some_and(|o| {
                    o.object_type & object_type::PLACEABLE != 0
                        && o.area.is_some()
                        && o.area == area
                })
            })
            .collect();
        let mut traps = Vec::new();
        let mut plates = Vec::new();
        for id in placeables {
            if self.is_trap(id) {
                traps.push(id);
            } else if self.is_trigger_plate(id) {
                plates.push(id);
            }
        }
        if traps.is_empty() && plates.is_empty() {
            return;
        }
        let party = self.party();
        // The party's scan is `player_core`'s HEARTBEAT2 branch, and the hero's heartbeat is one second (`InitHeartbeat(1.0)`
        // in its SPAWN branch, pass 662): a trap is looked for once a second, not on every tick.
        let second = self.now().as_secs();
        let scan_now = heartbeat_due(&mut self.trap_scan_second, second);
        let candidates: Vec<(ObjectId, [f32; 3])> = self
            .objects_in_order()
            .into_iter()
            .filter(|&id| self.may_trigger(id, area))
            .filter_map(|id| self.object(id).map(|o| (id, o.position)))
            .collect();
        let creatures: Vec<ObjectId> = candidates.iter().map(|(id, _)| *id).collect();
        self.tick_blade_contacts(&traps, &creatures);
        for trap in traps {
            if self.trap_disarmed(trap) {
                continue;
            }
            let Some(at) = self.object(trap).map(|o| o.position) else {
                continue;
            };
            if scan_now && !self.trap_detected(trap) && !flag(self, trap, DETECTED_VAR) {
                self.detect_by_party(trap, at, &party);
            }
            // A blade is struck by its contact (16, `tick_blade_contacts`); entering it by range too would hurt the same
            // creature twice in one touch. Guessed: that the blade's own AoE gives no ENTER (not decoded).
            if self.is_blade(trap) {
                continue;
            }
            // A trap whose script armed its zone (`Engine_ApplyEffectOnObject`, pass 734) is entered through that zone: its
            // ENTER has the trap as creator and the creature as target, which `Trap_HandleEventEnter` accepts. The
            // stand-in below (creator the creature) stays for a trap whose script has not armed one.
            if self.has_anchored_zone(trap) {
                continue;
            }
            let zone = self.trap_zone(trap);
            let forward = self.object(trap).map_or([0.0, 1.0], |o| {
                let f = crate::facing::forward(o.orientation);
                [f[0], f[1]]
            });
            let now: BTreeSet<u32> = candidates
                .iter()
                .filter(|(_, p)| {
                    zone.is_some_and(|z| z.contains([p[0] - at[0], p[1] - at[1]], forward))
                })
                .map(|(id, _)| id.0)
                .collect();
            let before = self
                .traps
                .on
                .insert(trap.0, now.clone())
                .unwrap_or_default();
            for &creature in now.difference(&before) {
                if self.contains(trap) && self.contains(ObjectId(creature)) {
                    self.fire(trap, EventType::ENTER, ObjectId(creature));
                }
            }
        }
        // A trigger plate: ENTER for a creature that comes within TRIGGER_RANGE, EXIT for one that goes away.
        for plate in plates {
            let Some(at) = self.object(plate).map(|o| o.position) else {
                continue;
            };
            let now: BTreeSet<u32> = candidates
                .iter()
                .filter(|(_, p)| horizontal_distance(*p, at) <= TRIGGER_RANGE)
                .map(|(id, _)| id.0)
                .collect();
            let before = self
                .traps
                .on
                .insert(plate.0, now.clone())
                .unwrap_or_default();
            for &creature in now.difference(&before) {
                if self.contains(plate) && self.contains(ObjectId(creature)) {
                    self.fire(plate, EventType::ENTER, ObjectId(creature));
                }
            }
            for &creature in before.difference(&now) {
                if self.contains(plate) && self.contains(ObjectId(creature)) {
                    self.fire(plate, EventType::EXIT, ObjectId(creature));
                }
            }
        }
    }

    /// PLACEABLE_COLLISION (77) for the hero touching a placeable that reports contacts (`EnableCollisionEvent`, see
    /// the module header), once per placeable (`0x74daa0`, called from the physics trigger reporter
    /// `CPhysicsTriggerReporter`'s contact callback `0x7e96b0` when a contact begins between the hero's body and the
    /// placeable's). The exe sends it only for the player character (`0x5d5ca0`), with the latch byte unset and the
    /// creature's field +0xb20 non-zero; the event's creator and object 0 are the hero, and the placeable receives
    /// it. `placeable_core` answers it with the area-exit prompt (`ShowPopup` 321167, "Gather your party and venture
    /// forth?") for an interactive placeable outside combat. The port has no contact events: the hero touches a
    /// placeable when its body reaches the placeable's box ([`World::placeables_touched_by`]; the play view feeds the
    /// boxes, headless worlds have none). Guessed: that stand-in for the physics contact (planar, the height is not
    /// compared), and the +0xb20 test, read as "the hero is up" (`may_trigger`; the field is an int the creature code
    /// compares with 0, 1, 2 and 4; its writer is not found).
    pub(crate) fn tick_placeable_collisions(&mut self) {
        let Some(hero) = self.hero() else {
            return;
        };
        if !self.may_trigger(hero, self.current_area) {
            return;
        }
        for placeable in self.placeables_touched_by(hero) {
            if !self.reports_contacts(placeable) {
                continue;
            }
            if self.traps.collided.insert(placeable.0) && self.contains(placeable) {
                let mut event = Event::new(EventType::PLACEABLE_COLLISION, hero, placeable);
                event.set_object(0, hero);
                self.dispatch(event);
            }
        }
    }

    /// TRAP_TRIGGERED (16) for a blade that a creature's body begins to touch (the module header). The contact is the
    /// blade's box against the creature's footprint (`placeables_touched_by`, the test the hero's PLACEABLE_COLLISION
    /// uses), once per creature per contact: `traps.struck` keeps who touched each blade at the last update, so a
    /// creature still in touch sends nothing and one that comes back sends it again. The creature is the creator and
    /// object 0. A disarmed blade is not sent it. Guessed: the box is the contact, not the blade's swing.
    fn tick_blade_contacts(&mut self, traps: &[ObjectId], creatures: &[ObjectId]) {
        let mut now: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        for &creature in creatures {
            for placeable in self.placeables_touched_by(creature) {
                if self.is_blade(placeable) {
                    now.entry(placeable.0).or_default().insert(creature.0);
                }
            }
        }
        for &blade in traps {
            if !self.is_blade(blade) {
                continue;
            }
            let touching = now.remove(&blade.0).unwrap_or_default();
            let before = self
                .traps
                .struck
                .insert(blade.0, touching.clone())
                .unwrap_or_default();
            if self.trap_disarmed(blade) {
                continue;
            }
            for &creature in touching.difference(&before) {
                if self.contains(blade) && self.contains(ObjectId(creature)) {
                    let mut event =
                        Event::new(EventType::TRAP_TRIGGERED, ObjectId(creature), blade);
                    event.set_object(0, ObjectId(creature));
                    self.dispatch(event);
                }
            }
        }
    }

    /// Whether the placeable `id` has a body that reports contacts (`EnableCollisionEvent`), read once and kept.
    fn reports_contacts(&mut self, id: ObjectId) -> bool {
        if let Some(&known) = self.traps.collision_events.get(&id.0) {
            return known;
        }
        let reports = crate::script::funcs_query::placeable_collision_event(self, id);
        self.traps.collision_events.insert(id.0, reports);
        reports
    }

    /// Whether creature `id` can set off a trap or plate in `area`: a creature of that area, the hero, or a party
    /// member. A follower has no area of its own (it is not removed with the area it is in), and it walks onto the
    /// pads with the hero: the pads of the Thaig's shield room are stood on by all three (Gorim, the scouts).
    fn may_trigger(&self, id: ObjectId, area: Option<ObjectId>) -> bool {
        let Some(o) = self.object(id) else {
            return false;
        };
        let creature = o.object_type & object_type::CREATURE != 0;
        let mine = o.area.is_some() && o.area == area;
        let hero = self.hero() == Some(id);
        let member = self.party().contains(&id);
        creature && (mine || hero || member) && !self.is_down(id) && !self.script.state.is_dead(id)
    }

    /// The hero's trap scan, as `player_core` makes it (pass 662, read from the disassembly: the SPAWN branch gives the hero
    /// `InitHeartbeat(1.0)`, the HEARTBEAT2 branch calls the scan 0xE7BD, `Trap_TryDetectTrap` is 0xEEDE). Only a hero that
    /// holds ability 4020 scans, in game mode 0 or 1, every second; it looks at the placeables within
    /// [`DETECT_RANGE`] plus one per rank held (100001 to 100004), at most ten, that have `PLC_TRAP_TYPE` above 0, are not
    /// detected, are active and in line of sight. The trap is found when the hero's score
    /// ([`World::disarm_score`], the same Cunning-and-rank term) `GEQ` the UTP `TrapDetection` (a difficulty above 1000
    /// is never found). No roll. Every party member that holds 4020 scans and effect 1066 adds 10 (pass 686). The scan runs once a second (`tick_traps`) and a
    /// finder must see the trap (`CheckLineOfSightObject`, player_core 0xEAE5; pass 711). Not modelled: the ten-object cap
    /// (`player_core` 0xE9DE, the loop ends at ten qualifying traps), and the script's check that the trap carries an effect (`GetEffects`
    /// on a placeable is empty in the port, so the script's own scan would never find a trap here: the port makes the
    /// scan itself). Before this pass the port rolled `random_below(100) >= 100 - difficulty` for any party member
    /// within 5 m (a stand-in); a hero without the skill found nothing in the script, and finds nothing now.
    fn detect_by_party(&mut self, trap: ObjectId, at: [f32; 3], party: &[ObjectId]) {
        // The script's scan is `player_core`'s, and every party member runs `player_core`: the hero first, then the
        // others in party order (pass 686; before, the hero alone scanned).
        let mut finders: Vec<ObjectId> = self.hero().into_iter().collect();
        for &p in party {
            if !finders.contains(&p) {
                finders.push(p);
            }
        }
        let difficulty = placeable_int(self, trap, "TrapDetection", |f| f.trap_detection);
        if difficulty > 1000 {
            return;
        }
        for finder in finders {
            if self.is_down(finder) || !self.knows_ability(finder, 4020) {
                continue;
            }
            let ranks = (1..=4)
                .filter(|&rank| self.knows_ability(finder, 100_000 + rank))
                .count() as f32;
            let near = self
                .object(finder)
                .is_some_and(|o| horizontal_distance(o.position, at) <= DETECT_RANGE + ranks);
            // `CheckLineOfSightObject(finder, trap)` is part of the script's candidate test (player_core 0xEAE5)
            if near
                && self.detect_score(finder) >= difficulty
                && crate::script::funcs_ai::objects_in_line_of_sight(self, finder, trap)
            {
                if let Some(o) = self.object_mut(trap) {
                    o.trap_detected = true;
                    o.vars.set(DETECTED_VAR, Variable::Int(1));
                }
                self.show_trap_found(trap, finder);
                return;
            }
        }
    }

    /// `Trap_TryDetectTrap`'s score (`player_core` 0xEEDE): the Disarm score ([`World::disarm_score`]) plus 10 under effect
    /// 1066 (read from the disassembly, pass 662; what the effect is was not traced).
    fn detect_score(&mut self, finder: ObjectId) -> i32 {
        let boosted = self
            .effect_summary(finder)
            .iter()
            .any(|&(kind, _)| kind == DETECT_BOOST_EFFECT)
            || crate::script::funcs_effects::worn_engine_effects(self, finder)
                .iter()
                .any(|e| e.spec.kind == DETECT_BOOST_EFFECT);
        self.disarm_score(finder) + if boosted { 10 } else { 0 }
    }

    /// The engine's own floaty over `object` for row `id` of `ui_messages` (4 "Miss!", 10 "Level Up!", 15 "Trap Detected!"
    /// ...): the text, colour and duration are the row's, and a disabled row shows nothing. The request is the one a
    /// script's `DisplayFloatyMessage` makes. Pass 749; the rows' senders are the port's choices (GUESSED, the exe's
    /// message sender was not traced).
    pub fn ui_message(&mut self, object: ObjectId, id: i32) {
        let Some(row) = self.rules.tables.ui_messages.get(&id).cloned() else {
            return;
        };
        if row.disabled {
            return;
        }
        let duration = if row.duration > 0.0 {
            row.duration
        } else {
            2.0
        };
        self.game.requests.push(crate::game_state::Request {
            routine: "DisplayFloatyMessage",
            args: vec![
                Variable::Object(object),
                Variable::String(row.text),
                Variable::Int(0),
                Variable::Int(row.colour),
                Variable::Float(duration),
            ],
        });
    }

    /// A floaty message above the hero, the same request a script's `DisplayFloatyMessage` makes (the player-facing refusal
    /// of an engine-side click that has no script, e.g. a world-map pin that cannot be travelled to).
    pub fn hero_floaty(&mut self, text: &str) {
        let Some(hero) = self.hero() else { return };
        self.game.requests.push(crate::game_state::Request {
            routine: "DisplayFloatyMessage",
            args: vec![
                Variable::Object(hero),
                Variable::String(text.to_string()),
                Variable::Int(0),
                Variable::Int(16_777_215),
                Variable::Float(2.0),
            ],
        });
    }

    /// The floaty message that a trap was found, above the trap. The text is a stand-in (the engine's string is
    /// not identified); the request is the same one the scripts make with `DisplayFloatyMessage`.
    fn show_trap_found(&mut self, trap: ObjectId, _finder: ObjectId) {
        if self.rules.tables.ui_messages.contains_key(&15) {
            self.ui_message(trap, 15);
            return;
        }
        self.game.requests.push(crate::game_state::Request {
            routine: "DisplayFloatyMessage",
            args: vec![
                Variable::Object(trap),
                Variable::String("Trap found".to_string()),
                Variable::Int(0),
                Variable::Int(16_777_215),
                Variable::Float(2.0),
            ],
        });
    }

    /// The Disarm score `placeable_core` gives `by` (subroutines 0xB199 and 0xB338, read from the disassembly, pass 592):
    /// 0 without ability 4020, else (Cunning - 10, not below 0) plus 10 for the best rank held (100001 to 100004 give
    /// 1 to 4). The script's own debug line calls it "Player score" and compares it with "Disarm Level".
    pub fn disarm_score(&mut self, by: ObjectId) -> i32 {
        if !self.knows_ability(by, 4020) {
            return 0;
        }
        let cunning = self.creature_property_read(by, CUNNING, PROPERTY_TOTAL);
        let rank = (1..=4)
            .rev()
            .find(|&rank| self.knows_ability(by, 100_000 + rank))
            .unwrap_or(0);
        (cunning - 10.0).max(0.0) as i32 + 10 * rank
    }

    /// The end of a Disarm USE (action 7) on trap `trap` by `by`. The script (`placeable_core`, 0x5403 to 0x56F1) scores
    /// the user and shows "Disarm failed" or plays the disarm sound, but nothing in it sets `PLC_TRAP_DEACTIVATE` or
    /// signals TRAP_DISARMED (17, whose handler `Trap_HandleEventDisarm` plays the sound, returns the trap kit and
    /// removes the trap): the exe must do that itself (not found, pass 592). The port does it when the score reaches the
    /// UTP's `TrapDisarm` difficulty (the script's `GEQ`). Returns whether the trap is disarmed.
    pub(crate) fn finish_disarm(&mut self, trap: ObjectId, by: ObjectId) -> bool {
        if self.trap_disarmed(trap) {
            return true;
        }
        let difficulty = placeable_int(self, trap, "TrapDisarm", |f| f.trap_disarm);
        if self.disarm_score(by) < difficulty {
            return false;
        }
        if let Some(o) = self.object_mut(trap) {
            o.vars.set(DISARMED_VAR, Variable::Int(1));
        }
        self.fire(trap, EventType::TRAP_DISARMED, by);
        self.ui_message(trap, 23);
        true
    }
}

/// The distance between two points on the ground (the height is not used for a trap's reach).
fn horizontal_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// Whether a one-second heartbeat is due: true the first time it is asked in each whole second of game time.
fn heartbeat_due(last: &mut u64, second: u64) -> bool {
    std::mem::replace(last, second) != second
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trap's area of effect holds the creatures on it at the last update, and only those still in the world (the
    /// pad's enter branch counts them: one means the entering creature is alone there).
    /// A follower (no area of its own) can set off a trap or plate of the area it is in; a creature of another area
    /// cannot.
    #[test]
    fn a_follower_with_no_area_can_set_off_a_plate_of_the_area() {
        use aurora::resman::ResMan;
        let mut world = World::new(std::sync::Arc::new(ResMan::new(
            aurora::hash::HashAlgo::Fnv64,
        )));
        let area = world.insert(crate::world::Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let hero = world.insert(crate::world::Object::new(object_type::CREATURE, "hero"));
        world.object_mut(hero).expect("hero").area = Some(area);
        world.set_hero_for_tests(hero);
        let follower = world.insert(crate::world::Object::new(object_type::CREATURE, "follower"));
        world.object_mut(follower).expect("follower").area = None;
        world.join_party(follower);
        let stranger = world.insert(crate::world::Object::new(object_type::CREATURE, "stranger"));
        world.object_mut(stranger).expect("stranger").area = None;
        assert!(
            world.may_trigger(follower, Some(area)),
            "a follower steps on the pads"
        );
        assert!(world.may_trigger(hero, Some(area)), "the hero does");
        assert!(
            !world.may_trigger(stranger, Some(area)),
            "a creature that is neither does not"
        );
    }

    #[test]
    fn a_trap_s_creatures_are_the_ones_standing_on_it() {
        use aurora::resman::ResMan;
        let mut world = World::new(std::sync::Arc::new(ResMan::new(
            aurora::hash::HashAlgo::Fnv64,
        )));
        let trap = world.insert(crate::world::Object::new(object_type::PLACEABLE, "trap"));
        let on = world.insert(crate::world::Object::new(object_type::CREATURE, "on"));
        let gone = world.insert(crate::world::Object::new(object_type::CREATURE, "gone"));
        assert!(world.creatures_on_trap(trap).is_empty(), "nobody on it yet");
        world
            .traps
            .on
            .insert(trap.0, [on.0, gone.0].into_iter().collect());
        world.remove(gone);
        assert_eq!(
            world.creatures_on_trap(trap),
            vec![on],
            "a removed creature is not on it"
        );
        assert!(
            world.creatures_on_trap(on).is_empty(),
            "a creature has no creatures on it"
        );
    }

    /// An area with a placeable of 2 by 2 metres at (4..6, 4..6) that reports contacts, and the hero 3 m from it.
    fn world_with_a_chest() -> (World, ObjectId, ObjectId) {
        let mut world = crate::world::test_world();
        let chest = world.insert(crate::world::Object::new(object_type::PLACEABLE, "chest"));
        // Not blocking: the invisible transitions have no cells in the navmesh, the box is all there is.
        world.set_placeable_box(chest, [4.0, 4.0, 0.0], [6.0, 6.0, 1.0], false, false, None);
        // `test_world` has no blueprints: the row's `EnableCollisionEvent` is stood in for.
        world.traps.collision_events.insert(chest.0, true);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.object_mut(hero).expect("hero").position = [1.5, 1.5, 0.0];
        (world, hero, chest)
    }

    fn collisions(world: &World, chest: ObjectId) -> usize {
        world
            .dispatched
            .iter()
            .filter(|&&(to, ty)| to == chest && ty == EventType::PLACEABLE_COLLISION)
            .count()
    }

    /// PLACEABLE_COLLISION (77) is sent when the hero's body reaches a placeable's footprint, once per placeable (the
    /// exe's latch byte is never cleared), and not for a body that is only near.
    #[test]
    fn the_hero_touching_a_placeable_sends_a_collision_once() {
        let (mut world, hero, chest) = world_with_a_chest();
        world.tick_placeable_collisions();
        assert_eq!(collisions(&world, chest), 0, "far away");
        // 0.5 m from the chest's edge: the hero's body is 0.21 m
        world.object_mut(hero).expect("hero").position = [3.5, 4.5, 0.0];
        world.tick_placeable_collisions();
        assert_eq!(collisions(&world, chest), 0, "near, not touching");
        world.object_mut(hero).expect("hero").position = [3.85, 4.5, 0.0];
        world.tick_placeable_collisions();
        assert_eq!(collisions(&world, chest), 1, "touching");
        world.object_mut(hero).expect("hero").position = [1.5, 1.5, 0.0];
        world.tick_placeable_collisions();
        world.object_mut(hero).expect("hero").position = [3.85, 4.5, 0.0];
        world.tick_placeable_collisions();
        assert_eq!(collisions(&world, chest), 1, "the latch holds");
    }

    /// A placeable whose appearance row does not set `EnableCollisionEvent` has no body that reports contacts.
    #[test]
    fn a_placeable_that_reports_no_contacts_gets_no_collision() {
        let (mut world, hero, chest) = world_with_a_chest();
        world.traps.collision_events.insert(chest.0, false);
        world.object_mut(hero).expect("hero").position = [3.85, 4.5, 0.0];
        world.tick_placeable_collisions();
        assert_eq!(collisions(&world, chest), 0);
    }

    /// The exe sends 77 for the player character only (`0x74daa0` compares the creature with `0x5d5ca0`).
    #[test]
    fn another_creature_touching_a_placeable_sends_no_collision() {
        let (mut world, _hero, chest) = world_with_a_chest();
        let other = world.create_fake_pc();
        world.object_mut(other).expect("other").position = [3.85, 4.5, 0.0];
        world.tick_placeable_collisions();
        assert_eq!(collisions(&world, chest), 0);
    }

    fn struck(world: &World, blade: ObjectId) -> usize {
        world
            .dispatched
            .iter()
            .filter(|&&(to, ty)| to == blade && ty == EventType::TRAP_TRIGGERED)
            .count()
    }

    /// TRAP_TRIGGERED (16) is sent to a blade once per contact a creature begins: the hero and a second creature each
    /// get one, and one that stays in touch gets nothing more (the positions are the chest test's: 3.85 touches).
    #[test]
    fn a_creature_that_begins_to_touch_a_blade_sends_16_once_per_contact() {
        let (mut world, hero, blade) = world_with_a_chest();
        world.traps.blades.insert(blade.0, true);
        let other = world.create_fake_pc();
        world.object_mut(other).expect("other").position = [1.5, 1.5, 0.0];
        let creatures = [hero, other];
        world.tick_blade_contacts(&[blade], &creatures);
        assert_eq!(struck(&world, blade), 0, "nobody touches it");
        world.object_mut(hero).expect("hero").position = [3.85, 4.5, 0.0];
        world.tick_blade_contacts(&[blade], &creatures);
        assert_eq!(struck(&world, blade), 1, "the hero begins to touch it");
        world.tick_blade_contacts(&[blade], &creatures);
        assert_eq!(struck(&world, blade), 1, "still in touch: nothing new");
        world.object_mut(hero).expect("hero").position = [1.5, 1.5, 0.0];
        world.tick_blade_contacts(&[blade], &creatures);
        world.object_mut(hero).expect("hero").position = [3.85, 4.5, 0.0];
        world.tick_blade_contacts(&[blade], &creatures);
        assert_eq!(struck(&world, blade), 2, "a new contact after it left");
        world.object_mut(other).expect("other").position = [3.85, 4.6, 0.0];
        world.tick_blade_contacts(&[blade], &creatures);
        assert_eq!(
            struck(&world, blade),
            3,
            "the second creature's own contact"
        );
    }

    /// Only a blade (appearance 35 or 38) is sent it: a placeable that is not one, which the hero touches, is not.
    /// A disarmed blade is not.
    #[test]
    fn a_placeable_that_is_not_a_blade_or_is_disarmed_is_not_struck() {
        let (mut world, hero, chest) = world_with_a_chest();
        world.traps.blades.insert(chest.0, false);
        world.object_mut(hero).expect("hero").position = [3.85, 4.5, 0.0];
        world.tick_blade_contacts(&[chest], &[hero]);
        assert_eq!(struck(&world, chest), 0, "not a blade");
        world.traps.blades.insert(chest.0, true);
        world
            .object_mut(chest)
            .expect("chest")
            .vars
            .set(DISARMED_VAR, Variable::Int(1));
        world.tick_blade_contacts(&[chest], &[hero]);
        assert_eq!(struck(&world, chest), 0, "disarmed");
    }

    /// The area `area` of the install with the hero in it, and the box of each tagged placeable from its model's
    /// collision (the play view takes it from the model's draws; a headless world has no scene).
    fn real_area_with_boxes(
        area: &str,
        tags: &[&str],
    ) -> (World, ObjectId, Vec<(ObjectId, [f32; 3])>) {
        use crate::campaigns::Campaigns;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let rm = std::sync::Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found.campaign("Single Player").expect("campaign");
        let node = campaign.area_node(area).expect("node");
        let area = crate::area::load_area(&rm, &node.area, &node.environment).expect("area");
        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.set_perception(false);
        world.load_module(campaign).expect("module");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.enter_area(&area).expect("enter area");
        world.tick(0.1);
        let mut found = Vec::new();
        for tag in tags {
            let id = *world.objects_with_tag(tag).first().expect("the placeable");
            let placed = area
                .placeables
                .iter()
                .find(|p| p.tag == *tag)
                .expect("its instance");
            let appearance = placed.appearance.expect("an appearance");
            let table = world
                .script
                .twodas
                .merged(&rm, "placeable_types")
                .expect("placeable_types");
            let model = table
                .find_row("ID", &appearance.to_string())
                .expect("its row")
                .string("ModelName")
                .to_owned();
            let shape =
                crate::physics::placeable_shape(&rm, &model, placed.position, placed.orientation)
                    .expect("the model has a PHY");
            let (min, max) = shape.bounds().expect("a box");
            world.set_placeable_box(id, min, max, false, false, None);
            found.push((id, max));
        }
        (world, hero, found)
    }

    /// Stand the hero 0.05 m outside the box of `placeable` (the hero's body is at least 0.1 m), on its +x side.
    fn stand_beside(world: &mut World, hero: ObjectId, (placeable, max): (ObjectId, [f32; 3])) {
        let at = world.object(placeable).expect("placeable").position;
        world.object_mut(hero).expect("hero").position = [max[0] + 0.05, at[1], at[2]];
    }

    /// Real data: the hero that reaches Wynne's barrier (an invisible area transition, appearance 233, in the Circle
    /// Tower's first floor) sends it PLACEABLE_COLLISION, and its script `cir200ip_barrier` (one of the 30 that handle
    /// event 77) runs; touching it again sends nothing more. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_hero_reaching_wynne_s_barrier_runs_its_collision_script() {
        let (mut world, hero, placed) =
            real_area_with_boxes("cir200ar_tower_level_1", &["cir200ip_wynne_barrier"]);
        let barrier = placed[0].0;
        assert!(world.reports_contacts(barrier), "appearance 233 sets it");
        assert_eq!(collisions(&world, barrier), 0, "nobody is near it yet");
        let runs = |world: &World| {
            world
                .stats()
                .scripts
                .get("cir200ip_barrier")
                .copied()
                .unwrap_or(0)
        };
        let before = runs(&world);
        stand_beside(&mut world, hero, placed[0]);
        world.tick(0.1);
        assert_eq!(
            collisions(&world, barrier),
            1,
            "the hero touched the barrier"
        );
        assert!(runs(&world) > before, "its script ran for the event");
        world.tick(0.1);
        assert_eq!(collisions(&world, barrier), 1, "once");
    }

    /// Real data: the hero that walks into the dungeon door of Redcliffe Castle (an invisible area transition,
    /// appearance 233, `placeable_core`) makes it ask "Gather your party and venture forth?" (`ShowPopup` 321167),
    /// and asks once. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_hero_walking_into_an_area_exit_is_asked_to_leave() {
        let (mut world, hero, placed) =
            real_area_with_boxes("arl220ar_castle_main_floor", &["arl220ip_door_dungeon"]);
        let door = placed[0].0;
        let popups = |world: &mut World| {
            world
                .take_requests()
                .iter()
                .filter(|r| r.routine == "ShowPopup")
                .filter(|r| r.args.first() == Some(&Variable::Int(321167)))
                .count()
        };
        assert_eq!(popups(&mut world), 0, "nobody is near it yet");
        stand_beside(&mut world, hero, placed[0]);
        world.tick(0.1);
        assert_eq!(collisions(&world, door), 1, "the hero touched the door");
        assert_eq!(popups(&mut world), 1, "the exit asks the player");
        world.tick(0.1);
        assert_eq!(popups(&mut world), 0, "once");
    }

    /// Real data: the hero who walks into the piercing blade placed in the Ruined Temple (`urn200ip_pirecing_blade_1`,
    /// appearance 35) begins to touch it: TRAP_TRIGGERED is sent once, and the hero is hurt. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_hero_walking_into_a_placed_piercing_blade_is_struck_by_it() {
        let (mut world, hero, placed) =
            real_area_with_boxes("urn200ar_ruined_temple", &["urn200ip_pirecing_blade_1"]);
        let blade = placed[0].0;
        assert!(world.is_blade(blade), "appearance 35 is a blade");
        assert_eq!(struck(&world, blade), 0, "nobody is near it yet");
        // A fake hero has few hit points; start from a full 100 so the blow shows.
        world
            .rules
            .set_base(hero, crate::rules::tables::HEALTH, 100.0);
        world
            .rules
            .set_current(hero, crate::rules::tables::HEALTH, 100.0);
        stand_beside(&mut world, hero, placed[0]);
        world.tick(0.1);
        assert_eq!(struck(&world, blade), 1, "the hero touched the blade");
        let entered = world
            .dispatched
            .iter()
            .any(|&(to, ty)| to == blade && ty == EventType::ENTER);
        assert!(!entered, "the touch is the only hit (no ENTER by range)");
        world.tick(0.1);
        assert_eq!(struck(&world, blade), 1, "once");
        let health = world.rules.current(hero, crate::rules::tables::HEALTH);
        assert!(health < 100.0, "the blade hurt the hero: {health}");
        assert!(
            world.stats().errors.is_empty(),
            "{:?}",
            world.stats().errors
        );
    }

    /// Real data, pass 608: the `difficulty` column `TrapDmgScale` (0.5 Casual, 1.0 Normal, 1.25 Hardcore, 1.5
    /// Nightmare) reaches the trap's damage. No engine code reads it (the exe has neither the column's name nor its
    /// hash); the shipped scripts (`placeable_core`, `trap_fire`, `trap_gas_toxic`, ...) read it through
    /// `GetM2DAFloat(211, "TrapDmgScale", GetGameDifficulty())`. The same blade hurts a Nightmare hero three times as
    /// much as a Casual one. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_trap_hurts_more_at_a_higher_difficulty() {
        let mut loss = Vec::new();
        for difficulty in [0, 1, 3] {
            let (mut world, hero, placed) =
                real_area_with_boxes("urn200ar_ruined_temple", &["urn200ip_pirecing_blade_1"]);
            world.set_difficulty(difficulty);
            world
                .rules
                .set_base(hero, crate::rules::tables::HEALTH, 1000.0);
            world
                .rules
                .set_current(hero, crate::rules::tables::HEALTH, 1000.0);
            stand_beside(&mut world, hero, placed[0]);
            world.tick(0.1);
            world.tick(0.1);
            loss.push(1000.0 - world.rules.current(hero, crate::rules::tables::HEALTH));
        }
        eprintln!("blade damage at difficulty 0, 1, 3: {loss:?}");
        assert!(loss[0] > 0.0, "the blade hurts at Casual: {loss:?}");
        assert!(loss[0] < loss[1] && loss[1] < loss[2], "{loss:?}");
        assert!(
            (loss[2] / loss[1] - 1.5).abs() < 0.2 && (loss[0] / loss[1] - 0.5).abs() < 0.2,
            "damage follows TrapDmgScale 0.5 : 1.0 : 1.5, {loss:?}"
        );
    }

    /// Pass 662: the hero's scan finds a trap when its score reaches the trap's difficulty, from 10 m plus one per rank held,
    /// and only with ability 4020. No roll: the same inputs give the same answer.
    #[test]
    fn the_hero_finds_a_trap_when_its_score_reaches_the_difficulty() {
        use aurora::resman::ResMan;
        let mut world = World::new(std::sync::Arc::new(ResMan::new(
            aurora::hash::HashAlgo::Fnv64,
        )));
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let trap = world.insert(crate::world::Object::new(
            crate::world::object_type::PLACEABLE,
            "trap",
        ));
        world.object_mut(hero).unwrap().position = [12.0, 0.0, 0.0];
        world.rules.set_base(hero, CUNNING, 60.0);
        let scan = |world: &mut World, difficulty: i32| {
            world
                .object_mut(trap)
                .unwrap()
                .overrides
                .placeable_fields
                .trap_detection = Some(difficulty);
            world
                .object_mut(trap)
                .unwrap()
                .vars
                .set(DETECTED_VAR, Variable::Int(0));
            world.object_mut(trap).unwrap().trap_detected = false;
            world.detect_by_party(trap, [0.0; 3], &[]);
            world.trap_detected(trap)
        };
        assert!(!scan(&mut world, 30), "no ability 4020, no scan");
        world.grant_ability(hero, 4020);
        assert!(!scan(&mut world, 30), "12 m is outside 10 m with no rank");
        world.grant_ability(hero, 100_001);
        world.grant_ability(hero, 100_002);
        // Cunning 60 gives 50, two ranks held (the best is 2) add 20: a score of 70, in range at 10 + 2 m
        assert_eq!(world.disarm_score(hero), 70);
        assert!(scan(&mut world, 70), "the score reaches the difficulty");
        assert!(!scan(&mut world, 71), "one point short finds nothing");
        assert!(
            !scan(&mut world, 1001),
            "a difficulty above 1000 is never found"
        );
    }

    /// Pass 686: every party member that holds 4020 scans, not the hero alone, and effect 1066 adds 10 to the score.
    #[test]
    fn a_companion_with_the_skill_finds_a_trap_the_hero_cannot() {
        use aurora::resman::ResMan;
        let mut world = World::new(std::sync::Arc::new(ResMan::new(
            aurora::hash::HashAlgo::Fnv64,
        )));
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let friend = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "friend",
        ));
        let trap = world.insert(crate::world::Object::new(
            crate::world::object_type::PLACEABLE,
            "trap",
        ));
        world.object_mut(hero).unwrap().position = [30.0, 0.0, 0.0];
        world.object_mut(friend).unwrap().position = [5.0, 0.0, 0.0];
        world.rules.set_base(friend, CUNNING, 40.0);
        world.grant_ability(friend, 4020);
        world
            .object_mut(trap)
            .unwrap()
            .overrides
            .placeable_fields
            .trap_detection = Some(30);
        world.detect_by_party(trap, [0.0; 3], &[]);
        assert!(
            !world.trap_detected(trap),
            "a creature outside the party does not scan"
        );
        world.detect_by_party(trap, [0.0; 3], &[friend]);
        assert!(
            world.trap_detected(trap),
            "the companion's score 30 reaches 30"
        );
        assert_eq!(world.detect_score(friend), 30);
    }

    /// Pass 711: a finder must see the trap (`CheckLineOfSightObject`, `player_core` 0xEAE5): a wall between them hides a
    /// trap the finder's score would find, and the scan is the one-second heartbeat's, not every tick's.
    #[test]
    fn the_party_scan_needs_a_line_of_sight_and_runs_once_a_second() {
        use crate::physics::{Collision, NavGrid, NavMesh};
        use aurora::resman::ResMan;
        let mut world = World::new(std::sync::Arc::new(ResMan::new(
            aurora::hash::HashAlgo::Fnv64,
        )));
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let trap = world.insert(crate::world::Object::new(
            crate::world::object_type::PLACEABLE,
            "trap",
        ));
        world.object_mut(hero).unwrap().position = [8.0, 0.0, 0.0];
        world.rules.set_base(hero, CUNNING, 60.0);
        world.grant_ability(hero, 4020);
        world
            .object_mut(trap)
            .unwrap()
            .overrides
            .placeable_fields
            .trap_detection = Some(10);
        let wall =
            Collision::from_triangles(vec![[[4.0, -5.0, 0.0], [4.0, 5.0, 0.0], [4.0, 0.0, 10.0]]]);
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]);
        world.set_navmesh(NavMesh::from_parts(grid, wall));
        world.detect_by_party(trap, [0.0; 3], &[]);
        assert!(!world.trap_detected(trap), "a wall between them hides it");
        world.set_navmesh(NavMesh::from_parts(
            NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]),
            Collision::from_triangles(vec![]),
        ));
        world.detect_by_party(trap, [0.0; 3], &[]);
        assert!(world.trap_detected(trap), "in the open it is found");
        // the heartbeat: due once in each whole second
        let mut last = u64::MAX;
        assert!(heartbeat_due(&mut last, 0), "the first ask scans");
        assert!(!heartbeat_due(&mut last, 0), "not twice in one second");
        assert!(heartbeat_due(&mut last, 1), "the next second scans again");
    }

    /// The disarm cursor shows over a trap the party found and has not disarmed, and over nothing else: a plate, an
    /// undetected trap, a disarmed one, or a placeable that is no trap.
    #[test]
    fn the_disarm_cursor_is_over_a_found_trap_that_is_not_disarmed() {
        use aurora::resman::ResMan;
        let mut world = World::new(std::sync::Arc::new(ResMan::new(
            aurora::hash::HashAlgo::Fnv64,
        )));
        let trap = world.insert(crate::world::Object::new(
            crate::world::object_type::PLACEABLE,
            "trap",
        ));
        let plain = world.insert(crate::world::Object::new(
            crate::world::object_type::PLACEABLE,
            "door",
        ));
        world.traps.kinds.insert(trap.0, true);
        world.traps.kinds.insert(plain.0, false);
        assert!(!world.found_trap(trap), "not found yet");
        world
            .object_mut(trap)
            .unwrap()
            .vars
            .set(DETECTED_VAR, Variable::Int(1));
        assert!(
            !world.found_trap(trap),
            "the script local alone does not show a marker"
        );
        world.object_mut(trap).unwrap().trap_detected = true;
        assert!(world.found_trap(trap));
        world
            .object_mut(trap)
            .unwrap()
            .vars
            .set(DISARMED_VAR, Variable::Int(1));
        assert!(!world.found_trap(trap), "disarmed");
        world
            .object_mut(plain)
            .unwrap()
            .vars
            .set(DETECTED_VAR, Variable::Int(1));
        assert!(!world.found_trap(plain), "not a trap");
    }

    #[test]
    fn a_trap_zone_is_a_circle_or_a_tripwire_across_its_facing() {
        let circle = TrapZone::Circle(1.0);
        assert!(circle.contains([0.6, 0.8], [0.0, 1.0]), "the edge counts");
        assert!(!circle.contains([0.9, 0.9], [0.0, 1.0]));
        // The tripwire (persistent 6): 0.2 wide along the facing, 4.5 long across it.
        let wire = TrapZone::Rect {
            width: 0.2,
            length: 4.5,
        };
        assert!(wire.contains([2.0, 0.05], [0.0, 1.0]), "far along the wire");
        assert!(!wire.contains([2.4, 0.0], [0.0, 1.0]), "past its end");
        assert!(
            !wire.contains([0.0, 0.5], [0.0, 1.0]),
            "beside it, along the facing"
        );
        assert!(wire.contains([0.0, 2.0], [1.0, 0.0]), "turned a quarter");
        assert!(!wire.contains([0.0, 0.0], [0.0, 0.0]), "no facing, no zone");
    }

    #[test]
    fn horizontal_distance_ignores_height() {
        assert_eq!(horizontal_distance([0.0, 0.0, 0.0], [3.0, 4.0, 100.0]), 5.0);
    }

    /// Real data: a hero that walks onto the tripwire placed in Castle Redcliffe's main floor (a quiet area: combat
    /// AI and perception are off) is entered on it, the trap's script runs, and the hero is hurt. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_hero_who_walks_onto_a_placed_trap_is_entered_on_it() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;
        use crate::world::World;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node("arl220ar_castle_main_floor")
            .expect("area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("area");
        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.set_perception(false);
        world.load_module(campaign).expect("module");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.enter_area(&area).expect("enter area");
        world.tick(0.1);

        let trap = world
            .objects_in_order()
            .into_iter()
            .find(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.resref == "genip_tripwire" && o.position[0] > 30.0)
            })
            .expect("the castle's tripwire");
        assert!(!world.trap_detected(trap));
        // A fake hero has few hit points; start from a full 100 so the blow shows.
        world
            .rules
            .set_base(hero, crate::rules::tables::HEALTH, 100.0);
        world
            .rules
            .set_current(hero, crate::rules::tables::HEALTH, 100.0);
        world.object_mut(hero).expect("hero").position = [30.5, 20.5, 0.0];
        world.tick(0.1);
        world.tick(0.1);
        // The trap's script armed its zone (`Engine_ApplyEffectOnObject`, an area effect on the placeable, row 6 AOE_TRIPWIRE):
        // the ENTER goes to that zone, whose tag is the row's label, with the trap as creator (pass 734).
        // The fired trap's script removes its own area effect (`RemoveEffect` of the type-5 effect, which since pass 786 takes
        // the zone away, as it does an aura's), so the zone is gone by now: the hurt hero below is the proof it was entered.
        assert!(
            world
                .dispatched
                .iter()
                .any(|&(_, ty)| ty == EventType::ENTER),
            "the hero walked onto the trap"
        );
        assert!(world.stats().scripts.contains_key("placeable_core"));
        let health = world.rules.current(hero, crate::rules::tables::HEALTH);
        eprintln!(
            "health {health}; vm errors {:?}; unimplemented {:?}",
            world.stats().errors,
            world.stats().unimplemented
        );
        assert!(
            world.stats().errors.is_empty(),
            "{:?}",
            world.stats().errors
        );
        assert!(health < 100.0, "the trap hurt the hero");
    }

    /// Real data: a hero three metres from the castle's tripwire finds it (a few ticks), and then the trap offers
    /// Disarm, and the USE runs the script's disarm rather than the trigger. Needs DAO_PATH.
    /// Real data: a floor pad (appearance 459, "Pressure Plate, Dwarven 2", base type 5, the trap trigger state) is a
    /// trigger plate, and not a trap.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_floor_pad_is_a_trigger_plate_and_not_a_trap_on_real_data() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::spawn::Placement;
        use crate::world::{object_type, World};

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        let at = Placement {
            area: None,
            position: [0.0, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let pad = world
            .spawn(object_type::PLACEABLE, "bdn210ip_floor_pad_1", "", at)
            .expect("the floor pad");
        assert!(world.is_trigger_plate(pad));
        assert!(!world.is_trap(pad));
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_party_member_finds_a_placed_trap_and_the_disarm_is_offered() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;
        use crate::placeable::action;
        use crate::world::World;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node("arl220ar_castle_main_floor")
            .expect("area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("area");
        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.set_perception(false);
        world.load_module(campaign).expect("module");
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.enter_area(&area).expect("enter area");
        world.tick(0.1);
        let trap = world
            .objects_in_order()
            .into_iter()
            .find(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.resref == "genip_tripwire" && o.position[0] > 30.0)
            })
            .expect("the castle's tripwire");
        // Three metres off the trap: inside DETECT_RANGE, outside TRIGGER_RANGE. The scan is the hero's, with ability 4020
        // (pass 662): without it nothing is found, however long it stands there.
        world.object_mut(hero).expect("hero").position = [33.5, 20.5, 0.0];
        for _ in 0..40 {
            world.tick(0.1);
        }
        assert!(!world.trap_detected(trap), "no ability 4020, no scan");
        world.grant_ability(hero, 4020);
        world.grant_ability(hero, 100_004);
        world
            .rules
            .set_base(hero, crate::rules::tables::CUNNING, 60.0);
        for _ in 0..40 {
            world.tick(0.1);
            if world.trap_detected(trap) {
                break;
            }
        }
        assert!(
            world.trap_detected(trap),
            "a party member within reach finds it"
        );
        assert!(
            !world
                .dispatched
                .iter()
                .any(|&(to, ty)| to == trap && ty == EventType::ENTER),
            "the hero did not walk onto it"
        );
        // The hero forgets the skill again, to try the Disarm without it below
        world.revoke_ability(hero, 4020);
        world.revoke_ability(hero, 100_004);
        world.begin_placeable_use(trap);
        let offered = world
            .game
            .int(trap, crate::script::funcs_query::PLACEABLE_ACTION);
        assert_eq!(offered, action::DISARM, "a found trap offers Disarm");
        // `placeable_core`'s Disarm (action 7) scores the user: nothing without ability 4020, else the attribute term
        // plus 10 for the held rank (100001 to 100004), and the trap goes when the score reaches `GetTrapDisarmDifficulty`
        // (no roll: the script has `GEQ`, pass 592). The fake hero has no 4020, so the first use fails.
        let floaties = |world: &World| {
            world
                .game
                .requests
                .iter()
                .filter(|r| r.routine == "DisplayFloatyMessage")
                .count()
        };
        world.fire(trap, EventType::USE, hero);
        world.finish_disarm(trap, hero);
        let errors = world.stats().errors.clone();
        eprintln!(
            "without 4020: disarmed {}; vm errors {errors:?}; unimplemented {:?}; floaties {}",
            world.trap_disarmed(trap),
            world.stats().unimplemented,
            floaties(&world)
        );
        assert!(errors.is_empty(), "{errors:?}");
        assert!(!world.trap_disarmed(trap), "no Disarm ability, no success");
        // The success branch: the hero trained in the skill at its top rank, and the difficulty is cleared
        world.grant_ability(hero, 4020);
        world.grant_ability(hero, 100_004);
        world
            .rules
            .set_base(hero, crate::rules::tables::CUNNING, 40.0);
        eprintln!("disarm score {}", world.disarm_score(hero));
        world.begin_placeable_use(trap);
        eprintln!(
            "second use offers {} (Disarm is {}), trap detected {}",
            world
                .game
                .int(trap, crate::script::funcs_query::PLACEABLE_ACTION),
            action::DISARM,
            world.trap_detected(trap)
        );
        let before = floaties(&world);
        world.fire(trap, EventType::USE, hero);
        world.finish_disarm(trap, hero);
        for _ in 0..20 {
            world.tick(0.1);
        }
        let errors = world.stats().errors.clone();
        eprintln!(
            "with 4020 and rank 4: disarmed {}; vm errors {errors:?}; floaties {} -> {}; object valid {}",
            world.trap_disarmed(trap),
            before,
            floaties(&world),
            world.object(trap).is_some()
        );
        assert!(errors.is_empty(), "{errors:?}");
        assert!(world.trap_disarmed(trap), "the skilled hero disarms it");
    }
}
