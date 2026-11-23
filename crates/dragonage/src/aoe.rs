//! Persistent location- and object-targeted AOEs. Native lifecycle: 0x7a0230 creates the
//! object, 0x7e4810 tests a sphere, 0x698850 emits entry/exit, and 0x7e4af0 sends
//! one initial heartbeat. Subsequent pulses belong to the shipped script.
//! Object-targeted auras register on their bearer. The creating effect names the zone in object slot 0.

use std::time::Duration;

use nwscript::ObjectId;

use crate::det::{HashMap, HashSet};
use crate::events::{Event, EventType};
use crate::rules::tables::HEALTH;
use crate::script::funcs_effect::Effect;
use crate::script::funcs_query::Location;
use crate::trap::TrapZone;
use crate::world::{object_type, Object, World};

#[derive(Clone, Copy)]
pub(crate) struct Application {
    pub creator: ObjectId,
    pub ability: i32,
    pub duration_type: i32,
    pub seconds: f32,
}

/// A live zone as a save holds it (`save_aoe`): the persistent row it was made from, its place, its creator and ability,
/// and the lifetime left (None for a permanent zone). `id` is the object id when the save was made.
#[derive(Debug, Clone, PartialEq)]
pub struct ZoneSave {
    pub id: u32,
    pub position: [f32; 3],
    pub orientation: [f32; 4],
    pub row: i32,
    /// The row's label (the save's tag for the zone).
    pub label: String,
    /// The script the zone runs on its pulses (the save's event script; empty for the row's own).
    pub script: String,
    pub radius: f32,
    pub creator: u32,
    /// Creature carrying the type-5 effect that names this zone (independent of the creator).
    pub bearer: Option<u32>,
    /// The native stationary flag is clear for a zone applied to any object, including a trap.
    pub stationary: bool,
    pub ability: i32,
    pub flags: i32,
    pub remaining: Option<f32>,
    pub first_heartbeat: bool,
    /// The occupants at the save, by their saved ids. A load makes them the members again without events: the
    /// geometry is not enough, since the frontend places the hero after the restore.
    pub occupants: Vec<u32>,
    /// Original saves lack the port's explicit occupant list.
    pub(crate) reconstruct_members: bool,
}

struct Zone {
    area: ObjectId,
    creator: ObjectId,
    ability: i32,
    radius: f32,
    expires: Option<Duration>,
    first_heartbeat: bool,
    members: Vec<ObjectId>,
    flags: i32,
    /// The persistent.2da row (ID and Label) the zone was made from.
    row: i32,
    label: String,
    /// A rectangle's size (a trap's tripwire or pressure pad; the row's `Width` along the facing, `Length` across it).
    rect: Option<TrapZone>,
    /// The creature or trap that the zone follows and is destroyed with.
    anchor: Option<ObjectId>,
    stationary: bool,
}

#[derive(Default)]
pub(crate) struct State {
    zones: HashMap<ObjectId, Zone>,
    destroying: HashSet<ObjectId>,
}

impl State {
    pub(crate) fn forget_member(&mut self, id: ObjectId) {
        for zone in self.zones.values_mut() {
            zone.members.retain(|&member| member != id);
        }
    }
}

fn sphere_contains(center: [f32; 3], radius: f32, point: [f32; 3]) -> bool {
    center
        .iter()
        .zip(point)
        .map(|(&a, b)| (a - b).powi(2))
        .sum::<f32>()
        <= radius * radius
}

/// Whether the persistent row's label ends with the ability's label (`AOE_DEATH_SYPHON` and `DEATH_SYPHON`).
pub(crate) fn ends_with_label(row: &aurora::gda::Row<'_>, ability_label: &str) -> bool {
    !ability_label.is_empty() && row.string("Label").ends_with(ability_label)
}

/// The row of `persistent.gda` with `ID` `id` that `want` accepts, else the first row of that id (the table lists 224 twice).
pub(crate) fn persistent_row(
    table: &aurora::gda::Table,
    id: i32,
    want: impl Fn(&aurora::gda::Row<'_>) -> bool,
) -> Option<aurora::gda::Row<'_>> {
    let rows = || {
        (0..table.row_count())
            .filter_map(|i| table.row(i))
            .filter(|r| r.int("ID") == id)
    };
    rows().find(|r| want(r)).or_else(|| rows().next())
}

impl World {
    pub(crate) fn create_location_aoe(
        &mut self,
        effect: &Effect,
        location: &Location,
        application: Application,
    ) -> Option<ObjectId> {
        self.make_location_aoe(effect, location, application, true, None)
    }

    /// Native 0x7a0230 takes the object's transform and registers the zone on the target
    /// (0x7e64d0). Its creator and application ability come from the effect.
    pub(crate) fn create_object_aoe(
        &mut self,
        effect: &Effect,
        target: ObjectId,
        application: Application,
    ) -> Option<ObjectId> {
        let o = self.object(target)?;
        // Reapplying the same effect on its bearer reuses its existing zone (0x7a034d).
        if let Some(&id) = effect.objects.get(&0) {
            if self
                .aoes
                .zones
                .get(&id)
                .is_some_and(|z| z.anchor == Some(target))
            {
                return Some(id);
            }
        }
        let location = Location {
            area: o.area.or(self.current_area)?,
            position: o.position,
            orientation: crate::facing::forward(o.orientation),
        };
        if o.object_type == object_type::PLACEABLE
            && self
                .aoes
                .zones
                .values()
                .any(|z| z.anchor == Some(target) && effect.integers.get(&0) == Some(&z.row))
        {
            return None;
        }
        self.make_location_aoe(effect, &location, application, false, Some(target))
    }

    /// Make the zone. `announce`: its occupants get their ENTER now (a new zone). A restored zone starts with no members:
    /// `restore_zones` sets them from the save, without events (their effects came back with it).
    fn make_location_aoe(
        &mut self,
        effect: &Effect,
        location: &Location,
        application: Application,
        announce: bool,
        anchor: Option<ObjectId>,
    ) -> Option<ObjectId> {
        if effect.kind != 5
            || !self
                .object(location.area)
                .is_some_and(|o| o.object_type == object_type::AREA)
            || !location.position.iter().all(|v| v.is_finite())
        {
            return None;
        }
        if !matches!(application.duration_type, 2 | 3)
            || (application.duration_type == 2
                && (!application.seconds.is_finite() || application.seconds < 0.0))
        {
            self.note_warning_text("persistent AOE: unsupported duration type/value");
            return None;
        }
        let row_id = *effect.integers.get(&0)?;
        let resources = self.resources.clone();
        let table = self.script.twodas.merged(&resources, "persistent")?;
        // The game uses the first duplicate ID. Original Slot_14 saves Death Syphon (10500)
        // as AOE_INFERNO, radius 10, even though the later AOE_DEATH_SYPHON row, also 224, has radius 5.
        let row = table.find_row("ID", &row_id.to_string())?;
        let rect = match row.string("Shape") {
            "C" | "S" => None,
            "R" => Some(TrapZone::Rect {
                width: row.float("Width"),
                length: row.float("Length"),
            }),
            _ => {
                self.note_warning_text("persistent AOE: unsupported shape");
                return None;
            }
        };
        // The aura and lure scripts store m2da 225's `RADIUS` in the effect's engine float 0
        // (`SetEffectEngineFloat(effect, 0, ..)`); that the zone takes it over the `persistent` row's radius is GUESSED
        // (pass 781: the exe's reader of effect+0x54 float 0 was not traced). Circles only: a rectangle has its own sides.
        let radius = match effect.payload.engine.floats.get(&0) {
            Some(&r) if rect.is_none() && r.is_finite() && r > 0.0 => r,
            _ => row.float("Radius"),
        };
        if !radius.is_finite() || radius < 0.0 {
            return None;
        }
        let script = effect
            .payload
            .strings
            .get(&0)
            .map(String::as_str)
            .filter(|s| !s.is_empty() && *s != "****")
            .unwrap_or_else(|| row.string("EventScr"));
        // The engine's tag for the zone is the row's label (a save writes it so; `Trap_HandleEventEnter` compares it).
        let mut object = Object::new(object_type::AREA_OF_EFFECT, row.string("Label"));
        object.area = Some(location.area);
        object.position = location.position;
        object.orientation = crate::facing::orientation_of_direction(location.orientation);
        object.active = true;
        object.script = (!script.is_empty() && script != "****").then(|| script.to_string());
        object.enable_events(true);
        let id = self.insert(object);
        let expires = (application.duration_type == 2).then(|| {
            // 0x65c760 stores the seconds as whole milliseconds, rounded.
            self.now().saturating_add(
                Duration::try_from_secs_f32((application.seconds * 1000.0).round() / 1000.0)
                    .unwrap_or(Duration::MAX),
            )
        });
        self.aoes.zones.insert(
            id,
            Zone {
                area: location.area,
                creator: application.creator,
                ability: application.ability,
                radius,
                expires,
                first_heartbeat: true,
                members: Vec::new(),
                flags: 0,
                row: row_id,
                label: row.string("Label").to_string(),
                rect,
                anchor,
                stationary: anchor.is_none(),
            },
        );
        if announce {
            self.refresh_aoe_members(id);
        }
        Some(id)
    }

    fn aoe_event(id: ObjectId, zone: &Zone, kind: EventType, target: ObjectId) -> Event {
        let mut event = Event::new(kind, zone.creator, target).delivered_to(id);
        event.set_object(0, id);
        event.set_int(0, zone.ability);
        event
    }

    pub(crate) fn refresh_aoe_members(&mut self, id: ObjectId) {
        if self.aoes.destroying.contains(&id) {
            return;
        }
        let Some(members) = self.occupants_of(id) else {
            return;
        };
        let zone = self.aoes.zones.get_mut(&id).unwrap();
        let before = std::mem::replace(&mut zone.members, members);
        let events: Vec<_> = before
            .iter()
            .filter(|actor| !zone.members.contains(actor))
            .map(|&actor| Self::aoe_event(id, zone, EventType::EXIT, actor))
            .chain(
                zone.members
                    .iter()
                    .filter(|actor| !before.contains(actor))
                    .map(|&actor| Self::aoe_event(id, zone, EventType::ENTER, actor)),
            )
            .collect();
        for event in events {
            self.signal_event(event, None);
        }
    }

    /// The live creatures in the zone's sphere now, as the zone's members (in order of X). None when the zone or its
    /// centre is missing.
    fn occupants_of(&mut self, id: ObjectId) -> Option<Vec<ObjectId>> {
        self.occupants_at(id, None)
    }

    fn occupants_at(
        &mut self,
        id: ObjectId,
        hero_position: Option<(ObjectId, [f32; 3])>,
    ) -> Option<Vec<ObjectId>> {
        let zone = self.aoes.zones.get(&id)?;
        let (area, radius, rect) = (zone.area, zone.radius, zone.rect);
        let (center, forward) = self.object(id).map(|o| {
            let f = crate::facing::forward(o.orientation);
            (o.position, [f[0], f[1]])
        })?;
        let party = self.party();
        let candidates: Vec<_> = self
            .objects_in_order()
            .into_iter()
            .filter(|&actor| {
                self.object(actor).is_some_and(|o| {
                    let position = hero_position
                        .filter(|(id, _)| *id == actor)
                        .map_or(o.position, |(_, p)| p);
                    o.object_type == object_type::CREATURE
                        && o.active
                        && !o.static_creature
                        && (o.area == Some(area)
                            || (o.area.is_none()
                                && self.current_area() == Some(area)
                                && party.contains(&actor)))
                        && match rect {
                            Some(z) => z.contains(
                                [position[0] - center[0], position[1] - center[1]],
                                forward,
                            ),
                            None => sphere_contains(center, radius, position),
                        }
                })
            })
            .collect();
        let mut members: Vec<_> = candidates
            .into_iter()
            .filter(|&actor| {
                self.ensure_creature(actor)
                    && !self.is_down(actor)
                    && self.rules.current(actor, HEALTH) >= 1.0
            })
            .collect();
        members.sort_by(|&a, &b| {
            let x = |actor| {
                hero_position
                    .filter(|(id, _)| *id == actor)
                    .map_or_else(|| self.object(actor).unwrap().position[0], |(_, p)| p[0])
            };
            x(a).total_cmp(&x(b))
        });
        Some(members)
    }

    pub(crate) fn tick_aoes(&mut self) {
        if self.aoes.zones.is_empty() {
            return;
        }
        let ids: Vec<_> = self
            .objects_in_order()
            .into_iter()
            .filter(|id| self.aoes.zones.contains_key(id))
            .collect();
        for id in ids {
            if let Some(anchor) = self.aoes.zones[&id].anchor {
                let Some(object) = self.object(anchor) else {
                    self.destroy_object(id);
                    continue;
                };
                // An aura ends with its owner's fall (pass 786; GUESSED, the engine drops a dead creature's
                // modal effects, the corpse stays): a placeable's trap zone is not affected.
                if object.object_type == object_type::CREATURE && self.is_down(anchor) {
                    self.destroy_object(id);
                    continue;
                }
                let (position, orientation, area) = (
                    object.position,
                    object.orientation,
                    object.area.or(self.current_area),
                );
                if area != Some(self.aoes.zones[&id].area) {
                    self.destroy_object(id);
                    continue;
                }
                if let Some(zone) = self.object_mut(id) {
                    zone.position = position;
                    zone.orientation = orientation;
                }
            }
            self.refresh_aoe_members(id);
            let Some(zone) = self.aoes.zones.get_mut(&id) else {
                continue;
            };
            let pulse = zone.first_heartbeat;
            let area = zone.area;
            zone.first_heartbeat = false;
            let event = pulse
                .then(|| Self::aoe_event(id, zone, EventType::AOE_HEARTBEAT, ObjectId::INVALID));
            let anchor = zone.anchor;
            let expired = zone.expires.is_some_and(|due| due <= self.now());
            if let Some(event) = event {
                self.signal_event(event, None);
            }
            if expired || !self.contains(area) || anchor.is_some_and(|a| !self.contains(a)) {
                self.destroy_object(id);
            }
        }
    }

    /// The abilities of the zones `id` stands in (`GetAbilitiesDueToAOEs`, 0x6734b0: the creature's list of area
    /// objects, each one's ability, a zero skipped). The engine's list is in the order the creature entered the
    /// zones; the port's is in zone id order.
    pub(crate) fn abilities_due_to_aoes(&self, id: ObjectId) -> Vec<i32> {
        let mut zones: Vec<(&ObjectId, &Zone)> = self
            .aoes
            .zones
            .iter()
            .filter(|(_, zone)| zone.members.contains(&id))
            .collect();
        zones.sort_by_key(|(zone_id, _)| zone_id.0);
        zones
            .into_iter()
            .map(|(_, zone)| zone.ability)
            .filter(|&ability| ability != 0)
            .collect()
    }

    /// Whether `id` has the area-of-effect zone its own script armed (a trap that has one is entered through it).
    pub(crate) fn has_anchored_zone(&self, id: ObjectId) -> bool {
        self.aoes.zones.values().any(|z| z.anchor == Some(id))
    }

    /// The area-of-effect effect a placeable carries (the zone anchored to it), as `GetEffects(trap, 5, ...)` returns it:
    /// `Trap_IsArmed` (`placeable_core` 0x286A0 to 0x28741) counts a trap armed only when it has one.
    pub(crate) fn anchored_zone_effect(&self, id: ObjectId) -> Option<Effect> {
        if self.object(id)?.object_type != object_type::PLACEABLE {
            return None;
        }
        let zone = self.aoes.zones.values().find(|z| z.anchor == Some(id))?;
        let mut effect = Effect::new(5);
        effect.integers.insert(0, zone.row);
        effect.creator = zone.creator;
        effect.ability_id = zone.ability;
        effect.duration_type = 3;
        Some(effect)
    }

    /// Takes the zones a placeable carries away (`RemoveEffect(trap, effect)` of the type-5 effect `GetEffects` made from
    /// the zone, which has no applied link): those of `ability` (0 any) made by `creator` (invalid any). Pass 786, the
    /// fired trap script removes its own area effect (audit round 2, 1.1). Returns how many went.
    pub(crate) fn remove_anchored_zones(
        &mut self,
        owner: ObjectId,
        ability: i32,
        creator: ObjectId,
    ) -> usize {
        let doomed: Vec<ObjectId> = self
            .aoes
            .zones
            .iter()
            .filter(|(_, z)| {
                z.anchor == Some(owner)
                    && (ability <= 0 || z.ability == ability)
                    && (creator == ObjectId::INVALID || z.creator == creator)
            })
            .map(|(&id, _)| id)
            .collect();
        for &id in &doomed {
            self.destroy_object(id);
        }
        doomed.len()
    }

    pub(crate) fn aoe_members(&self, id: ObjectId) -> Option<Vec<ObjectId>> {
        self.aoes.zones.get(&id).map(|zone| zone.members.clone())
    }

    /// The live zones of `area` as a save holds them, in object id order.
    pub(crate) fn zone_saves(&self, area: ObjectId) -> Vec<ZoneSave> {
        let mut ids: Vec<ObjectId> = self
            .aoes
            .zones
            .iter()
            .filter(|(_, zone)| zone.area == area)
            .map(|(&id, _)| id)
            .collect();
        ids.sort_by_key(|id| id.0);
        ids.into_iter()
            .filter_map(|id| {
                let zone = self.aoes.zones.get(&id)?;
                let object = self.object(id)?;
                Some(ZoneSave {
                    id: id.0,
                    position: object.position,
                    orientation: object.orientation,
                    row: zone.row,
                    label: zone.label.clone(),
                    script: object.script.clone().unwrap_or_default(),
                    radius: zone.radius,
                    creator: zone.creator.0,
                    stationary: zone.stationary,
                    bearer: zone
                        .anchor
                        .filter(|&a| {
                            self.object(a)
                                .is_some_and(|o| o.object_type == object_type::CREATURE)
                        })
                        .map(|id| id.0),
                    ability: zone.ability,
                    flags: zone.flags,
                    remaining: zone
                        .expires
                        .map(|due| due.saturating_sub(self.now()).as_secs_f32()),
                    first_heartbeat: zone.first_heartbeat,
                    reconstruct_members: false,
                    occupants: zone.members.iter().map(|m| m.0).collect(),
                })
            })
            .collect()
    }

    /// Make the zones a save holds in the current area again, each with its saved state and occupants (set without
    /// events: their effects came back with the save). The zone's queued pulse comes back with the save's queue, which
    /// maps the zone by its saved id (`saved_ids`, set here).
    pub(crate) fn restore_zones(
        &mut self,
        zones: &[ZoneSave],
        hero_position: (ObjectId, [f32; 3]),
        warnings: &mut Vec<String>,
    ) {
        let Some(area) = self.current_area else {
            return;
        };
        for saved in zones {
            let mut effect = Effect::new(5);
            effect.integers.insert(0, saved.row);
            if !saved.script.is_empty() {
                effect.payload.strings.insert(0, saved.script.clone());
            }
            let creator = self
                .saved_ids
                .get(&saved.creator)
                .copied()
                .unwrap_or(ObjectId::INVALID);
            let (duration_type, seconds) = match saved.remaining {
                Some(seconds) => (2, seconds),
                None => (3, 0.0),
            };
            let location = Location {
                area,
                position: saved.position,
                orientation: [0.0, 1.0, 0.0],
            };
            let application = Application {
                creator,
                ability: saved.ability,
                duration_type,
                seconds,
            };
            // A trap's zone (its creator a placeable at its place) hangs on that placeable again.
            let bearer = saved.bearer.and_then(|id| self.saved_ids.get(&id).copied());
            if saved.bearer.is_some() && bearer.is_none() {
                warnings.push(format!(
                    "persistent AOE {} has an unavailable bearer",
                    saved.id
                ));
                continue;
            }
            let anchor = bearer.or_else(|| {
                self.object(creator)
                    .filter(|o| {
                        o.object_type & object_type::PLACEABLE != 0 && o.position == saved.position
                    })
                    .map(|_| creator)
            });
            let Some(id) = self.make_location_aoe(&effect, &location, application, false, anchor)
            else {
                warnings.push(format!(
                    "persistent AOE {} (row {}) is not restored",
                    saved.id, saved.row
                ));
                continue;
            };
            if let Some(creature) = bearer.and_then(|a| self.rules.creatures.get_mut(&a)) {
                creature
                    .effects
                    .relink_zone(ObjectId(saved.id), id, creator);
            }
            self.loaded.modeled_zones.insert(saved.id);
            self.saved_ids.insert(saved.id, id);
            if let Some(object) = self.object_mut(id) {
                object.orientation = saved.orientation;
            }
            let members: Vec<ObjectId> = saved
                .occupants
                .iter()
                .filter_map(|occupant| self.saved_ids.get(occupant).copied())
                .collect();
            if let Some(zone) = self.aoes.zones.get_mut(&id) {
                zone.radius = saved.radius;
                zone.label = saved.label.clone();
                zone.flags = saved.flags;
                zone.stationary = saved.stationary;
                zone.first_heartbeat = saved.first_heartbeat;
                zone.members = members;
            }
            if saved.reconstruct_members {
                let members = self
                    .occupants_at(id, Some(hero_position))
                    .unwrap_or_default();
                self.aoes.zones.get_mut(&id).unwrap().members = members;
            }
        }
    }

    /// One line per live zone, for the scripted runs' status: the zone's id, row, creator, ability, radius, flags,
    /// remaining lifetime (`permanent` for a type 3), its occupants with their effects as (type, ability), and its
    /// queued pulses as (count, next due in ms). HARNESS ONLY readers: the save round trip checks.
    pub fn aoe_status(&mut self) -> Vec<String> {
        let mut ids: Vec<ObjectId> = self.aoes.zones.keys().copied().collect();
        ids.sort_by_key(|id| id.0);
        let now = self.now();
        let mut lines = Vec::new();
        for id in ids {
            let (row, creator, ability, radius, flags, expires, first, members) = {
                let zone = &self.aoes.zones[&id];
                (
                    zone.row,
                    zone.creator,
                    zone.ability,
                    zone.radius,
                    zone.flags,
                    zone.expires,
                    zone.first_heartbeat,
                    zone.members.clone(),
                )
            };
            let remaining = match expires {
                Some(due) => format!("{:.3}s", due.saturating_sub(now).as_secs_f64()),
                None => "permanent".to_string(),
            };
            let pulses: Vec<u128> = self
                .queue
                .delayed_entries()
                .into_iter()
                .filter(|(_, p)| {
                    p.event.recipient() == id && p.event.event_type == EventType::AOE_HEARTBEAT
                })
                .map(|(due, _)| due.saturating_sub(now).as_millis())
                .collect();
            let occupants: Vec<String> = members
                .iter()
                .map(|&m| {
                    let effects = self.effect_summary(m);
                    format!("{m:?}{effects:?}")
                })
                .collect();
            lines.push(format!(
                "aoe {id:?} row {row} creator {creator:?} ability {ability} radius {radius:.2} flags {flags} \
                 at {:?} remaining {remaining} first_heartbeat {first} pulses {pulses:?} occupants [{}]",
                self.object(id).map(|o| o.position).unwrap_or_default(),
                occupants.join(", "),
            ));
        }
        lines
    }

    pub(crate) fn aoe_flags(&self, id: ObjectId) -> Option<i32> {
        self.aoes.zones.get(&id).map(|zone| zone.flags)
    }

    pub(crate) fn set_aoe_flags(&mut self, id: ObjectId, flags: i32) {
        if let Some(zone) = self.aoes.zones.get_mut(&id) {
            zone.flags = flags;
        }
    }

    /// Removing the bearer’s type-5 effect removes just the zone it names.
    pub(crate) fn remove_effect_zone(&mut self, bearer: ObjectId, zone: ObjectId) {
        if self
            .aoes
            .zones
            .get(&zone)
            .is_some_and(|z| z.anchor == Some(bearer))
        {
            self.destroy_object(zone);
        }
    }

    /// Native 0x7e5670 -> 0x7e5560 dispatches teardown EXIT while the AOE still exists.
    /// Guard re-entrant destruction; the script must never observe a resurrected zone.
    pub(crate) fn prepare_aoe_removal(&mut self, id: ObjectId) -> bool {
        if self.aoes.destroying.contains(&id) {
            return false;
        }
        let Some(zone) = self.aoes.zones.get(&id) else {
            let mut attached: Vec<_> = self
                .aoes
                .zones
                .iter()
                .filter_map(|(&zone, z)| (z.anchor == Some(id)).then_some(zone))
                .collect();
            attached.sort_by_key(|z| z.0);
            if !attached.is_empty() {
                self.aoes.destroying.insert(id);
                for zone in attached {
                    self.destroy_object(zone);
                }
                self.aoes.destroying.remove(&id);
            }
            return true;
        };
        if let Some(creature) = zone.anchor.and_then(|a| self.rules.creatures.get_mut(&a)) {
            creature
                .effects
                .remove_where(|e| e.spec.kind == 5 && e.spec.objects.get(&0) == Some(&id));
        }
        let before = zone.members.clone();
        self.aoes.destroying.insert(id);
        self.queue.forget_receiver(id);
        for actor in before {
            let zone = self.aoes.zones.get_mut(&id).unwrap();
            zone.members.retain(|&member| member != actor);
            let event = Self::aoe_event(id, zone, EventType::EXIT, actor);
            if self.contains(actor) {
                self.dispatch(event);
            }
        }
        self.queue.forget_receiver(id);
        self.aoes.zones.remove(&id);
        self.aoes.destroying.remove(&id);
        true
    }

    pub(crate) fn clear_area_aoes(&mut self, area: ObjectId) {
        let ids: Vec<_> = self
            .objects_in_order()
            .into_iter()
            .filter(|id| {
                self.aoes
                    .zones
                    .get(id)
                    .is_some_and(|zone| zone.area == area)
            })
            .collect();
        for id in ids {
            self.destroy_object(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::tables::testing::table;
    use crate::script::host::{testing::invoke, DaHost};
    use nwscript::Variable;

    fn actor(world: &mut World, area: ObjectId, position: [f32; 3]) -> ObjectId {
        let id = world.create_fake_pc();
        let object = world.object_mut(id).unwrap();
        object.area = Some(area);
        object.position = position;
        object.active = true;
        assert!(world.ensure_creature(id));
        world.rules.set_base(id, HEALTH, 100.0);
        world.rules.set_current(id, HEALTH, 100.0);
        id
    }

    fn scene() -> (World, ObjectId, ObjectId) {
        let mut world = crate::world::test_world();
        world.rules.tables.properties.insert(
            HEALTH,
            crate::rules::tables::PropertyDef {
                id: HEALTH,
                label: "Health".into(),
                kind: crate::rules::tables::PropertyKind::Depletable,
                min: 0.0,
                max: 100000.0,
                engine_link: 0,
            },
        );
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let caster = actor(&mut world, area, [20.0, 0.0, 0.0]);
        world.script.twodas.preset(
            "persistent",
            table(
                "ID Shape Radius Width Length Label EventScr\n1 C 5 0 0 AOE_C ****\n2 X 5 0 0 AOE_X ****\n\
                 3 R 0 0.2 4.5 AOE_WIRE ****",
            ),
        );
        (world, area, caster)
    }

    fn zone(world: &mut World, area: ObjectId, caster: ObjectId, seconds: f32) -> ObjectId {
        let mut effect = Effect::new(5);
        effect.integers.insert(0, 1);
        world
            .create_location_aoe(
                &effect,
                &Location {
                    area,
                    position: [0.0; 3],
                    orientation: [0.0, 1.0, 0.0],
                },
                Application {
                    creator: caster,
                    ability: 10002,
                    duration_type: 2,
                    seconds,
                },
            )
            .unwrap()
    }

    #[test]
    fn circular_membership_uses_inclusive_3d_distance_and_live_active_creatures() {
        let (mut world, area, caster) = scene();
        let xy = actor(&mut world, area, [3.0, 4.0, 0.0]);
        let z = actor(&mut world, area, [0.0, 0.0, 5.0]);
        actor(&mut world, area, [0.0, 0.0, 5.01]);
        let inactive = actor(&mut world, area, [0.0; 3]);
        world.object_mut(inactive).unwrap().active = false;
        let dead = actor(&mut world, area, [0.0; 3]);
        world.rules.set_current(dead, HEALTH, 0.0);
        let fraction = actor(&mut world, area, [0.0; 3]);
        world.rules.set_current(fraction, HEALTH, 0.9);
        let other_area = world.insert(Object::new(object_type::AREA, "elsewhere"));
        actor(&mut world, other_area, [0.0; 3]);
        let id = zone(&mut world, area, caster, 10.0);
        assert_eq!(
            world.object(id).unwrap().object_type,
            object_type::AREA_OF_EFFECT
        );
        assert_eq!(world.object(id).unwrap().area, Some(area));
        assert_eq!(
            world.aoe_members(id),
            Some(vec![z, xy]),
            "native area iteration is ordered by X"
        );
    }

    /// 0x6734b0: the creature's list of area-of-effect objects it stands in (creature +0xbac), each one's ability
    /// (+0x4d4), a zero skipped, as an array of ints. A creature outside every zone, an invalid object and a
    /// non-creature give an empty array.
    #[test]
    fn abilities_due_to_aoes_lists_the_abilities_of_the_zones_the_creature_stands_in() {
        let (mut world, area, caster) = scene();
        let inside = actor(&mut world, area, [0.0; 3]);
        let outside = actor(&mut world, area, [50.0, 0.0, 0.0]);
        zone(&mut world, area, caster, 10.0);
        zone(&mut world, area, caster, 10.0);
        let ask = |world: &mut World, who: ObjectId| {
            let mut h = DaHost::dao(world);
            invoke(&mut h, "GetAbilitiesDueToAOEs", vec![Variable::Object(who)])
        };
        let ints = |value: Variable| -> Vec<i32> {
            let Variable::Array(array) = value else {
                panic!("not an array")
            };
            let items = array.borrow();
            items.iter().map(|v| v.as_int().unwrap()).collect()
        };
        assert_eq!(ints(ask(&mut world, inside)), vec![10002, 10002]);
        assert!(ints(ask(&mut world, outside)).is_empty());
        assert!(ints(ask(&mut world, ObjectId::INVALID)).is_empty());
    }

    #[test]
    fn enter_exit_and_heartbeat_keep_creator_target_receiver_and_application_ability() {
        let (mut world, area, caster) = scene();
        let target = actor(&mut world, area, [0.0; 3]);
        let effect = invoke(
            &mut DaHost::dao(&mut world),
            "EffectAreaOfEffect",
            vec![
                Variable::Int(1),
                Variable::String(String::new()),
                Variable::Int(999),
            ],
        );
        let location = crate::actions::location_value(crate::actions::Location {
            area,
            position: [0.0; 3],
            facing: 0.0,
        });
        invoke(
            &mut DaHost::dao(&mut world),
            "Engine_ApplyEffectAtLocation",
            vec![
                Variable::Int(2),
                effect.clone(),
                location,
                Variable::Float(10.0),
                Variable::Object(caster),
                Variable::Int(10002),
            ],
        );
        let id = *world.aoes.zones.keys().next().unwrap();
        assert_eq!(
            invoke(
                &mut DaHost::dao(&mut world),
                "GetEffectCreator",
                vec![effect.clone()]
            ),
            Variable::Object(caster)
        );
        assert_eq!(
            invoke(
                &mut DaHost::dao(&mut world),
                "GetEffectAbilityID",
                vec![effect]
            ),
            Variable::Int(10002)
        );
        let enter = world.queue.pop_signal().unwrap().event;
        assert_eq!(enter.event_type, EventType::ENTER);
        assert_eq!(enter.creator, caster);
        assert_eq!(enter.target, target);
        assert_eq!(enter.recipient(), id);
        assert_eq!(
            enter
                .variables
                .get("event:o:0")
                .unwrap()
                .as_object()
                .unwrap(),
            id
        );
        assert_eq!(
            enter.variables.get("event:i:0").unwrap().as_int().unwrap(),
            10002
        );
        world.tick_aoes();
        let pulse = world.queue.pop_signal().unwrap().event;
        assert_eq!(pulse.event_type, EventType::AOE_HEARTBEAT);
        assert_eq!(pulse.creator, caster);
        assert_eq!(pulse.recipient(), id);
        assert_eq!(
            pulse.variables.get("event:i:0").unwrap().as_int().unwrap(),
            10002
        );
        world.object_mut(target).unwrap().position = [6.0, 0.0, 0.0];
        world.tick_aoes();
        let exit = world.queue.pop_signal().unwrap().event;
        assert_eq!(exit.event_type, EventType::EXIT);
        assert_eq!(exit.target, target);
        assert_eq!(exit.creator, caster);
        assert_eq!(exit.recipient(), id);
        world.tick_aoes();
        assert!(
            world.queue.is_empty(),
            "neither occupancy events nor the engine heartbeat repeat"
        );
    }

    #[test]
    fn world_tick_sends_one_pulse_and_expires_without_stale_delayed_events() {
        let (mut world, area, caster) = scene();
        let target = actor(&mut world, area, [0.0; 3]);
        let id = zone(&mut world, area, caster, 0.5);
        world.delay_event(
            1.0,
            Event::new(EventType::AOE_HEARTBEAT, caster, ObjectId::INVALID).delivered_to(id),
            None,
        );
        world.tick(0.1);
        world.tick(0.1);
        assert_eq!(
            world
                .dispatched
                .iter()
                .filter(|&&(owner, kind)| owner == id && kind == EventType::AOE_HEARTBEAT)
                .count(),
            1
        );
        world.tick(0.4);
        assert!(!world.contains(id));
        assert!(world.aoe_members(id).is_none());
        assert!(world.dispatched.contains(&(id, EventType::EXIT)));
        world.tick(1.0);
        assert_eq!(
            world
                .dispatched
                .iter()
                .filter(|&&(owner, kind)| owner == id && kind == EventType::AOE_HEARTBEAT)
                .count(),
            1
        );
        assert!(world.contains(target));
        assert!(world.stats().errors.is_empty());
    }

    #[test]
    fn flags_are_script_visible_and_do_not_change_unrelated_objects() {
        let (mut world, area, caster) = scene();
        let id = zone(&mut world, area, caster, 10.0);
        invoke(
            &mut DaHost::dao(&mut world),
            "SetAOEFlags",
            vec![Variable::Object(id), Variable::Int(-1)],
        );
        let flags = invoke(
            &mut DaHost::dao(&mut world),
            "GetAOEFlags",
            vec![Variable::Object(id)],
        );
        assert_eq!(flags, Variable::Int(-1));
        assert_eq!(world.aoe_flags(caster), None);
        invoke(
            &mut DaHost::dao(&mut world),
            "SetAOEFlags",
            vec![Variable::Object(caster), Variable::Int(7)],
        );
        assert_eq!(world.aoe_flags(caster), None);
    }

    #[test]
    fn area_unload_removes_zones_and_their_pending_pulses() {
        let (mut world, area, caster) = scene();
        actor(&mut world, area, [0.0; 3]);
        let id = zone(&mut world, area, caster, 10.0);
        world.delay_event(1.0, Event::new(EventType::AOE_HEARTBEAT, caster, id), None);
        world.leave_area();
        assert!(!world.contains(id));
        assert!(world.aoes.zones.is_empty());
        assert!(world
            .queue
            .delayed_entries()
            .iter()
            .all(|(_, event)| event.event.recipient() != id));
    }

    /// The area and its occupant as a save of them restores them: the same resref, and the occupant with its template
    /// (matched by template and place), and the persistent table the zone's row comes from.
    fn restored_scene(area_resref: &str, occupant_resref: &str) -> (World, ObjectId, ObjectId) {
        let mut world = crate::world::test_world();
        world.rules.tables.properties.insert(
            HEALTH,
            crate::rules::tables::PropertyDef {
                id: HEALTH,
                label: "Health".into(),
                kind: crate::rules::tables::PropertyKind::Depletable,
                min: 0.0,
                max: 100000.0,
                engine_link: 0,
            },
        );
        let mut area = Object::new(object_type::AREA, "area");
        area.resref = area_resref.into();
        let area = world.insert(area);
        world.current_area = Some(area);
        world.script.twodas.preset(
            "persistent",
            table("ID Shape Radius EventScr\n1 C 5 ****\n2 X 5 ****"),
        );
        let occupant = actor(&mut world, area, [0.0; 3]);
        world.object_mut(occupant).unwrap().resref = occupant_resref.into();
        (world, area, occupant)
    }

    /// A save of a live zone brings the same zone back through the save file (`das`). Its occupant stays in it with the
    /// effects the save holds (no ENTER again), the queued pulse is the saved one (once, on its due time), and the zone
    /// ends on its saved schedule with EXIT to the occupant. Before the restore kept zones, the zone was gone after a load
    /// and its occupants' buffs had no zone to end them.
    #[test]
    fn a_saved_zone_restores_with_its_occupant_pulse_and_expiry() {
        let (mut world, area, occupant) = restored_scene("aoe_area", "occupant");
        // The hero is inside the zone too: the save must keep him as a member, since the frontend places the hero only
        // after the restore (the position at the restore is not his place in the zone).
        let caster = actor(&mut world, area, [3.0, 0.0, 0.0]);
        world.object_mut(caster).unwrap().resref = "caster".into();
        world.set_hero_for_tests(caster);
        let id = zone(&mut world, area, caster, 10.0);
        assert_eq!(world.aoe_members(id), Some(vec![occupant, caster]));
        while world.queue.pop_signal().is_some() {}
        // The first pulse goes out on the next tick; the script's next pulse is queued one second on
        world.tick(0.1);
        let pulse = World::aoe_event(
            id,
            &world.aoes.zones[&id],
            EventType::AOE_HEARTBEAT,
            ObjectId::INVALID,
        );
        world.delay_event(1.0, pulse, None);
        let remaining = world.aoes.zones[&id]
            .expires
            .unwrap()
            .saturating_sub(world.now())
            .as_secs_f32();
        let root = world
            .snapshot(crate::save_snapshot::Clock { seconds: 0 })
            .expect("a snapshot");
        let bytes = crate::das::write(&root).expect("the save writes");
        let session = crate::das::load_into_session(&bytes).expect("the save reads");

        let (mut fresh, fresh_area, fresh_occupant) = restored_scene("aoe_area", "occupant");
        // The hero has no area of its own, as the session's hero does (the area's creatures are matched to the save's)
        let _ = fresh_area;
        let hero = fresh.create_fake_pc();
        fresh.object_mut(hero).unwrap().resref = "caster".into();
        fresh.object_mut(hero).unwrap().position = [50.0, 0.0, 0.0];
        assert!(fresh.ensure_creature(hero));
        fresh.rules.set_base(hero, HEALTH, 100.0);
        fresh.rules.set_current(hero, HEALTH, 100.0);
        fresh.set_hero_for_tests(hero);
        fresh
            .apply_restore(hero, &session.restore)
            .expect("the restore applies");
        // The frontend places the hero when it builds the area: he is in the zone from here
        fresh.object_mut(hero).unwrap().position = [3.0, 0.0, 0.0];

        assert_eq!(fresh.aoes.zones.len(), 1, "the zone comes back");
        let (&zid, zone) = fresh.aoes.zones.iter().next().unwrap();
        let pulse_zone = fresh
            .queue
            .delayed_entries()
            .into_iter()
            .find(|(_, p)| p.event.event_type == EventType::AOE_HEARTBEAT)
            .and_then(|(_, p)| p.event.variables.get("event:o:0").cloned());
        assert_eq!(
            pulse_zone,
            Some(Variable::Object(zid)),
            "the saved pulse names its restored zone"
        );
        assert_eq!(zone.creator, hero, "the creator is the restored caster");
        assert_eq!(zone.ability, 10002);
        assert!(
            !zone.first_heartbeat,
            "the first pulse was sent before the save"
        );
        let restored_remaining = zone
            .expires
            .expect("a timed zone")
            .saturating_sub(fresh.now())
            .as_secs_f32();
        assert!(
            (restored_remaining - remaining).abs() < 0.05,
            "remaining {restored_remaining} against {remaining}"
        );
        assert_eq!(
            fresh.aoe_members(zid),
            Some(vec![fresh_occupant, hero]),
            "the occupants are still in the zone"
        );
        let count = |world: &World, kind: EventType| {
            world
                .dispatched
                .iter()
                .filter(|&&(owner, k)| owner == zid && k == kind)
                .count()
        };
        // The queued pulse is delivered to the zone once, on its due time
        fresh.tick(0.5);
        assert_eq!(
            count(&fresh, EventType::AOE_HEARTBEAT),
            0,
            "the pulse is not due yet"
        );
        assert_eq!(
            count(&fresh, EventType::ENTER),
            0,
            "no ENTER for an occupant the save already holds"
        );
        fresh.tick(0.6);
        assert_eq!(
            count(&fresh, EventType::AOE_HEARTBEAT),
            1,
            "the saved pulse fires on its due time"
        );
        fresh.tick(0.5);
        assert_eq!(count(&fresh, EventType::AOE_HEARTBEAT), 1, "and only once");
        assert_eq!(count(&fresh, EventType::ENTER), 0);
        // The zone ends on its schedule: EXIT goes to the occupant while the zone still exists
        fresh.tick(10.0);
        assert!(!fresh.contains(zid), "the zone expires");
        assert_eq!(
            count(&fresh, EventType::EXIT),
            2,
            "both occupants leave the zone once, when it ends"
        );
        assert!(fresh.stats().errors.is_empty());
    }

    fn apply_aura(
        world: &mut World,
        bearer: ObjectId,
        creator: ObjectId,
        ability: i32,
    ) -> (Variable, ObjectId) {
        let mut host = DaHost::dao(world);
        let effect = invoke(
            &mut host,
            "EffectAreaOfEffect",
            vec![
                Variable::Int(1),
                Variable::String(String::new()),
                Variable::Int(0),
            ],
        );
        invoke(
            &mut host,
            "Engine_ApplyEffectOnObject",
            vec![
                Variable::Int(3),
                effect.clone(),
                Variable::Object(bearer),
                Variable::Float(0.0),
                Variable::Object(creator),
                Variable::Int(ability),
            ],
        );
        let zone = crate::script::funcs_effect::effect_cell(&effect)
            .unwrap()
            .borrow()
            .objects[&0];
        (effect, zone)
    }

    #[test]
    fn auras_follow_the_bearer_and_end_on_effect_removal_or_destruction() {
        let (mut world, area, caster) = scene();
        let bearer = actor(&mut world, area, [0.0; 3]);
        let ally = actor(&mut world, area, [1.0, 0.0, 0.0]);
        let (effect, zone) = apply_aura(&mut world, bearer, caster, 3038);
        let (_, second) = apply_aura(&mut world, bearer, caster, 3067);
        assert_ne!(zone, second);
        assert_eq!(world.aoe_members(zone), Some(vec![bearer, ally]));
        while world.queue.pop_signal().is_some() {}
        world.object_mut(bearer).unwrap().position = [17.0, 0.0, 0.0];
        world.tick_aoes();
        assert_eq!(world.object(zone).unwrap().position, [17.0, 0.0, 0.0]);
        let mut changes = Vec::new();
        while let Some(pending) = world.queue.pop_signal() {
            let event = pending.event;
            if event.recipient() == zone && event.event_type != EventType::AOE_HEARTBEAT {
                assert_eq!(event.creator, caster);
                changes.push((event.event_type, event.target));
            }
        }
        assert_eq!(
            changes,
            [(EventType::EXIT, ally), (EventType::ENTER, caster)]
        );
        invoke(
            &mut DaHost::dao(&mut world),
            "RemoveEffect",
            vec![Variable::Object(bearer), effect],
        );
        assert!(!world.contains(zone));
        assert!(world.contains(second));
        world.destroy_object(bearer);
        assert!(!world.contains(second));
        assert!(world.queue.is_empty());
    }

    /// Pass 786 (audit round 2, 1.1): an aura ends when its owner falls, though the corpse stays.
    #[test]
    fn an_aura_ends_when_its_owner_falls() {
        let (mut world, area, caster) = scene();
        let bearer = actor(&mut world, area, [0.0; 3]);
        let (_, zone) = apply_aura(&mut world, bearer, caster, 3038);
        world.kill_creature(bearer, ObjectId::INVALID);
        world.tick_aoes();
        assert!(!world.contains(zone));
    }

    #[test]
    fn saved_aura_relinks_its_effect_and_removes_the_zone_on_toggle_off() {
        let (mut world, area, ally) = restored_scene("aura_area", "ally");
        let bearer = actor(&mut world, area, [3.0, 0.0, 0.0]);
        world.set_hero_for_tests(bearer);
        let (_, zone) = apply_aura(&mut world, bearer, ally, 3038);
        world.tick(0.1);
        let snapshot = world
            .snapshot(crate::save_snapshot::Clock { seconds: 0 })
            .unwrap();
        let file = crate::save_snapshot::compact_ids(&snapshot);
        let bytes = crate::das::write(&file).unwrap();
        let session = crate::das::load_into_session(&bytes).unwrap();
        let saved = &session.restore.zones[0];
        assert_eq!(saved.bearer, Some(session.restore.hero.id));
        assert_eq!(
            session
                .restore
                .hero
                .effects
                .iter()
                .find(|e| e.kind == 5)
                .unwrap()
                .objects[0]
                .0,
            saved.id
        );
        assert!(world.contains(zone));

        let (mut fresh, _, fresh_ally) = restored_scene("aura_area", "ally");
        // Shift arena IDs to make a dangling saved object reference observable.
        fresh.insert(Object::new(object_type::PLACEABLE, "padding"));
        let hero = fresh.create_fake_pc();
        fresh.set_hero_for_tests(hero);
        fresh.apply_restore(hero, &session.restore).unwrap();
        fresh.object_mut(hero).unwrap().position = session.restore.hero.position;
        let (&zone, restored) = fresh.aoes.zones.iter().next().unwrap();
        assert_eq!(restored.anchor, Some(hero));
        assert_eq!(restored.creator, fresh_ally);
        assert!(restored.members.contains(&hero));
        assert!(restored.members.contains(&fresh_ally));
        let queries = invoke(
            &mut DaHost::dao(&mut fresh),
            "GetEffects",
            vec![
                Variable::Object(hero),
                Variable::Int(5),
                Variable::Int(3038),
                Variable::Object(fresh_ally),
                Variable::Int(0),
                Variable::Int(-1),
            ],
        );
        let Variable::Array(queries) = queries else {
            panic!("effects array");
        };
        let effects = queries.borrow();
        assert_eq!(effects.len(), 1);
        assert_eq!(
            crate::script::funcs_effect::effect_cell(&effects[0])
                .unwrap()
                .borrow()
                .objects[&0],
            zone
        );
        fresh.object_mut(hero).unwrap().position = [30.0, 0.0, 0.0];
        fresh.tick(0.1);
        assert!(!fresh.aoe_members(zone).unwrap().contains(&fresh_ally));
        invoke(
            &mut DaHost::dao(&mut fresh),
            "RemoveEffectsByParameters",
            vec![
                Variable::Object(hero),
                Variable::Int(5),
                Variable::Int(3038),
                Variable::Object(fresh_ally),
            ],
        );
        assert!(!fresh.contains(zone));
        let file = fresh
            .snapshot(crate::save_snapshot::Clock { seconds: 0 })
            .unwrap();
        assert!(
            crate::das::load_into_session(&crate::das::write(&file).unwrap())
                .unwrap()
                .restore
                .zones
                .is_empty()
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH; runs the shipped Rally cast and its zone scripts"]
    fn rally_cast_buffs_an_ally_that_the_caster_walks_past() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (resources, names) = aurora::dao::index_dao_with_names(&game).unwrap();
        let mut world = World::new(std::sync::Arc::new(resources));
        world.set_resource_names(&names);
        world.set_perception(false);
        let area = world.insert(Object::new(object_type::AREA, "aura_integration"));
        world.current_area = Some(area);
        let caster = actor(&mut world, area, [20.0, 0.0, 0.0]);
        let ally = actor(&mut world, area, [0.0; 3]);
        world.enter_module_from_save(caster);
        for id in [caster, ally] {
            let o = world.object_mut(id).unwrap();
            o.script = Some("creature_core".into());
            o.enable_events(true);
            invoke(
                &mut DaHost::dao(&mut world),
                "SetGroupId",
                vec![Variable::Object(id), Variable::Int(1)],
            );
        }
        world.set_group_hostility(1, 1, 0);
        let usage = crate::abilities::AbilityUse {
            ability: 3038,
            target: caster,
            location: None,
        };
        let delay = world.cast_delay(usage.ability);
        world.ability_cast(caster, &usage, delay);
        world.ability_launch(caster, &usage);
        world.ability_impact(caster, &usage);
        world.tick(0.1);
        let (&zone, aura) = world
            .aoes
            .zones
            .iter()
            .find(|(_, z)| z.anchor == Some(caster) && z.ability == 3038)
            .expect("Rally cast creates the aura");
        assert_eq!(aura.radius, 10.0);
        let defense = world.rules.value(ally, crate::rules::tables::DEFENSE);
        world.object_mut(caster).unwrap().position = [1.0, 0.0, 0.0];
        world.tick(0.1);
        assert!(
            world.rules.value(ally, crate::rules::tables::DEFENSE) > defense,
            "Rally buffs its ally: {:?}",
            world.effect_summary(ally)
        );
        world.object_mut(caster).unwrap().position = [20.0, 0.0, 0.0];
        world.tick(0.1);
        assert_eq!(
            world.rules.value(ally, crate::rules::tables::DEFENSE),
            defense
        );
        world.object_mut(caster).unwrap().position = [1.0, 0.0, 0.0];
        world.tick(0.1);
        world.destroy_object(caster);
        assert!(!world.contains(zone));
        assert_eq!(
            world.rules.value(ally, crate::rules::tables::DEFENSE),
            defense
        );
        assert!(
            world.stats().errors.is_empty(),
            "{:?}",
            world.stats().errors
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH and original Slot_5 in DAO_SAVES"]
    fn original_death_syphon_zone_relinks_without_a_port_marker() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").unwrap());
        let saves = std::env::var_os("DAO_SAVES")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
                    .join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
            });
        let bytes = std::fs::read(saves.join("Slot_5/savegame.das")).unwrap();
        let restore = crate::das::load_into_session(&bytes).unwrap().restore;
        let syphon: Vec<_> = restore
            .zones
            .iter()
            .filter(|z| z.ability == 10500)
            .collect();
        assert_eq!(syphon.len(), 1);
        let (resources, names) = aurora::dao::index_dao_with_names(&game).unwrap();
        let resources = std::sync::Arc::new(resources);
        let mut world = World::new(resources.clone());
        world.set_resource_names(&names);
        world.set_perception(false);
        let hero = world.create_fake_pc();
        world.enter_module_from_save(hero);
        world.restore_plots_and_variables(&restore);
        let campaign = crate::campaign::Campaign::read(
            &game.join("modules/single player/singleplayer.cif"),
            None,
            "",
        )
        .unwrap();
        let node = campaign.area_node(&restore.area).unwrap();
        let area = crate::area::load_area(&resources, &node.area, &node.environment).unwrap();
        world.enter_area_from_save(&area).unwrap();
        world.apply_restore(hero, &restore).unwrap();
        for saved in syphon {
            let zid = world.saved_ids[&saved.id];
            let bearer = world.saved_ids[&7166];
            let zone = &world.aoes.zones[&zid];
            assert_eq!(zone.anchor, Some(bearer));
            assert_eq!(zone.label, "AOE_INFERNO");
            assert_eq!(zone.radius, 10.0);
            assert!(world.rules.creatures[&bearer]
                .effects
                .active()
                .iter()
                .any(|e| e.spec.kind == 5 && e.spec.objects.get(&0) == Some(&zid)));
        }
        let bytes = crate::das::write(
            &world
                .snapshot(crate::save_snapshot::Clock { seconds: 0 })
                .unwrap(),
        )
        .unwrap();
        let written = crate::das::load_into_session(&bytes).unwrap().restore;
        assert_eq!(
            written.zones.iter().filter(|z| z.ability == 10500).count(),
            1
        );
        // This checks the physical list too: a stale raw area record alongside each live zone would duplicate it.
        let raw = written.raw.tree.as_ref().unwrap();
        let entry = crate::save_session::current_area_entry(raw, &written.area).unwrap();
        let count = crate::save_aoe::records(entry.get(crate::save_aoe::AREA_AOES).unwrap())
            .into_iter()
            .filter(|r| r.get(16750) == Some(&aurora::gff4_write::Value::Sint32(10500)))
            .count();
        assert_eq!(count, 1);
    }

    /// Apply a one-circle AOE effect (persistent row 1) through the routine with the given duration type, creator
    /// and seconds; the location is the origin of `area`.
    fn apply_at(world: &mut World, area: ObjectId, duration: i32, creator: ObjectId, seconds: f32) {
        let effect = invoke(
            &mut DaHost::dao(world),
            "EffectAreaOfEffect",
            vec![
                Variable::Int(1),
                Variable::String(String::new()),
                Variable::Int(0),
            ],
        );
        let location = crate::actions::location_value(crate::actions::Location {
            area,
            position: [0.0; 3],
            facing: 0.0,
        });
        invoke(
            &mut DaHost::dao(world),
            "Engine_ApplyEffectAtLocation",
            vec![
                Variable::Int(duration),
                effect,
                location,
                Variable::Float(seconds),
                Variable::Object(creator),
                Variable::Int(10002),
            ],
        );
    }

    /// 0x65c830 hands the effect to 0x65c7d0 when a creator is given: the creator must be in the location's area,
    /// or the engine releases the effect and no area of effect is made. Run before the fix: the zone was made.
    #[test]
    fn a_creator_in_another_area_makes_no_area_of_effect() {
        let (mut world, area, caster) = scene();
        let other = world.insert(Object::new(object_type::AREA, "other"));
        let stranger = actor(&mut world, other, [0.0; 3]);
        apply_at(&mut world, area, 2, stranger, 10.0);
        assert!(world.aoes.zones.is_empty(), "a creator from another area");
        apply_at(&mut world, area, 2, ObjectId(0x7777_7777), 10.0);
        assert!(world.aoes.zones.is_empty(), "a creator that does not exist");
        apply_at(&mut world, area, 2, caster, 10.0);
        assert_eq!(world.aoes.zones.len(), 1, "the caster is in the area");
    }

    /// OBJECT_INVALID as the creator makes the area the creator (0x65c830: `FUN_0053cc40` of the area's id member
    /// when the popped creator is -1), not the script's OBJECT_SELF. Run before the fix: the caller was used.
    #[test]
    fn an_invalid_creator_is_the_area() {
        let (mut world, area, _caster) = scene();
        apply_at(&mut world, area, 2, ObjectId::INVALID, 10.0);
        let zone = world.aoes.zones.values().next().expect("a zone");
        assert_eq!(zone.creator, area);
    }

    /// Pass 781 (GUESSED): the effect's engine float 0 (the scripts' m2da 225 `RADIUS`) beats the `persistent` row's radius.
    #[test]
    fn an_effects_engine_float_sets_the_zones_radius() {
        let (mut world, area, caster) = scene();
        let at = Location {
            area,
            position: [0.0; 3],
            orientation: [0.0, 1.0, 0.0],
        };
        let application = Application {
            creator: caster,
            ability: 0,
            duration_type: 3,
            seconds: 0.0,
        };
        let mut effect = Effect::new(5);
        effect.integers.insert(0, 1);
        let plain = world
            .create_location_aoe(&effect, &at, application)
            .unwrap();
        let row_radius = world.aoes.zones[&plain].radius;
        effect.payload.engine.floats.insert(0, row_radius + 3.0);
        let own = world
            .create_location_aoe(&effect, &at, application)
            .unwrap();
        assert_eq!(world.aoes.zones[&own].radius, row_radius + 3.0);
        effect.payload.engine.floats.insert(0, 0.0);
        let unset = world
            .create_location_aoe(&effect, &at, application)
            .unwrap();
        assert_eq!(world.aoes.zones[&unset].radius, row_radius, "0 is unset");
    }

    /// The setter 0x65c760 keeps duration types 1 to 4 and 6 and turns any other value into 3 (permanent), so 0, 5
    /// and 7 make a zone that never expires. Run before the fix: no zone was made for them.
    #[test]
    fn an_unknown_duration_type_is_permanent() {
        for duration in [0, 5, 7, -1] {
            let (mut world, area, caster) = scene();
            apply_at(&mut world, area, duration, caster, 10.0);
            let zone = world.aoes.zones.values().next();
            assert!(
                zone.is_some_and(|z| z.expires.is_none()),
                "duration type {duration}"
            );
        }
        let (mut world, area, caster) = scene();
        apply_at(&mut world, area, 2, caster, 10.0);
        assert!(world.aoes.zones.values().next().unwrap().expires.is_some());
    }

    /// A rectangle row (a tripwire: 0.2 along the facing, 4.5 across it) is a zone of its own shape, tagged with the row's
    /// label, that hangs on the placeable it was applied to (pass 734).
    #[test]
    fn a_rectangular_zone_on_a_placeable_catches_what_crosses_its_facing_and_goes_with_it() {
        let (mut world, area, caster) = scene();
        let mut wire = Object::new(object_type::PLACEABLE, "trap");
        wire.area = Some(area);
        wire.position = [0.0; 3];
        let wire = world.insert(wire);
        let across = actor(&mut world, area, [2.0, 0.05, 0.0]);
        let beside = actor(&mut world, area, [0.0, 3.0, 0.0]);
        let mut effect = Effect::new(5);
        effect.integers.insert(0, 3);
        let application = Application {
            creator: caster,
            ability: 0,
            duration_type: 3,
            seconds: 0.0,
        };
        let id = world
            .create_object_aoe(&effect, wire, application)
            .expect("the zone");
        assert_eq!(world.object(id).unwrap().tag, "AOE_WIRE");
        assert!(world.has_anchored_zone(wire));
        assert!(
            world
                .create_object_aoe(&effect, wire, application)
                .is_none(),
            "once"
        );
        let members = world.occupants_of(id).unwrap();
        assert!(
            members.contains(&across) && !members.contains(&beside),
            "{members:?}"
        );
        world.destroy_object(wire);
        world.tick_aoes();
        assert!(
            world.aoes.zones.is_empty(),
            "the zone goes with its placeable"
        );
    }

    #[test]
    fn invalid_area_missing_row_and_unsupported_shape_do_not_create_a_zone() {
        let (mut world, area, caster) = scene();
        let mut effect = Effect::new(5);
        let mut location = Location {
            area,
            position: [0.0; 3],
            orientation: [0.0, 1.0, 0.0],
        };
        let application = Application {
            creator: caster,
            ability: 10002,
            duration_type: 2,
            seconds: 10.0,
        };
        effect.integers.insert(0, 9999);
        assert!(world
            .create_location_aoe(&effect, &location, application)
            .is_none());
        effect.integers.insert(0, 2);
        assert!(world
            .create_location_aoe(&effect, &location, application)
            .is_none());
        effect.integers.insert(0, 1);
        location.area = caster;
        assert!(world
            .create_location_aoe(&effect, &location, application)
            .is_none());
        assert!(world.aoes.zones.is_empty());
    }

    #[test]
    #[ignore = "needs DAO_PATH; runs the shipped Inferno AOE and creature rules scripts"]
    fn inferno_location_runs_the_installed_persistent_spell_script() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (resources, names) = aurora::dao::index_dao_with_names(&game).unwrap();
        let mut world = World::new(std::sync::Arc::new(resources));
        world.set_resource_names(&names);
        world.set_perception(false);
        let area = world.insert(Object::new(object_type::AREA, "aoe_integration"));
        world.current_area = Some(area);
        let caster = actor(&mut world, area, [20.0, 0.0, 0.0]);
        let target = actor(&mut world, area, [0.0; 3]);
        world.enter_module_from_save(caster);
        let target_object = world.object_mut(target).unwrap();
        target_object.script = Some("creature_core".into());
        target_object.enable_events(true);
        for (id, group) in [(caster, 1), (target, 2)] {
            invoke(
                &mut DaHost::dao(&mut world),
                "SetGroupId",
                vec![Variable::Object(id), Variable::Int(group)],
            );
        }
        world.set_group_hostility(1, 2, 1);
        let mut effect = Effect::new(5);
        effect.integers.insert(0, 224);
        effect
            .payload
            .strings
            .insert(0, "spell_aoe_duration".into());
        let id = world
            .create_location_aoe(
                &effect,
                &Location {
                    area,
                    position: [0.0; 3],
                    orientation: [0.0, 1.0, 0.0],
                },
                Application {
                    creator: caster,
                    ability: 10002,
                    duration_type: 2,
                    seconds: 6.0,
                },
            )
            .expect("Inferno persistent row");
        assert_eq!(world.aoes.zones[&id].radius, 10.0);
        let before = world.rules.current(target, HEALTH);
        for _ in 0..240 {
            world.tick(1.0 / 30.0);
        }
        let after = world.rules.current(target, HEALTH);
        assert!(
            world.stats().errors.is_empty(),
            "{:?}",
            world.stats().errors
        );
        assert!(
            world.stats().unimplemented.is_empty(),
            "{:?}",
            world.stats().unimplemented
        );
        assert!(
            after < before,
            "Inferno must damage its hostile occupant: {before} -> {after}"
        );
        assert!(!world.contains(id), "temporary AOE expires");
        assert!(world
            .stats()
            .scripts
            .keys()
            .any(|name| name.starts_with("spell_aoe_duration")));
    }

    #[test]
    #[ignore = "needs DAO_PATH; checks the shipped Glyph of Warding entry/exit cleanup"]
    fn glyph_warding_buff_ends_on_exit_and_zone_destruction() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (resources, names) = aurora::dao::index_dao_with_names(&game).unwrap();
        let mut world = World::new(std::sync::Arc::new(resources));
        world.set_resource_names(&names);
        world.set_perception(false);
        let area = world.insert(Object::new(object_type::AREA, "aoe_integration"));
        world.current_area = Some(area);
        let caster = actor(&mut world, area, [20.0, 0.0, 0.0]);
        let target = actor(&mut world, area, [0.0; 3]);
        world.enter_module_from_save(caster);
        let target_object = world.object_mut(target).unwrap();
        target_object.script = Some("creature_core".into());
        target_object.enable_events(true);
        let mut effect = Effect::new(5);
        effect.integers.insert(0, 230);
        effect
            .payload
            .strings
            .insert(0, "spell_aoe_duration".into());
        for id in [caster, target] {
            invoke(
                &mut DaHost::dao(&mut world),
                "SetGroupId",
                vec![Variable::Object(id), Variable::Int(1)],
            );
        }
        world.set_group_hostility(1, 1, 0);
        assert!(!world.is_hostile_to(caster, target));
        let before = world.rules.value(target, crate::rules::tables::DEFENSE);
        let id = world
            .create_location_aoe(
                &effect,
                &Location {
                    area,
                    position: [0.0; 3],
                    orientation: [0.0, 1.0, 0.0],
                },
                Application {
                    creator: caster,
                    ability: 10601,
                    duration_type: 2,
                    seconds: 30.0,
                },
            )
            .expect("Glyph persistent row");
        world.tick(0.1);
        let inside = world.rules.value(target, crate::rules::tables::DEFENSE);
        assert!(
            inside > before,
            "friendly occupant receives the authored ward: {before} -> {inside}; effects {:?}; errors {:?}",
            world.effect_summary(target),
            world.stats().errors
        );
        assert_eq!(
            world.rules.modifier(target, crate::rules::tables::DEFENSE),
            30.0
        );
        assert_eq!(
            world.rules.modifier(target, 32),
            50.0,
            "the ward's second authored property pair"
        );
        assert_eq!(
            world
                .rules
                .modifier(target, crate::rules::tables::MISSILE_SHIELD),
            30.0,
            "the separate same-caster modify-property effect also remains active"
        );
        world.object_mut(target).unwrap().position = [3.0, 0.0, 0.0];
        world.tick(0.1);
        assert!((world.rules.value(target, crate::rules::tables::DEFENSE) - before).abs() < 0.001);
        world.object_mut(target).unwrap().position = [0.0; 3];
        world.tick(0.1);
        assert!(world.rules.value(target, crate::rules::tables::DEFENSE) > before);
        world.destroy_object(id);
        assert!(
            (world.rules.value(target, crate::rules::tables::DEFENSE) - before).abs() < 0.001,
            "teardown runs EXIT before removing its script receiver"
        );
        assert!(
            world.stats().errors.is_empty(),
            "{:?}",
            world.stats().errors
        );
        assert!(
            world.stats().unimplemented.is_empty(),
            "{:?}",
            world.stats().unimplemented
        );
    }
}
