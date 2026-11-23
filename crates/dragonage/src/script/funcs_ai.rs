//! Event, line of sight, hostility, perception, threat, tactics, ability and heartbeat routines,
//! over the state in [`crate::ai`].
//!
//! The C++ left all of these unimplemented. The semantics are choices made from the routine names,
//! the argument layout in the table, and the data, and each is listed in NOTES.md as unverified.
//! The routines that only record a value (AI level, presets, tactics) are kept so a script can read
//! back what it set; nothing in the port acts on them yet.

use std::time::Duration;

use nwscript::{new_array, Error, FunctionContext, ObjectId, Variable};

use super::funcs_combat::creature_param;
use super::funcs_object::{object_array, object_param};
use super::host::{DaHost, WorldRoutineFn};
use crate::actions::location_of;
use crate::ai::{Tactic, EYE_HEIGHT, HOSTILE};
use crate::events::{event_cell, EventType};
use crate::facing;
use crate::physics::Vec3;
use crate::world::{object_type, World};

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("SetEventScript", set_event_script),
    ("EnablevEvent", enable_vevent),
    ("RegisterEventListener", register_event_listener),
    ("UnregisterEventListener", unregister_event_listener),
    ("GetEventLocation", get_event_location),
    ("SetEventLocation", set_event_location),
    ("CheckLineOfSightObject", check_line_of_sight_object),
    ("CheckLineOfSightVector", check_line_of_sight_vector),
    ("GetGroupHostility", get_group_hostility),
    ("IsObjectHostile", is_object_hostile),
    (
        "GetNearestObjectByHostility",
        get_nearest_object_by_hostility,
    ),
    ("GetNearestObjectByGroup", get_nearest_object_by_group),
    ("GetClusterCenter", get_cluster_center),
    ("IsPerceiving", is_perceiving),
    ("GetPerceivedCreatureList", get_perceived_creature_list),
    ("IsPerceivingHostiles", is_perceiving_hostiles),
    ("IsPartyPerceivingHostiles", is_party_perceiving_hostiles),
    ("TriggerPerception", trigger_perception),
    ("ClearPerceptionList", clear_perception_list),
    ("ClearThreatTable", clear_threat_table),
    ("ClearEnemyThreat", clear_enemy_threat),
    ("UpdateThreatTable", update_threat_table),
    ("GetThreatTableSize", get_threat_table_size),
    ("GetThreatValueByIndex", get_threat_value_by_index),
    ("GetThreatValueByObjectID", get_threat_value_by_object_id),
    ("GetThreatEnemy", get_threat_enemy),
    ("GetAngleBetweenObjects", get_angle_between_objects),
    ("GetAILevel", get_ai_level),
    ("SetAILevel", set_ai_level),
    ("GetNumTactics", get_num_tactics),
    ("SetNumTactics", set_num_tactics),
    ("SetTacticEntry", set_tactic_entry),
    ("IsTacticEnabled", is_tactic_enabled),
    ("GetTacticCommandItemTag", get_tactic_command_item_tag),
    ("GetTacticTargetObject", get_tactic_target_object),
    ("GetTacticConditionObject", get_tactic_condition_object),
    ("GetTacticTargetType", get_tactic_target_type),
    ("GetTacticCondition", get_tactic_condition),
    ("GetTacticCommand", get_tactic_command),
    ("GetTacticCommandParam", get_tactic_command_param),
    ("GetTacticPresetID", get_tactic_preset_id),
    ("SetTacticPresetID", set_tactic_preset_id),
    ("AddTacticPresetID", add_tactic_preset_id),
    ("GetPackage", get_package),
    ("GetPackageAI", get_package_ai),
    ("IsPackageLoaded", is_package_loaded),
    ("InitHeartbeat", init_heartbeat),
    ("EndHeartbeat", end_heartbeat),
    ("GetAbilityList", get_ability_list),
    ("GetAbilityCount", get_ability_count),
    ("IsAbilityAvailable", is_ability_available),
    ("SetCooldown", set_cooldown),
    ("GetRemainingCooldown", get_remaining_cooldown),
    ("Engine_SetModalAbilityGUI", set_modal_ability_gui),
    ("IsModalAbilityActive", is_modal_ability_active),
    ("SetCanUseItem", set_can_use_item),
    ("CanUseItem", can_use_item),
];

/// Register every routine in this module with `host`, by name.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

/// The location variable of an event at `index`.
fn location_key(index: i32) -> String {
    format!("location:{index}")
}

/// The eye point of an object: its position raised by [`EYE_HEIGHT`].
fn eye_of(world: &World, id: ObjectId) -> Vec3 {
    let [x, y, z] = world.object(id).map_or([0.0; 3], |o| o.position);
    [x, y, z + EYE_HEIGHT]
}

/// A duration from seconds. None for zero, negative, NaN and out-of-range values.
fn seconds_to_duration(seconds: f32) -> Option<Duration> {
    Duration::try_from_secs_f32(seconds)
        .ok()
        .filter(|d| !d.is_zero())
}

pub(crate) fn int_array(values: impl IntoIterator<Item = i32>) -> Variable {
    let array = new_array();
    array
        .borrow_mut()
        .extend(values.into_iter().map(Variable::Int));
    Variable::Array(array)
}

/// The ability ids of a creature. Empty for an object that is not a creature.
pub(crate) fn creature_abilities(world: &mut World, id: ObjectId) -> Vec<i32> {
    if !world.ensure_creature(id) {
        return Vec::new();
    }
    world
        .rules
        .creatures
        .get(&id)
        .map(|c| c.abilities.clone())
        .unwrap_or_default()
}

/// The ids in `ids`, nearest to `origin` first. The sort is stable, so ties keep their order.
fn by_distance(world: &World, origin: ObjectId, mut ids: Vec<ObjectId>) -> Vec<ObjectId> {
    let at = world.object(origin).map_or([0.0; 3], |o| o.position);
    let key = |id: ObjectId| {
        world.object(id).map_or(f32::MAX, |o| {
            (0..3).map(|i| (o.position[i] - at[i]).powi(2)).sum::<f32>()
        })
    };
    ids.sort_by(|&a, &b| {
        key(a)
            .partial_cmp(&key(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    ids
}

/// Whether `perceiver` perceives any creature it is hostile to.
fn perceives_hostile(world: &mut World, perceiver: ObjectId) -> bool {
    world
        .ai
        .perceived_by(perceiver)
        .into_iter()
        .any(|other| world.hostility(perceiver, other) == Some(HOSTILE))
}

// --- Events -----------------------------------------------------------------------------------

/// `SetEventScript(obj, script)`: the script that runs for the object's events. An empty name
/// clears it.
fn set_event_script(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let script = ctx.params[1].as_str()?.to_string();
    if let Some(id) = object_param(world, ctx, 0) {
        if let Some(object) = world.object_mut(id) {
            object.script = (!script.is_empty()).then_some(script);
            object.script_set = true;
        }
    }
    Ok(())
}

/// `EnablevEvent(obj, enable, event)`: turns one event type on or off for the object. Handler
/// 0x658cc0 passes the third argument to 0x698c00 as the key and the second as the flag
/// (zero erases the key from the set at data+0x28c, anything else inserts it).
fn enable_vevent(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let enabled = ctx.params[1].as_int()? != 0;
    let event = EventType(ctx.params[2].as_int()?);
    if let Some(id) = object_param(world, ctx, 0) {
        if let Some(object) = world.object_mut(id) {
            object.set_event_enabled(event, enabled);
        }
    }
    Ok(())
}

/// `RegisterEventListener(obj, listener, event)`: from now on the listener gets a copy of each
/// `event` dispatched to `obj`. See [`World::notify_listeners`].
/// Handler 0x658db0 does nothing for event type 21 or for 105 and over.
fn register_event_listener(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let event = EventType(ctx.params[2].as_int()?);
    if event.0 == 0x15 || event.0 >= 0x69 {
        return Ok(());
    }
    if let (Some(owner), Some(listener)) =
        (object_param(world, ctx, 0), object_param(world, ctx, 1))
    {
        world.ai.add_listener(owner, event, listener);
    }
    Ok(())
}

fn unregister_event_listener(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let event = EventType(ctx.params[2].as_int()?);
    if let (Some(owner), Some(listener)) =
        (object_param(world, ctx, 0), object_param(world, ctx, 1))
    {
        world.ai.remove_listener(owner, event, listener);
    }
    Ok(())
}

/// `GetEventLocation(event, index)` (handler 0x658470): a location whose position is the vector
/// stored at `index` (zero when there is none), whose area is the area of the event's creator and
/// whose orientation is zero. A null event handle gives an error return in the engine; here a
/// null location.
fn get_event_location(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let Some(cell) = event_cell(&ctx.params[0]) else {
        ctx.ret = Variable::EngineType(None);
        return Ok(());
    };
    let (creator, stored) = {
        let event = cell.borrow();
        let stored = match event.variables.get(&location_key(index)) {
            Some(Variable::Vector(v)) => Some(*v),
            _ => None,
        };
        (event.creator, stored)
    };
    let area = world
        .object(creator)
        .and_then(|o| o.area.or_else(|| world.current_area()))
        .unwrap_or(ObjectId::INVALID);
    ctx.ret = crate::actions::location_value(crate::actions::Location {
        area,
        position: stored.unwrap_or([0.0; 3]),
        facing: 0.0,
    });
    Ok(())
}

/// `SetEventLocation(event, index, location)` (handler 0x6585f0): stores the position of the
/// location only (the engine keeps vectors on the event; the area and orientation are dropped)
/// and returns the event. A value that is not a location is ignored.
fn set_event_location(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let event = ctx.params[0].clone();
    let index = ctx.params[1].as_int()?;
    let position = location_of(&ctx.params[2]).map(|l| l.position);
    if let (Some(cell), Some(position)) = (event_cell(&event), position) {
        cell.borrow_mut()
            .variables
            .set(location_key(index), Variable::Vector(position));
    }
    ctx.ret = event;
    Ok(())
}

// --- Line of sight ----------------------------------------------------------------------------

/// The ray of `CheckLineOfSightObject` (0x668db0) between two objects: false across areas, else clear when nothing in the
/// area's collision blocks the line between their eye points.
pub(crate) fn objects_in_line_of_sight(world: &mut World, a: ObjectId, b: ObjectId) -> bool {
    let area_of = |id: ObjectId| world.object(id).and_then(|o| o.area);
    if matches!((area_of(a), area_of(b)), (Some(x), Some(y)) if x != y) {
        return false;
    }
    let (from, to) = (eye_of(world, a), eye_of(world, b));
    world.line_clear(from, to)
}

impl World {
    /// Whether nothing in the area's collision blocks the line between `a` and `b` (the `CheckLineOfSightObject` ray);
    /// the window's target cycling uses it (pass 739, GUESSED: the exe's in-view rule for the select-next-target messages
    /// is not decoded).
    pub fn line_of_sight(&mut self, a: ObjectId, b: ObjectId) -> bool {
        objects_in_line_of_sight(self, a, b)
    }
}

/// `CheckLineOfSightObject(a, b)` (handler 0x668db0): 1 if nothing in the area's collision blocks
/// the line from a point 1.8 above one object to the same point above the other. 0 if either
/// object is missing or they are in different areas.
fn check_line_of_sight_object(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let clear = match (object_param(world, ctx, 0), object_param(world, ctx, 1)) {
        (Some(a), Some(b)) => objects_in_line_of_sight(world, a, b),
        _ => false,
    };
    ctx.ret = Variable::Int(clear as i32);
    Ok(())
}

/// `CheckLineOfSightVector(origin, target)` (handler 0x655ca0): the same ray, between the two
/// points each raised by 1.8 (the engine adds the height to both). 0 when the running object
/// has no area.
fn check_line_of_sight_vector(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let [fx, fy, fz] = ctx.params[0].as_vector()?;
    let [tx, ty, tz] = ctx.params[1].as_vector()?;
    let from = [fx, fy, fz + EYE_HEIGHT];
    let to = [tx, ty, tz + EYE_HEIGHT];
    ctx.ret = Variable::Int(world.line_clear(from, to) as i32);
    Ok(())
}

// --- Hostility --------------------------------------------------------------------------------

/// `GetGroupHostility(group1, group2)`: the stored value, else friendly within a group and hostile
/// between groups.
fn get_group_hostility(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let a = ctx.params[0].as_int()?;
    let b = ctx.params[1].as_int()?;
    ctx.ret = Variable::Int(world.group_relation(a, b));
    Ok(())
}

/// `IsObjectHostile(a, b)`: 1 if `a` stands hostile toward `b`. 0 for a missing object or one
/// that is not a creature.
fn is_object_hostile(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let hostile = match (object_param(world, ctx, 0), object_param(world, ctx, 1)) {
        (Some(a), Some(b)) => world.hostility(a, b) == Some(HOSTILE),
        _ => false,
    };
    ctx.ret = Variable::Int(hostile as i32);
    Ok(())
}

/// `GetClusterCenter(caster, ability, minimum, percent, _)` (handler 0x671980; the search is [`World::cluster_center`]):
/// the mean position of the best cluster of enemies as a location in the caster's area, or the null location. The
/// location's orientation is the zero vector of the default-constructed location the exe fills in (0x7abd00).
fn get_cluster_center(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ability = ctx.params[1].as_int()?;
    let minimum = ctx.params[2].as_int()?;
    let percent = ctx.params[3].as_int()?;
    let found = object_param(world, ctx, 0)
        .and_then(|caster| world.cluster_center(caster, ability, minimum, percent));
    if std::env::var_os("DAO_CMD_LOG").is_some() {
        eprintln!(
            "[cluster] {:?} ability {ability} minimum {minimum} percent {percent} -> {found:?}",
            ctx.params[0].as_object().ok()
        );
    }
    ctx.ret = match found {
        Some((area, position)) => {
            Variable::EngineType(Some(nwscript::Engine::new(super::funcs_query::Location {
                area,
                position,
                orientation: [0.0; 3],
            })))
        }
        None => Variable::EngineType(None),
    };
    Ok(())
}

/// The first test of the candidate filter `0x67fec0` (the one the nearest-object worker `0x6849c0` runs on every
/// candidate): the candidate's Active flag, read through its sub-object's vcall +0x6c (`0x699fa0`, the byte at +0x255
/// and the byte at +0x3b1, what `GetObjectActive` reads). The filter's context gate (`ctx+0x14`) is not set by the
/// group and hostility calls, so the test applies to them. An inactive creature (Active 0) is never a candidate.
fn is_active(world: &World, id: ObjectId) -> bool {
    let active = world.object(id).is_some_and(|o| o.active);
    if !active && std::env::var_os("DAO_PERCEPTION_LOG").is_some() {
        eprintln!("[nearest313] {id:?} is inactive: not a nearest-object candidate (0x67fec0)");
    }
    active
}

/// `GetNearestObjectByHostility(target, hostile, type, count, alive, perceived, includeSelf)` (handler 0x671510 case
/// 0x7f -> the worker 0x6849c0, which tests every candidate with 0x67fec0): up to `count` objects nearest to `target`,
/// nearest first, that pass the filter. `type` is an object-type mask (-1 for all). `hostile` is a flag, not a stance:
/// nonzero keeps the candidates hostile to the target (`0x64b900`), 0 keeps every candidate (the shipped scripts always
/// pass 1). `alive` (nonzero) keeps those with health above zero (`0x695300`, the test `IsDead` uses). `perceived`
/// (nonzero) keeps those in the target's perceived set (`0x8704d0` over the set at +0xc18, as `IsPerceiving`). The
/// target itself is put first only when includeSelf is set and it passes the same filter. A count below 1 is 1.
fn get_nearest_object_by_hostility(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let ids = match object_param(world, ctx, 0) {
        Some(target) => {
            let hostile = ctx.params[1].as_int()? != 0;
            let mask = ctx.params[2].as_int()? as u32;
            let count = ctx.params[3].as_int()?.max(1) as usize;
            let alive = ctx.params[4].as_int()? != 0;
            let perceived = ctx.params[5].as_int()? != 0;
            let include_self = ctx.params[6].as_int()? != 0;

            let passes = |world: &mut World, id: ObjectId| {
                let in_type = world.object(id).is_some_and(|o| o.object_type & mask != 0);
                in_type
                    && is_active(world, id)
                    && (!hostile || world.hostility(target, id) == Some(HOSTILE))
                    && (!alive || !super::funcs_group::object_is_dead(world, id))
                    && (!perceived || world.ai.perceives(target, id))
            };
            // The same area scope as the group call below (0x6849c0 walks the target's area, pass 466).
            let mut matching = Vec::new();
            for id in world.objects_in_order() {
                if id != target
                    && super::funcs_object::in_search_area(world, target, id)
                    && passes(world, id)
                {
                    matching.push(id);
                }
            }

            let mut out = Vec::new();
            if include_self && passes(world, target) {
                out.push(target);
            }
            let left = count.saturating_sub(out.len());
            out.extend(by_distance(world, target, matching).into_iter().take(left));
            out
        }
        None => Vec::new(),
    };
    ctx.ret = object_array(ids);
    Ok(())
}

/// `GetNearestObjectByGroup(target, group, type, count, alive, perceived, includeSelf)` (handler 0x671510, ids 433 to
/// 436; the group case reads the target, the group, the type mask, the count and then three flags into the same worker
/// as `GetNearestObjectByHostility`, 0x6849c0, which tests every candidate with 0x67fec0): up to `count` creatures of
/// `group`, nearest first. `type` is an object-type mask (-1 for all); a group of -1 matches every group (0x67fec0 skips
/// the group test for -1). `alive` (nonzero) keeps the living (`0x695300`); `perceived` (nonzero) keeps those in the
/// target's perceived set (`0x8704d0` over +0xc18). The target is put first only when `includeSelf` is set and it passes
/// the same filter; otherwise it is never its own result. The count is taken after the filter, so a corpse beside the
/// target does not use one of the places: the creature scripts' group call (`rules_core` PERCEPTION_APPEAR, the
/// `AI_HELP_TEAM_STATUS` alert, asks for the five nearest living, perceived group mates) relied on that.
fn get_nearest_object_by_group(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let ids = match object_param(world, ctx, 0) {
        Some(target) => {
            let group = ctx.params[1].as_int()?;
            let mask = ctx.params[2].as_int()? as u32;
            let count = ctx.params[3].as_int()?.max(1) as usize;
            let alive = ctx.params[4].as_int()? != 0;
            let perceived = ctx.params[5].as_int()? != 0;
            let include_self = ctx.params[6].as_int()? != 0;

            let passes = |world: &mut World, id: ObjectId| {
                let in_type = world.object(id).is_some_and(|o| o.object_type & mask != 0);
                in_type
                    && is_active(world, id)
                    && (group == -1 || crate::script::funcs_group::group_of(world, id) == group)
                    && (!alive || !super::funcs_group::object_is_dead(world, id))
                    && (!perceived || world.ai.perceives(target, id))
            };
            // The worker walks the object list of the target's own area (0x695180 = the area's list, which 0x6849c0
            // searches from the target's slot outwards), so a creature of another area is never a candidate. A target
            // with no area (a bare test world) is not scoped.
            let mut matching = Vec::new();
            for id in world.objects_in_order() {
                if id != target
                    && super::funcs_object::in_search_area(world, target, id)
                    && passes(world, id)
                {
                    matching.push(id);
                }
            }

            let mut out = Vec::new();
            if include_self && passes(world, target) {
                out.push(target);
            }
            let left = count.saturating_sub(out.len());
            out.extend(by_distance(world, target, matching).into_iter().take(left));
            out
        }
        None => Vec::new(),
    };
    ctx.ret = object_array(ids);
    Ok(())
}

// --- Perception -------------------------------------------------------------------------------

/// `IsPerceiving(perceiver, target)`: 1 if the creature perceives the other at the last
/// perception update.
fn is_perceiving(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let perceiving = match (object_param(world, ctx, 0), object_param(world, ctx, 1)) {
        (Some(a), Some(b)) => world.ai.perceives(a, b),
        _ => false,
    };
    ctx.ret = Variable::Int(perceiving as i32);
    Ok(())
}

/// `GetPerceivedCreatureList(obj, filter)` (handler 0x670d40 -> 0x6b3330): the creatures `obj`
/// perceives, in creation order. Filter 0 keeps all of them, 1 only those hostile to `obj`; any
/// other filter gives an empty list.
fn get_perceived_creature_list(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let filter = ctx.params[1].as_int()?;
    let ids = match object_param(world, ctx, 0) {
        Some(perceiver) if filter == 0 || filter == 1 => {
            let seen: Vec<ObjectId> = world
                .objects_in_order()
                .into_iter()
                .filter(|&id| world.ai.perceives(perceiver, id))
                .collect();
            seen.into_iter()
                .filter(|&id| filter == 0 || world.hostility(perceiver, id) == Some(HOSTILE))
                .collect()
        }
        _ => Vec::new(),
    };
    ctx.ret = object_array(ids);
    Ok(())
}

/// `IsPerceivingHostiles(obj)`: 1 if the creature perceives one it is hostile to.
fn is_perceiving_hostiles(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let found = object_param(world, ctx, 0).is_some_and(|id| perceives_hostile(world, id));
    ctx.ret = Variable::Int(found as i32);
    Ok(())
}

/// `IsPartyPerceivingHostiles(obj)`: 1 if any party member perceives a creature it is hostile to.
/// The argument is not used: the party is the one the world holds (see `World::party_members`).
fn is_party_perceiving_hostiles(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let _ = ctx;
    if std::env::var_os("DAO_PERCEPTION_LOG").is_some() {
        for member in world.party_members() {
            for other in world.ai.perceived_by(member) {
                if world.hostility(member, other) == Some(HOSTILE) {
                    let o = world.object(other);
                    eprintln!(
                        "[perceive] {member:?} sees hostile {other:?} {} dead {} static {} at {:?}",
                        o.map_or(String::new(), |o| o.resref.clone()),
                        world.is_dead(other),
                        o.is_some_and(|o| o.static_creature),
                        o.map(|o| o.position)
                    );
                }
            }
        }
    }
    let found = world
        .party_members()
        .into_iter()
        .any(|member| perceives_hostile(world, member));
    ctx.ret = Variable::Int(found as i32);
    Ok(())
}

/// The distance (metres, in the XY plane) inside which `TriggerPerception` works: the engine's check
/// (0x6a2bb0) compares `sqrt(dx * dx + dy * dy)` of the two positions (0x67a000 leaves z out) with the double 60.0
/// at 0xb03bf8.
const TRIGGER_PERCEPTION_RANGE: f32 = 60.0;

/// `TriggerPerception(perceiver, target)` (0x65a7b0 -> 0x6b32a0 -> 0x6b3240 -> 0x6afcf0): queues PERCEPTION_APPEAR
/// for the perceiver, with the seen creature as event target, if the perceiver does not perceive it now, the two
/// stand less than 60 m apart (XY plane) and are not the same creature. The event is the one the perception update
/// builds (`World::perception_appear_event`): object 0 is the target and integer 0 says whether the pair is hostile,
/// and integer 1 carries its stealth. The shipped rules_core case 25 skips the normal threat update for stealth. The target then joins the perceiver's set, as the engine adds it (0x6b3240 with flag 0), unless it is a
/// stealthy hostile (0x6a44d0), so the next update does not send the APPEAR again. 1 if the event was queued.
fn trigger_perception(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let mut queued = false;
    if let (Some(perceiver), Some(target)) =
        (creature_param(world, ctx, 0), creature_param(world, ctx, 1))
    {
        let near = match (world.object(perceiver), world.object(target)) {
            (Some(a), Some(b)) => {
                let (dx, dy) = (a.position[0] - b.position[0], a.position[1] - b.position[1]);
                (dx * dx + dy * dy).sqrt() < TRIGGER_PERCEPTION_RANGE
            }
            _ => false,
        };
        // 0x6a2bb0 also asks both creatures for virtual +0x1d0 and refuses a value of 1 (not decoded; read as "down":
        // the same call guards the event delivery in 0x7f6690, and a dead attacker must not pull the party into combat)
        let up = !world.is_down(perceiver) && !world.is_down(target);
        if near && up && perceiver != target && !world.ai.perceives(perceiver, target) {
            if std::env::var_os("DAO_PERCEPTION_LOG").is_some() {
                eprintln!("[perception] TRIGGER {perceiver:?} <- {target:?}");
            }
            queued = true;
            if world.trigger_inserts(perceiver, target) {
                world.ai.insert_perceived(perceiver, target);
            }
            let event = world.perception_appear_event(perceiver, target);
            world.signal_event(event, None);
        }
    }
    ctx.ret = Variable::Int(queued as i32);
    Ok(())
}

/// `ClearPerceptionList(obj)`: forgets what the creature perceives. No events fire; the next
/// perception update reports what it sees again.
fn clear_perception_list(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(id) = object_param(world, ctx, 0) {
        world.ai.clear_perceived(id);
    }
    Ok(())
}

// --- Threat -----------------------------------------------------------------------------------

fn clear_threat_table(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(id) = creature_param(world, ctx, 0) {
        world.ai.clear_threat(id);
    }
    Ok(())
}

fn clear_enemy_threat(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(owner) = creature_param(world, ctx, 0) {
        let enemy = ctx.params[1].as_object()?;
        world.ai.clear_enemy(owner, enemy);
    }
    Ok(())
}

/// `UpdateThreatTable(obj, enemy, amount)`: adds `amount` to the threat the creature holds against
/// the enemy (see [`crate::ai::AiState::add_threat`]: a total below zero becomes zero and the entry stays, the exe's
/// 0x741d80; pass 656 corrected this line, which said the enemy left the table).
fn update_threat_table(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let amount = ctx.params[2].as_float()?;
    if let Some(owner) = creature_param(world, ctx, 0) {
        let enemy = ctx.params[1].as_object()?;
        world.ai.add_threat(owner, enemy, amount);
        if crate::tactics::tactics_log_enabled() {
            eprintln!(
                "[threat] {owner:?} += {amount:.2} on {enemy:?}: {:?}",
                world.ai.threat_ranked(owner)
            );
        }
    }
    Ok(())
}

fn get_threat_table_size(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let size = creature_param(world, ctx, 0).map_or(0, |id| world.ai.threat_ranked(id).len());
    ctx.ret = Variable::Int(size as i32);
    Ok(())
}

/// `GetThreatValueByIndex(obj, index)`: the threat of the index-th enemy, most threatening first.
/// 0 past the end of the table.
fn get_threat_value_by_index(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let value = creature_param(world, ctx, 0)
        .and_then(|id| {
            let ranked = world.ai.threat_ranked(id);
            usize::try_from(index)
                .ok()
                .and_then(|i| ranked.get(i).map(|&(_, v)| v))
        })
        .unwrap_or(0.0);
    ctx.ret = Variable::Float(value);
    Ok(())
}

fn get_threat_value_by_object_id(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let enemy = ctx.params[1].as_object()?;
    let value =
        creature_param(world, ctx, 0).map_or(0.0, |owner| world.ai.threat_value(owner, enemy));
    ctx.ret = Variable::Float(value);
    Ok(())
}

/// `GetThreatEnemy(obj, index)`: the enemy at `index` in the threat order, or an invalid object.
fn get_threat_enemy(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let enemy = creature_param(world, ctx, 0).and_then(|id| {
        let ranked = world.ai.threat_ranked(id);
        usize::try_from(index)
            .ok()
            .and_then(|i| ranked.get(i).map(|&(enemy, _)| enemy))
    });
    ctx.ret = Variable::Object(enemy.unwrap_or(ObjectId::INVALID));
    Ok(())
}

// --- Angles -----------------------------------------------------------------------------------

/// `GetAngleBetweenObjects(a, b)` as the exe computes it (handler 0x655910): 180 plus a signed angle, so the
/// answer runs from 0 to 360 (verified in the decompile). The direction is from `b` to `a`, normalised in the
/// plane (0x451a30; a zero offset gives the unit X axis). The unsigned angle is between `a`'s facing and that
/// direction (0x4d4b80); its sign is negative when the cross product of facing and direction is below zero
/// (0x4d4cc0). So `b` straight behind `a` gives 180, and 90 is the side of `a` that its left hand is on.
/// 0 for a missing object.
pub(crate) fn angle_between(world: &World, a: ObjectId, b: ObjectId) -> Option<f32> {
    let (ao, bo) = (world.object(a)?, world.object(b)?);
    let face = facing::forward(ao.orientation);
    let offset = [
        ao.position[0] - bo.position[0],
        ao.position[1] - bo.position[1],
    ];
    let len = (offset[0] * offset[0] + offset[1] * offset[1]).sqrt();
    let dir = if len < 1e-6 {
        [1.0, 0.0]
    } else {
        [offset[0] / len, offset[1] / len]
    };
    let dot = face[0] * dir[0] + face[1] * dir[1];
    let cross = face[0] * dir[1] - face[1] * dir[0];
    let unsigned = cross.abs().atan2(dot).to_degrees();
    let signed = if cross < 0.0 { -unsigned } else { unsigned };
    Some(180.0 + signed)
}

/// `GetAngleBetweenObjects(a, b)`, see [`angle_between`].
fn get_angle_between_objects(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let angle = match (object_param(world, ctx, 0), object_param(world, ctx, 1)) {
        (Some(a), Some(b)) => angle_between(world, a, b).unwrap_or(0.0),
        _ => 0.0,
    };
    ctx.ret = Variable::Float(angle);
    Ok(())
}

// --- AI level and tactics ---------------------------------------------------------------------

fn get_ai_level(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // Handler 0x659de0 answers -1 when the id names no object with a data component.
    let level = object_param(world, ctx, 0).map_or(-1, |id| world.ai.ai_level(id));
    ctx.ret = Variable::Int(level);
    Ok(())
}

fn set_ai_level(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let level = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        world.ai.set_ai_level(id, level);
    }
    Ok(())
}

fn get_num_tactics(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let count = object_param(world, ctx, 0).map_or(0, |id| world.ai.tactics(id).len());
    ctx.ret = Variable::Int(count as i32);
    Ok(())
}

/// `SetNumTactics(obj, count, type)`: the number of tactic entries. The type is not used.
fn set_num_tactics(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let count = ctx.params[1].as_int()?.max(0) as usize;
    if let Some(id) = object_param(world, ctx, 0) {
        world.ai.set_tactic_count(id, count);
    }
    Ok(())
}

/// Native 0x6615f0 reads FollowerAI on the target, condition, its base and the
/// command. The command list at 0x7afe80 also requires a matching ValidForTarget bit.
fn valid_tactic_rows(world: &mut World, actor: ObjectId, tactic: &Tactic) -> bool {
    use super::funcs_m2da::m2da_int_by_hash;
    const FOLLOWER_AI: u32 = 0x2a1a_f533;
    const CONDITION_BASE: u32 = 0x56bb_2ec7;
    const TARGET_TYPE: u32 = 0x12a0_2374;
    const VALID_FOR_TARGET: u32 = 0x7748_5db5;
    let Some(base) = m2da_int_by_hash(world, 137, CONDITION_BASE, tactic.condition) else {
        return false;
    };
    if ![
        (137, tactic.condition),
        (139, base),
        (140, tactic.target_type),
        (141, tactic.command),
    ]
    .into_iter()
    .all(|(sheet, id)| m2da_int_by_hash(world, sheet, FOLLOWER_AI, id).unwrap_or(0) != 0)
    {
        return false;
    }
    let target = m2da_int_by_hash(world, 140, TARGET_TYPE, tactic.target_type).unwrap_or(0);
    let allowed = m2da_int_by_hash(world, 141, VALID_FOR_TARGET, tactic.command).unwrap_or(0);
    if target & allowed == 0 {
        return false;
    }
    const USE_TYPE: u32 = 0xacef_c4c2;
    const USE_ITEM: u32 = 0x58d1_de43;
    const SHOW_IN_TACTICS: u32 = 0x50a3_0845;
    const ABILITY_TARGET: u32 = 0x0f64_2429;
    const AOE_TYPE: u32 = 0x2eb7_565c;
    const FILTER_AOE: u32 = 0x8a2e_61df;
    let use_type = m2da_int_by_hash(world, 141, USE_TYPE, tactic.command);
    let Some(use_item) = m2da_int_by_hash(world, 141, USE_ITEM, tactic.command) else {
        return false;
    };
    // 0x7b0040 accepts the command ID if the corresponding choice is available;
    // the native Slot 2 accepts even a nonexistent subcommand in this case.
    match use_type {
        Some(0) => true,
        Some(4) if use_item != 0 => {
            // 0x7ac000 maps Self to bit 1, Enemy to 4 and the other selectors to Ally (2).
            let target_mask = match tactic.target_type {
                1 => 1,
                3 => 4,
                _ => 2,
            };
            world.usable_items().into_iter().any(|item| {
                let ability = world.game.int_or(item, "ItemAbility", 0);
                m2da_int_by_hash(world, 1, SHOW_IN_TACTICS, ability).unwrap_or(0) != 0
                    && m2da_int_by_hash(world, 1, ABILITY_TARGET, ability).unwrap_or(0)
                        & target_mask
                        != 0
            })
        }
        Some(kind @ (2 | 4)) => {
            let aoe_only = m2da_int_by_hash(world, 139, FILTER_AOE, base).unwrap_or(0) != 0;
            world
                .creature_ability_list(actor)
                .into_iter()
                .any(|ability| {
                    if m2da_int_by_hash(world, 1, USE_TYPE, ability) != Some(kind)
                        || m2da_int_by_hash(world, 1, SHOW_IN_TACTICS, ability).unwrap_or(0) == 0
                    {
                        return false;
                    }
                    // 0x7aef50 accepts any visible mode. 0x7aed50 additionally
                    // requires both active-ability columns and honors FilterAOE.
                    kind == 2
                        || (m2da_int_by_hash(world, 1, ABILITY_TARGET, ability).is_some()
                            && m2da_int_by_hash(world, 1, AOE_TYPE, ability)
                                .is_some_and(|aoe| !aoe_only || aoe != 0))
                })
        }
        _ => false,
    }
}

/// `SetTacticEntry(obj, index, enabled, targetType, condition, command, commandParam = 0)`. The
/// order is the one `creature_core` calls it in (ACTION 319 with 7 arguments, its pushes are
/// `1, 3, 31, 2, 0` after the index 1): enabled is the first constant after the index, and the
/// command parameter is the ability id and defaults to 0. The index the scripts pass is 1-based:
/// handler 0x6615f0 and the getters (0x66acc0 and the others) subtract 1 first. An index past the
/// count set by SetNumTactics is ignored. The engine converts the constants through its tactics
/// tables (components 0x89, 0x8b, 0x8c, 0x8d) before it stores them, and IsTacticEnabled answers
/// whether all four converted values and a flag are set; the port keeps the constants.
fn set_tactic_entry(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?.saturating_sub(1);
    let tactic = Tactic {
        enabled: ctx.params[2].as_int()? != 0,
        target_type: ctx.params[3].as_int()?,
        condition: ctx.params[4].as_int()?,
        command: ctx.params[5].as_int()?,
        command_param: ctx.params[6].as_int()?,
        command_item: 0,
        ..Default::default()
    };
    if let Some(id) = object_param(world, ctx, 0) {
        if world.ai.tactic(id, index).is_some() && valid_tactic_rows(world, id, &tactic) {
            world.ai.set_tactic(id, index, tactic);
        }
    }
    Ok(())
}

/// The tactic entry (1-based `index` in parameter 1) of the object in parameter 0, as an integer
/// field of it.
fn tactic_field(
    world: &mut World,
    ctx: &FunctionContext<'_>,
    field: fn(&Tactic) -> i32,
) -> Result<i32, Error> {
    let index = ctx.params[1].as_int()?.saturating_sub(1);
    Ok(object_param(world, ctx, 0)
        .and_then(|id| world.ai.tactic(id, index))
        .map_or(0, |t| field(&t)))
}

/// `GetTacticCommandItemTag(obj, index)` (374, handler 0x6614f0): the tag of the item the entry names. The handler
/// reads the entry's string field +0x128 and returns it; SetTacticEntry never writes that field, so only the item
/// the Tactics screen named counts. The port keeps the item as an object (`Tactic::command_item`), so the tag is the
/// tag of that object. "" for no item, a missing object, or an index the list does not have.
fn get_tactic_command_item_tag(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?.saturating_sub(1);
    let tag = object_param(world, ctx, 0)
        .and_then(|id| world.ai.tactic(id, index))
        .and_then(|t| u32::try_from(t.command_item).ok().filter(|&item| item != 0))
        .and_then(|item| world.object(ObjectId(item)))
        .map_or_else(String::new, |o| o.tag.clone());
    ctx.ret = Variable::String(tag);
    Ok(())
}

fn is_tactic_enabled(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?.saturating_sub(1);
    let enabled = object_param(world, ctx, 0)
        .and_then(|id| world.ai.tactic(id, index))
        .is_some_and(|t| t.enabled && t.target_type != 0 && t.condition != 0 && t.command != 0);
    ctx.ret = Variable::Int(enabled as i32);
    Ok(())
}

/// `GetTacticTargetObject(obj, index)` (372, handler 0x66ae10) and `GetTacticConditionObject` (373, 0x66af30): the object
/// the entry holds (the handler reads the entry like the type getters, `index - 1`, and pushes the field; a missing
/// creature or entry gives the invalid object). The rules answer a Hero or Main Controlled target by themselves
/// (`rules_core` 0x262D0) and take every other target's object from here.
fn get_tactic_target_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Object(tactic_object(world, ctx, |t| t.target_object)?);
    Ok(())
}

fn get_tactic_condition_object(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = Variable::Object(tactic_object(world, ctx, |t| t.condition_object)?);
    Ok(())
}

fn tactic_object(
    world: &mut World,
    ctx: &FunctionContext<'_>,
    field: fn(&Tactic) -> i32,
) -> Result<ObjectId, Error> {
    let object = tactic_field(world, ctx, field)?;
    Ok(u32::try_from(object)
        .ok()
        .filter(|&id| id != 0)
        .map_or(ObjectId::INVALID, ObjectId))
}

fn get_tactic_target_type(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = tactic_field(world, ctx, |t| t.target_type)?;
    ctx.ret = Variable::Int(value);
    Ok(())
}

fn get_tactic_condition(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = tactic_field(world, ctx, |t| t.condition)?;
    ctx.ret = Variable::Int(value);
    Ok(())
}

fn get_tactic_command(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = tactic_field(world, ctx, |t| t.command)?;
    if crate::tactics::tactics_log_enabled() {
        // The script reads a row's command when it evaluates the row (`rules_core`): one line per row read.
        let index = ctx.params[1].as_int()?;
        let owner = object_param(world, ctx, 0);
        let row = owner.and_then(|id| world.ai.tactic(id, index - 1).map(|t| (id, t)));
        if let Some((id, t)) = row {
            eprintln!(
                "[tactics] read {id:?} row {index} enabled {} target {} condition {} command {} param {}",
                t.enabled as i32, t.target_type, t.condition, t.command, t.command_param
            );
        } else {
            eprintln!("[tactics] read {owner:?} row {index}: no such row");
        }
    }
    ctx.ret = Variable::Int(value);
    Ok(())
}

fn get_tactic_command_param(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = tactic_field(world, ctx, |t| t.command_param)?;
    ctx.ret = Variable::Int(value);
    Ok(())
}

fn get_tactic_preset_id(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = object_param(world, ctx, 0)
        .filter(|&id| world.has_tactics_manager(id))
        .map_or(0, |id| world.ai.preset_id(id));
    ctx.ret = Variable::Int(id);
    Ok(())
}

fn set_tactic_preset_id(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let preset = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0).filter(|&id| world.has_tactics_manager(id)) {
        if world.ai.set_preset(id, preset) {
            let count = world.ai.tactics(id).len();
            world.ai.set_tactics(id, vec![Tactic::blank(); count]);
            let mut event = crate::events::Event::new(EventType::LOAD_TACTICS_PRESET, id, id);
            event.set_int(0, preset);
            event.set_object(0, id);
            world.signal_event(event, None);
        }
    }
    Ok(())
}

fn add_tactic_preset_id(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let preset = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0).filter(|&id| world.has_tactics_manager(id)) {
        world.ai.add_preset(id, preset);
    }
    Ok(())
}

// --- Packages ---------------------------------------------------------------------------------

/// `GetPackage(obj)`: the `Package` of the creature's blueprint, 0 when there is none.
fn get_package(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let package = object_param(world, ctx, 0).map_or(0, |id| world.blueprint_int(id, "Package"));
    ctx.ret = Variable::Int(package);
    Ok(())
}

/// `GetPackageAI(obj)`: the `PackageAI` of the creature's blueprint, 0 when there is none.
fn get_package_ai(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let package = object_param(world, ctx, 0).map_or(0, |id| world.blueprint_int(id, "PackageAI"));
    ctx.ret = Variable::Int(package);
    Ok(())
}

/// `IsPackageLoaded(name)`: 1 if the running campaign mounted the named package.
fn is_package_loaded(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let name = ctx.params[0].as_str()?.to_string();
    ctx.ret = Variable::Int(world.package_loaded(&name) as i32);
    Ok(())
}

// --- Heartbeats -------------------------------------------------------------------------------

/// `InitHeartbeat(obj, seconds)`: from now on the object gets a HEARTBEAT2 event every `seconds`
/// of game time. A zero or negative interval does nothing.
fn init_heartbeat(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // Handler 0x666380 stores the interval at creature+0xc98 and zeroes the accumulator at +0xc9c;
    // an interval of zero or less is "no heartbeat", the same as EndHeartbeat (0x69f460).
    let interval = seconds_to_duration(ctx.params[1].as_float()?);
    if let Some(id) = object_param(world, ctx, 0) {
        match interval {
            Some(interval) => {
                let now = world.now();
                world.ai.start_heartbeat(id, interval, now);
            }
            None => world.ai.stop_heartbeat(id),
        }
    }
    Ok(())
}

fn end_heartbeat(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(id) = object_param(world, ctx, 0) {
        world.ai.stop_heartbeat(id);
    }
    Ok(())
}

// --- Abilities --------------------------------------------------------------------------------

/// Native 0x71d920 appends the talent, spell and skill lists in that order.
fn get_ability_list(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let kind = ctx.params[1].as_int()?;
    let on_cooldown = ctx.params[2].as_int()? != 0;
    let mut lists: [Vec<i32>; 3] = Default::default();
    if let Some(owner) = object_param(world, ctx, 0) {
        let abilities = creature_abilities(world, owner);
        let sheet = world.script.twodas.merged(&world.resources, "abi_");
        let now = world.now();
        for ability in abilities {
            let row = sheet
                .as_ref()
                .and_then(|s| s.row(s.row_for_numeric_id(ability)?));
            let category = row.map_or(0, |r| r.int("AbilityType"));
            if (1..=3).contains(&category)
                && (kind == 0 || kind == category)
                && (!on_cooldown
                    || !world
                        .ai
                        .cooldown_remaining(owner, ability, "", now)
                        .is_zero())
            {
                lists[(category - 1) as usize].push(ability);
            }
        }
    }
    ctx.ret = int_array(lists.into_iter().flatten());
    Ok(())
}

/// 0x71a2f0 counts four lists. The optional filter is GUIType (row +0x1b8,
/// bound at 0x75b743). Invalid nonzero kinds select the first list (0x7199d0).
fn get_ability_count(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let kind = if ctx.params_specified > 1 {
        ctx.params[1].as_int()?
    } else {
        -1
    };
    let gui = if ctx.params_specified > 2 {
        ctx.params[2].as_int()?
    } else {
        -1
    };
    let kind = if (0..=4).contains(&kind) { kind } else { 1 };
    let mut count = 0;
    if let Some(owner) = object_param(world, ctx, 0) {
        let mut abilities = creature_abilities(world, owner);
        if (kind == 0 || kind == 4) && world.ensure_creature(owner) {
            abilities.extend(world.item_abilities_for(owner));
        }
        if let Some(sheet) = world.script.twodas.merged(&world.resources, "abi_") {
            for ability in abilities {
                let row = sheet
                    .row_for_numeric_id(ability)
                    .and_then(|idx| sheet.row(idx));
                if row.is_some_and(|r| {
                    let category = r.int("AbilityType");
                    (1..=4).contains(&category)
                        && (kind == 0 || kind == category)
                        && (gui == 0 || gui == r.int("GUIType"))
                }) {
                    count += 1;
                }
            }
        }
    }
    ctx.ret = Variable::Int(count);
    Ok(())
}

/// `IsAbilityAvailable(obj, ability)`: for an ability the creature has, 1 while no cooldown on it is running. For one it
/// does not have, 1 when it could learn it: the exe's routine (0x71bef0, from the script routine at 0x65a690) tests the
/// ability's prerequisites (level, prerequisite ability held, attribute base) and not ownership, and the autolevel of
/// `sys_chargen` (`AL_AddSkill`, `AL_SpendTalentSpellPoints`) asks it of abilities the companion does not own yet, so
/// the owned-only answer left every autoleveled companion's talent and skill points unspent (pass 690). The exe's last
/// term (a combat-training rank for the talents of a `CombatTraining` GUI type) is not applied.
fn is_ability_available(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ability = ctx.params[1].as_int()?;
    let now = world.now();
    let available = match object_param(world, ctx, 0) {
        Some(id) if creature_abilities(world, id).contains(&ability) => {
            !world.ai.cooldown_running(id, ability, now)
        }
        Some(id) => world.ability_prerequisites_met(id, ability),
        None => false,
    };
    ctx.ret = Variable::Int(available as i32);
    Ok(())
}

/// `SetCooldown(obj, ability, seconds, name)`: the ability cannot be used for `seconds`, under
/// `name` (empty for the default). Zero or negative clears that cooldown.
fn set_cooldown(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ability = ctx.params[1].as_int()?;
    let seconds = ctx.params[2].as_float()?;
    let name = ctx.params[3].as_str()?.to_string();
    if let Some(id) = object_param(world, ctx, 0) {
        let learned = name.is_empty()
            && world.ensure_creature(id)
            && world
                .rules
                .creatures
                .get(&id)
                .is_some_and(|c| c.abilities.contains(&ability));
        if !learned && !world.has_item_ability(id, ability, &name) {
            return Ok(());
        }
        let until = seconds_to_duration(seconds).map(|d| world.now() + d);
        world.ai.set_cooldown(id, ability, &name, until);
        if crate::tactics::tactics_log_enabled() {
            eprintln!(
                "[cooldown] set {id:?} ability {ability} name {name:?} seconds {seconds} now {:.2}",
                world.now().as_secs_f32()
            );
        }
    } else if crate::tactics::tactics_log_enabled() {
        eprintln!("[cooldown] set ability {ability}: no object");
    }
    Ok(())
}

/// `GetRemainingCooldown(obj, ability, name)`: the seconds left on that cooldown, or 0.
fn get_remaining_cooldown(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ability = ctx.params[1].as_int()?;
    let name = ctx.params[2].as_str()?.to_string();
    let now = world.now();
    let owner = object_param(world, ctx, 0);
    let remaining = owner.map_or(Duration::ZERO, |id| {
        world.ai.cooldown_remaining(id, ability, &name, now)
    });
    if crate::tactics::tactics_log_enabled() {
        eprintln!(
            "[cooldown] remaining {owner:?} ability {ability} name {name:?} -> {:.2} now {:.2}",
            remaining.as_secs_f32(),
            now.as_secs_f32()
        );
    }
    ctx.ret = Variable::Float(remaining.as_secs_f32());
    Ok(())
}

/// `Engine_SetModalAbilityGUI(obj, ability, active)`: records whether a modal ability is on.
fn set_modal_ability_gui(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ability = ctx.params[1].as_int()?;
    let active = ctx.params[2].as_int()? != 0;
    if let Some(id) = object_param(world, ctx, 0) {
        world.set_modal_active(id, ability, active);
    }
    Ok(())
}

fn is_modal_ability_active(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ability = ctx.params[1].as_int()?;
    let active = object_param(world, ctx, 0).is_some_and(|id| world.ai.is_modal(id, ability));
    ctx.ret = Variable::Int(active as i32);
    Ok(())
}

/// `SetCanUseItem(obj, can)`: record the restriction script's answer for this creature.
fn set_can_use_item(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let can = ctx.params[1].as_int()? != 0;
    if let Some(id) = object_param(world, ctx, 0) {
        world.ai.set_can_use_item(id, can);
    }
    Ok(())
}

/// The native query (0x665710) resolves a creature and item, then calls the same item
/// requirements and restriction-script check used by the inventory (0x6ae8b0).
fn can_use_item(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let usable = match (object_param(world, ctx, 0), object_param(world, ctx, 1)) {
        (Some(creature), Some(item)) => {
            world.ensure_creature(creature)
                && world
                    .object(item)
                    .is_some_and(|o| o.object_type & object_type::ITEM != 0)
                && crate::screens_backend::inventory::can_use(world, item, creature)
        }
        _ => false,
    };
    ctx.ret = Variable::Int(usable as i32);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::location_value;
    use crate::ai::FRIENDLY;
    use crate::events::Event;
    use crate::script::host::testing::invoke;

    fn pc_at(world: &mut World, at: Vec3) -> ObjectId {
        let id = world.create_fake_pc();
        let object = world.object_mut(id).unwrap();
        object.position = at;
        object.active = true;
        id
    }

    fn ints(value: Variable) -> Vec<i32> {
        let Variable::Array(array) = value else {
            panic!("expected an array");
        };
        let elems = array.borrow();
        elems.iter().map(|v| v.as_int().expect("int")).collect()
    }

    fn objects(value: Variable) -> Vec<ObjectId> {
        let Variable::Array(array) = value else {
            panic!("expected an array");
        };
        let elems = array.borrow();
        elems
            .iter()
            .map(|v| v.as_object().expect("object"))
            .collect()
    }

    fn obj(id: ObjectId) -> Variable {
        Variable::Object(id)
    }

    #[test]
    fn set_event_script_sets_and_clears_the_script() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetEventScript",
                vec![obj(pc), Variable::String("my_script".into())],
            );
        }
        assert_eq!(
            world.object(pc).unwrap().script.as_deref(),
            Some("my_script")
        );
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetEventScript",
                vec![obj(pc), Variable::String(String::new())],
            );
        }
        assert_eq!(world.object(pc).unwrap().script, None);
    }

    #[test]
    fn the_hire_routine_gives_a_companion_the_player_script() {
        // `addparty` (the hire routine) calls SetEventScript(member, "player_core.ncs"). Dispatch drops the .ncs, so
        // the script it names is the one a restore gives a companion (party::HIRED_SCRIPT).
        use crate::world::{object_type, Object};
        let mut world = crate::world::test_world();
        let companion = world.insert(Object::new(object_type::CREATURE, "alistair"));
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetEventScript",
                vec![obj(companion), Variable::String("player_core.ncs".into())],
            );
        }
        let script = world.object(companion).unwrap().script.clone().unwrap();
        assert_eq!(script.trim_end_matches(".ncs"), crate::party::HIRED_SCRIPT);
    }

    #[test]
    fn enable_vevent_turns_one_event_type_on_and_off() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let event = EventType::SPAWN.0;
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "EnablevEvent",
                vec![obj(pc), Variable::Int(1), Variable::Int(event)],
            );
        }
        assert!(world.object(pc).unwrap().event_enabled(EventType::SPAWN));
        assert!(!world.object(pc).unwrap().event_enabled(EventType::DEATH));
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "EnablevEvent",
                vec![obj(pc), Variable::Int(0), Variable::Int(event)],
            );
        }
        assert!(!world.object(pc).unwrap().event_enabled(EventType::SPAWN));
    }

    #[test]
    fn event_locations_round_trip_and_ignore_non_locations() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let event = invoke(&mut h, "Event", vec![Variable::Int(EventType::SPAWN.0)]);
        let here = crate::actions::Location {
            area: ObjectId::INVALID,
            position: [1.0, 2.0, 3.0],
            facing: 0.0,
        };
        let with_facing = crate::actions::Location {
            facing: 90.0,
            ..here
        };
        let returned = invoke(
            &mut h,
            "SetEventLocation",
            vec![event.clone(), Variable::Int(2), location_value(with_facing)],
        );
        assert_eq!(returned, event);
        let got = invoke(
            &mut h,
            "GetEventLocation",
            vec![event.clone(), Variable::Int(2)],
        );
        // Only the position is kept: the facing comes back as zero.
        assert_eq!(location_of(&got), Some(here));
        // Another index gives the zero position, and a non-location is not stored.
        let other = invoke(
            &mut h,
            "GetEventLocation",
            vec![event.clone(), Variable::Int(1)],
        );
        assert_eq!(location_of(&other).map(|l| l.position), Some([0.0; 3]));
        invoke(
            &mut h,
            "SetEventLocation",
            vec![event.clone(), Variable::Int(3), Variable::Int(7)],
        );
        let not_stored = invoke(&mut h, "GetEventLocation", vec![event, Variable::Int(3)]);
        assert_eq!(location_of(&not_stored).map(|l| l.position), Some([0.0; 3]));
    }

    #[test]
    fn a_registered_listener_gets_a_copy_until_it_unregisters() {
        let mut world = crate::world::test_world();
        let target = pc_at(&mut world, [0.0; 3]);
        let listener = pc_at(&mut world, [1000.0, 0.0, 0.0]);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "RegisterEventListener",
                vec![obj(target), obj(listener), Variable::Int(EventType::USE.0)],
            );
        }
        let signal = |world: &mut World| {
            world.signal_event(Event::new(EventType::USE, ObjectId::INVALID, target), None);
            world.tick(0.0)
        };
        assert_eq!(signal(&mut world), 2, "the use, and the listener's copy");
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "UnregisterEventListener",
                vec![obj(target), obj(listener), Variable::Int(EventType::USE.0)],
            );
        }
        assert_eq!(signal(&mut world), 1);
    }

    #[test]
    fn line_of_sight_is_clear_without_an_area_and_blocked_by_a_wall() {
        use crate::physics::{Collision, NavGrid, NavMesh};
        let mut world = crate::world::test_world();
        let a = pc_at(&mut world, [0.0; 3]);
        let b = pc_at(&mut world, [10.0, 0.0, 0.0]);
        {
            let mut h = DaHost::dao(&mut world);
            assert_eq!(
                invoke(&mut h, "CheckLineOfSightObject", vec![obj(a), obj(b)]),
                Variable::Int(1)
            );
        }
        let wall =
            Collision::from_triangles(vec![[[5.0, -5.0, 0.0], [5.0, 5.0, 0.0], [5.0, 0.0, 10.0]]]);
        world.set_navmesh(NavMesh::from_parts(
            NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]),
            wall,
        ));
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "CheckLineOfSightObject", vec![obj(a), obj(b)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(
                &mut h,
                "CheckLineOfSightVector",
                vec![
                    Variable::Vector([0.0, 0.0, 0.5]),
                    Variable::Vector([4.0, 0.0, 0.5])
                ]
            ),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(
                &mut h,
                "CheckLineOfSightObject",
                vec![obj(a), obj(ObjectId::INVALID)]
            ),
            Variable::Int(0)
        );
    }

    #[test]
    fn the_first_ai_level_a_script_sets_sticks_until_it_is_released_with_minus_one() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        let level = |h: &mut DaHost<'_>| invoke(h, "GetAILevel", vec![obj(pc)]);
        let set = |h: &mut DaHost<'_>, v: i32| {
            invoke(h, "SetAILevel", vec![obj(pc), Variable::Int(v)]);
        };
        set(&mut h, 2);
        assert_eq!(level(&mut h), Variable::Int(2));
        // The lock (creature +0x2b4) is set: handler 0x659e40 -> 0x64b480 changes nothing.
        set(&mut h, 3);
        assert_eq!(level(&mut h), Variable::Int(2));
        set(&mut h, -1);
        set(&mut h, 3);
        assert_eq!(level(&mut h), Variable::Int(3));
        // A level above 4 is not applied.
        set(&mut h, -1);
        set(&mut h, 9);
        assert_eq!(level(&mut h), Variable::Int(0));
    }

    #[test]
    fn group_hostility_is_only_what_scripts_set() {
        let mut world = crate::world::test_world();
        let a = pc_at(&mut world, [0.0; 3]);
        let b = pc_at(&mut world, [1000.0, 0.0, 0.0]);
        world.script.state.cache_group(a, 1);
        world.script.state.cache_group(b, 2);
        let mut h = DaHost::dao(&mut world);
        // No stored pair: different groups are not hostile (the engine's set holds hostile pairs only)
        assert_eq!(
            invoke(&mut h, "IsObjectHostile", vec![obj(a), obj(b)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(&mut h, "IsObjectHostile", vec![obj(a), obj(a)]),
            Variable::Int(0)
        );
        // A stored hostile pair makes them hostile, in either order
        invoke(
            &mut h,
            "SetGroupHostility",
            vec![Variable::Int(2), Variable::Int(1), Variable::Int(1)],
        );
        assert_eq!(
            invoke(&mut h, "IsObjectHostile", vec![obj(a), obj(b)]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut h, "IsObjectHostile", vec![obj(b), obj(a)]),
            Variable::Int(1)
        );
        // A stored non-hostile value removes the pair again
        invoke(
            &mut h,
            "SetGroupHostility",
            vec![Variable::Int(2), Variable::Int(1), Variable::Int(FRIENDLY)],
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetGroupHostility",
                vec![Variable::Int(1), Variable::Int(2)]
            ),
            Variable::Int(FRIENDLY)
        );
        assert_eq!(
            invoke(&mut h, "IsObjectHostile", vec![obj(a), obj(b)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(
                &mut h,
                "IsObjectHostile",
                vec![obj(a), obj(ObjectId::INVALID)]
            ),
            Variable::Int(0)
        );
    }

    #[test]
    fn nearest_by_hostility_takes_the_hostile_nearest_first() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let far_enemy = pc_at(&mut world, [9.0, 0.0, 0.0]);
        let near_enemy = pc_at(&mut world, [4.0, 0.0, 0.0]);
        let friend = pc_at(&mut world, [1.0, 0.0, 0.0]);
        world.script.state.cache_group(me, 1);
        world.script.state.cache_group(far_enemy, 2);
        world.script.state.cache_group(near_enemy, 2);
        world.script.state.cache_group(friend, 1);
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "SetGroupHostility",
            vec![Variable::Int(1), Variable::Int(2), Variable::Int(1)],
        );
        let hostile = |count: i32| {
            vec![
                obj(me),
                Variable::Int(HOSTILE),
                Variable::Int(-1),
                Variable::Int(count),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ]
        };
        assert_eq!(
            objects(invoke(&mut h, "GetNearestObjectByHostility", hostile(5))),
            vec![near_enemy, far_enemy]
        );
        assert_eq!(
            objects(invoke(&mut h, "GetNearestObjectByHostility", hostile(1))),
            vec![near_enemy]
        );
        // The first argument is a flag (0x67fec0): 0 asks for no hostility test, so friends come too, nearest first,
        // and the target is never its own result.
        let any = vec![
            obj(me),
            Variable::Int(FRIENDLY),
            Variable::Int(-1),
            Variable::Int(5),
            Variable::Int(0),
            Variable::Int(0),
            Variable::Int(0),
        ];
        assert_eq!(
            objects(invoke(&mut h, "GetNearestObjectByHostility", any)),
            vec![friend, near_enemy, far_enemy]
        );
    }

    #[test]
    fn nearest_by_hostility_alive_and_perceived_flags_filter() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let seen = pc_at(&mut world, [9.0, 0.0, 0.0]);
        let unseen = pc_at(&mut world, [4.0, 0.0, 0.0]);
        let corpse = pc_at(&mut world, [2.0, 0.0, 0.0]);
        for (id, group) in [(me, 1), (seen, 2), (unseen, 2), (corpse, 2)] {
            world.script.state.cache_group(id, group);
        }
        world.script.factions.insert((1, 2), 1);
        world.script.state.mark_dead(corpse, true);
        world.ai.set_perceived_for_tests(me, &[seen, corpse]);
        let mut h = DaHost::dao(&mut world);
        let call = |h: &mut DaHost<'_>, alive: i32, perceived: i32| {
            objects(invoke(
                h,
                "GetNearestObjectByHostility",
                vec![
                    obj(me),
                    Variable::Int(1),
                    Variable::Int(-1),
                    Variable::Int(5),
                    Variable::Int(alive),
                    Variable::Int(perceived),
                    Variable::Int(0),
                ],
            ))
        };
        // No flag: the dead and the unperceived are listed (the default attack asks this way).
        assert_eq!(call(&mut h, 0, 0), vec![corpse, unseen, seen]);
        assert_eq!(call(&mut h, 1, 0), vec![unseen, seen]);
        assert_eq!(call(&mut h, 0, 1), vec![corpse, seen]);
        assert_eq!(call(&mut h, 1, 1), vec![seen]);
    }

    #[test]
    fn nearest_by_group_applies_the_alive_perceived_and_self_flags_before_the_count() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let corpse = pc_at(&mut world, [1.0, 0.0, 0.0]);
        let unseen = pc_at(&mut world, [2.0, 0.0, 0.0]);
        let mate = pc_at(&mut world, [6.0, 0.0, 0.0]);
        let stranger = pc_at(&mut world, [3.0, 0.0, 0.0]);
        for (id, group) in [(me, 4), (corpse, 4), (unseen, 4), (mate, 4), (stranger, 9)] {
            world.script.state.cache_group(id, group);
        }
        world.script.state.mark_dead(corpse, true);
        world
            .ai
            .set_perceived_for_tests(me, &[corpse, mate, stranger]);
        let mut h = DaHost::dao(&mut world);
        let call =
            |h: &mut DaHost<'_>, group: i32, count: i32, alive: i32, perceived: i32, own: i32| {
                objects(invoke(
                    h,
                    "GetNearestObjectByGroup",
                    vec![
                        obj(me),
                        Variable::Int(group),
                        Variable::Int(-1),
                        Variable::Int(count),
                        Variable::Int(alive),
                        Variable::Int(perceived),
                        Variable::Int(own),
                    ],
                ))
            };
        // No flag: the corpse and the unseen mate are listed, nearest first.
        assert_eq!(call(&mut h, 4, 5, 0, 0, 0), vec![corpse, unseen, mate]);
        // The rules_core alert asks for (alive, perceived): the corpse does not use one of the places.
        assert_eq!(call(&mut h, 4, 1, 1, 1, 0), vec![mate]);
        assert_eq!(call(&mut h, 4, 5, 1, 0, 0), vec![unseen, mate]);
        assert_eq!(call(&mut h, 4, 5, 0, 1, 0), vec![corpse, mate]);
        // includeSelf puts the target first when it is of the group and passes the same filter (a creature is not in its
        // own perceived set, so with the perceived flag it does not come).
        assert_eq!(call(&mut h, 4, 2, 1, 0, 1), vec![me, unseen]);
        assert_eq!(call(&mut h, 4, 2, 1, 1, 1), vec![mate]);
        // A group of -1 matches every group.
        assert_eq!(call(&mut h, -1, 5, 1, 1, 0), vec![stranger, mate]);
    }

    /// 0x6849c0 searches the list of the target's own area (0x695180): a group mate standing in another area, however
    /// near its coordinates, is not a candidate.
    #[test]
    fn nearest_by_group_only_sees_the_targets_own_area() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let near_but_elsewhere = pc_at(&mut world, [1.0, 0.0, 0.0]);
        let mate = pc_at(&mut world, [6.0, 0.0, 0.0]);
        for id in [me, near_but_elsewhere, mate] {
            world.script.state.cache_group(id, 4);
        }
        let (here, there) = (ObjectId(0x7001), ObjectId(0x7002));
        for (id, area) in [(me, here), (mate, here), (near_but_elsewhere, there)] {
            world.object_mut(id).unwrap().area = Some(area);
        }
        let mut h = DaHost::dao(&mut world);
        let found = objects(invoke(
            &mut h,
            "GetNearestObjectByGroup",
            vec![
                obj(me),
                Variable::Int(4),
                Variable::Int(-1),
                Variable::Int(5),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ],
        ));
        assert_eq!(found, vec![mate]);
    }

    /// 0x6849c0 searches the target's own area for GetNearestObjectByHostility (0x671510 case 0x7f) as for the group call:
    /// a hostile creature of another area is not a result, however near (pass 466's area rule, which 436 had).
    #[test]
    fn nearest_by_hostility_only_sees_the_targets_own_area() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let near_but_elsewhere = pc_at(&mut world, [1.0, 0.0, 0.0]);
        let enemy = pc_at(&mut world, [6.0, 0.0, 0.0]);
        world.script.state.cache_group(me, 1);
        world.script.state.cache_group(near_but_elsewhere, 2);
        world.script.state.cache_group(enemy, 2);
        let (here, there) = (ObjectId(0x7001), ObjectId(0x7002));
        for (id, area) in [(me, here), (enemy, here), (near_but_elsewhere, there)] {
            world.object_mut(id).unwrap().area = Some(area);
        }
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "SetGroupHostility",
            vec![Variable::Int(1), Variable::Int(2), Variable::Int(1)],
        );
        let found = objects(invoke(
            &mut h,
            "GetNearestObjectByHostility",
            vec![
                obj(me),
                Variable::Int(HOSTILE),
                Variable::Int(-1),
                Variable::Int(5),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ],
        ));
        assert_eq!(found, vec![enemy]);
    }

    /// The party belongs to no area in the port, but the exe lists it in the area it stands in (0x6849c0 walks that list):
    /// a creature searching for hostiles with `perceived` 0 finds the hero beside it, and not only the creatures that
    /// carry an area (pass 680, the Broodmother's tentacles).
    #[test]
    fn nearest_by_hostility_finds_the_party_in_the_area_being_played() {
        let mut world = crate::world::test_world();
        let monster = pc_at(&mut world, [0.0; 3]);
        let hero = pc_at(&mut world, [3.0, 0.0, 0.0]);
        let legion = pc_at(&mut world, [400.0, 0.0, 0.0]);
        let elsewhere = pc_at(&mut world, [4.0, 0.0, 0.0]);
        world.script.state.cache_group(monster, 3);
        world.script.state.cache_group(hero, 0);
        world.script.state.cache_group(legion, 9);
        world.script.state.cache_group(elsewhere, 9);
        let (here, there) = (ObjectId(0x7001), ObjectId(0x7002));
        for (id, area) in [(monster, here), (legion, here), (elsewhere, there)] {
            world.object_mut(id).unwrap().area = Some(area);
        }
        world.object_mut(hero).unwrap().area = None;
        world.current_area = Some(here);
        world.set_party(vec![hero]);
        let mut h = DaHost::dao(&mut world);
        for other in [0, 9] {
            invoke(
                &mut h,
                "SetGroupHostility",
                vec![Variable::Int(3), Variable::Int(other), Variable::Int(1)],
            );
        }
        let found = objects(invoke(
            &mut h,
            "GetNearestObjectByHostility",
            vec![
                obj(monster),
                Variable::Int(HOSTILE),
                Variable::Int(-1),
                Variable::Int(5),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ],
        ));
        assert_eq!(found, vec![hero, legion]);
    }

    #[test]
    fn nearest_by_group_and_hostility_skip_an_inactive_creature() {
        // The candidate filter (0x67fec0) first tests GetObjectActive (vcall +0x6c, the Active flag): an inactive
        // creature is not a candidate, with or without the alive and perceived flags.
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let asleep = pc_at(&mut world, [1.0, 0.0, 0.0]);
        let mate = pc_at(&mut world, [6.0, 0.0, 0.0]);
        for id in [me, asleep, mate] {
            world.script.state.cache_group(id, 4);
        }
        world.object_mut(asleep).unwrap().active = false;
        let mut h = DaHost::dao(&mut world);
        let by_group = objects(invoke(
            &mut h,
            "GetNearestObjectByGroup",
            vec![
                obj(me),
                Variable::Int(4),
                Variable::Int(-1),
                Variable::Int(5),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ],
        ));
        assert_eq!(by_group, vec![mate]);
        let by_hostility = objects(invoke(
            &mut h,
            "GetNearestObjectByHostility",
            vec![
                obj(me),
                Variable::Int(0),
                Variable::Int(-1),
                Variable::Int(5),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ],
        ));
        assert!(!by_hostility.contains(&asleep));
        assert!(by_hostility.contains(&mate));
    }

    #[test]
    fn perception_lists_follow_the_perception_update() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let near = pc_at(&mut world, [3.0, 0.0, 0.0]);
        let far = pc_at(&mut world, [500.0, 0.0, 0.0]);
        world.script.state.cache_group(me, 1);
        world.script.state.cache_group(near, 2);
        world.script.state.cache_group(far, 2);
        world.script.factions.insert((1, 2), 1);
        // Each creature's first perception update is within two seconds of its first sighting.
        for _ in 0..50 {
            world.tick(0.05);
        }
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "IsPerceiving", vec![obj(me), obj(near)]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut h, "IsPerceiving", vec![obj(me), obj(far)]),
            Variable::Int(0)
        );
        assert_eq!(
            objects(invoke(
                &mut h,
                "GetPerceivedCreatureList",
                vec![obj(me), Variable::Int(0)]
            )),
            vec![near]
        );
        assert_eq!(
            invoke(&mut h, "IsPerceivingHostiles", vec![obj(me)]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut h, "IsPartyPerceivingHostiles", vec![obj(me)]),
            Variable::Int(0),
            "the hero is not in a party that perceives anything"
        );
        invoke(&mut h, "ClearPerceptionList", vec![obj(me)]);
        assert_eq!(
            invoke(&mut h, "IsPerceiving", vec![obj(me), obj(near)]),
            Variable::Int(0)
        );
    }

    #[test]
    fn trigger_perception_inserts_the_target_so_the_update_does_not_repeat_the_appear() {
        // 0x6b32a0 -> 0x6b3240 with flag 0 inserts the target into the perceiver's set (0x6b1120 on +0xc18), so the
        // perception update (0x6b8540) does not send PERCEPTION_APPEAR for it again. `other` already perceives `me`,
        // so its own updates send nothing and the count is `me`'s alone.
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let other = pc_at(&mut world, [30.0, 0.0, 0.0]);
        world.ai.remember_perceived(other, me);
        world.set_perception(true);
        let before = world.dispatched.len();
        {
            let mut h = DaHost::dao(&mut world);
            assert_eq!(
                invoke(&mut h, "TriggerPerception", vec![obj(me), obj(other)]),
                Variable::Int(1)
            );
        }
        assert!(
            world.ai.perceives(me, other),
            "the target is in the perceiver's set"
        );
        for _ in 0..40 {
            world.tick(0.05);
        }
        let appears = world.dispatched[before..]
            .iter()
            .filter(|(id, ty)| *id == me && *ty == EventType::PERCEPTION_APPEAR)
            .count();
        assert_eq!(appears, 1, "one APPEAR, from the trigger");
    }

    #[test]
    fn trigger_perception_leaves_a_stealthy_hostile_out_of_the_set() {
        // 0x6a44d0: the target's +0x7f0 (GetStealthEnabled) with a hostile pair makes 0x6b3240 skip the insert, so the
        // update still sees the creature as new and sends its APPEAR again.
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let foe = pc_at(&mut world, [30.0, 0.0, 0.0]);
        world.script.state.cache_group(me, 1);
        world.script.state.cache_group(foe, 2);
        world.script.factions.insert((1, 2), 1);
        world.game.set_int(foe, "Stealth", 1);
        {
            let mut h = DaHost::dao(&mut world);
            assert_eq!(
                invoke(&mut h, "TriggerPerception", vec![obj(me), obj(foe)]),
                Variable::Int(1)
            );
        }
        assert!(!world.ai.perceives(me, foe));
    }

    #[test]
    fn a_stealth_effect_hides_a_creature_from_a_hostile_until_it_ends() {
        // The stealth skill's effect (EFFECT_TYPE_STEALTH, 1021) makes the creature stealthy without the Stealth
        // property: the hostile does not perceive it while the effect is on, and does once the effect is removed.
        use crate::rules::effects::{DurationType, EffectSpec, STEALTH};
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let foe = pc_at(&mut world, [30.0, 0.0, 0.0]);
        world.script.state.cache_group(me, 1);
        world.script.state.cache_group(foe, 2);
        world.script.factions.insert((1, 2), 1);
        world.apply_effect(
            foe,
            EffectSpec::new(STEALTH, DurationType::Permanent, 0.0, foe),
        );
        assert!(world.is_stealthy(foe));
        {
            let mut h = DaHost::dao(&mut world);
            assert_eq!(
                invoke(&mut h, "TriggerPerception", vec![obj(me), obj(foe)]),
                Variable::Int(1)
            );
        }
        assert!(
            !world.ai.perceives(me, foe),
            "a stealthy hostile is not perceived"
        );
        world
            .rules
            .creatures
            .get_mut(&foe)
            .unwrap()
            .effects
            .remove_where(|e| e.spec.kind == STEALTH);
        assert!(!world.is_stealthy(foe));
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "TriggerPerception", vec![obj(me), obj(foe)]);
        }
        assert!(
            world.ai.perceives(me, foe),
            "the hostile perceives it again"
        );
    }

    #[test]
    fn trigger_perception_needs_the_pair_within_sixty_metres_in_the_plane() {
        // 0x6a2bb0 compares sqrt(dx * dx + dy * dy) with 60.0 (0x67a000 leaves z out, 0xb03bf8 is the double 60).
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let far = pc_at(&mut world, [60.0, 0.0, 0.0]);
        let high = pc_at(&mut world, [10.0, 0.0, 500.0]);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "TriggerPerception", vec![obj(me), obj(far)]),
            Variable::Int(0),
            "60 m is not inside the limit"
        );
        assert_eq!(
            invoke(&mut h, "TriggerPerception", vec![obj(me), obj(high)]),
            Variable::Int(1),
            "the height is not counted"
        );
        assert_eq!(
            invoke(&mut h, "TriggerPerception", vec![obj(me), obj(me)]),
            Variable::Int(0),
            "a creature does not notice itself"
        );
    }

    #[test]
    fn trigger_perception_ignores_a_creature_that_is_down() {
        // A dead attacker must not pull the struck creature (or the party) into combat after the kill.
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let foe = pc_at(&mut world, [5.0, 0.0, 0.0]);
        world.script.state.mark_dead(foe, true);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "TriggerPerception", vec![obj(me), obj(foe)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(&mut h, "TriggerPerception", vec![obj(foe), obj(me)]),
            Variable::Int(0)
        );
    }

    #[test]
    fn a_triggered_appear_carries_the_hostile_flag_rules_core_tests() {
        // rules_core case 25 (0x21B3) sends a creature into combat on integer 0 alone, so the event TriggerPerception
        // makes for a struck creature's attacker has to carry the engine's hostility there, as the update's does.
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let foe = pc_at(&mut world, [5.0, 0.0, 0.0]);
        let friend = pc_at(&mut world, [6.0, 0.0, 0.0]);
        world.script.state.cache_group(me, 1);
        world.script.state.cache_group(foe, 2);
        world.script.state.cache_group(friend, 1);
        world.script.factions.insert((1, 2), 1);
        world.game.set_int(foe, "Stealth", 3);
        let hostile = world.perception_appear_event(me, foe);
        assert_eq!(hostile.target, foe);
        assert_eq!(hostile.recipient(), me);
        assert_eq!(hostile.caller, me);
        assert_eq!(hostile.variables.get("event:i:1"), Some(&Variable::Int(3)));
        assert_eq!(hostile.variables.get("event:i:0"), Some(&Variable::Int(1)));
        assert_eq!(
            hostile.variables.get("event:o:0"),
            Some(&Variable::Object(foe))
        );
        let friendly = world.perception_appear_event(me, friend);
        assert_eq!(friendly.variables.get("event:i:0"), Some(&Variable::Int(0)));
        // TriggerPerception queues that event (one per call).
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "TriggerPerception", vec![obj(me), obj(foe)]);
        }
        assert_eq!(world.pending_events(), 1);
    }

    #[test]
    fn threat_routines_resolve_only_the_creature_that_owns_the_table() {
        use crate::world::Object;
        let mut world = crate::world::test_world();
        let owner = pc_at(&mut world, [0.0; 3]);
        let item = world.insert(Object::new(object_type::ITEM, "ring"));
        let stale = ObjectId(0x1000123);
        let mut h = DaHost::dao(&mut world);
        for enemy in [stale, ObjectId::INVALID] {
            invoke(
                &mut h,
                "UpdateThreatTable",
                vec![obj(owner), obj(enemy), Variable::Float(4.0)],
            );
            assert_eq!(
                invoke(
                    &mut h,
                    "GetThreatValueByObjectID",
                    vec![obj(owner), obj(enemy)]
                ),
                Variable::Float(4.0)
            );
            assert_eq!(
                invoke(&mut h, "GetThreatEnemy", vec![obj(owner), Variable::Int(0)]),
                obj(enemy)
            );
            invoke(&mut h, "ClearEnemyThreat", vec![obj(owner), obj(enemy)]);
            assert_eq!(
                invoke(&mut h, "GetThreatTableSize", vec![obj(owner)]),
                Variable::Int(0)
            );
        }
        invoke(
            &mut h,
            "UpdateThreatTable",
            vec![obj(item), obj(owner), Variable::Float(5.0)],
        );
        assert_eq!(
            invoke(&mut h, "GetThreatTableSize", vec![obj(item)]),
            Variable::Int(0)
        );
    }

    #[test]
    fn threat_ranks_the_enemies_and_clears_them() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let a = pc_at(&mut world, [1.0, 0.0, 0.0]);
        let b = pc_at(&mut world, [2.0, 0.0, 0.0]);
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "UpdateThreatTable",
            vec![obj(me), obj(a), Variable::Float(2.0)],
        );
        invoke(
            &mut h,
            "UpdateThreatTable",
            vec![obj(me), obj(b), Variable::Float(5.0)],
        );
        invoke(
            &mut h,
            "UpdateThreatTable",
            vec![obj(me), obj(a), Variable::Float(1.0)],
        );
        assert_eq!(
            invoke(&mut h, "GetThreatTableSize", vec![obj(me)]),
            Variable::Int(2)
        );
        assert_eq!(
            invoke(&mut h, "GetThreatEnemy", vec![obj(me), Variable::Int(0)]),
            obj(b)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetThreatValueByIndex",
                vec![obj(me), Variable::Int(1)]
            ),
            Variable::Float(3.0)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetThreatValueByIndex",
                vec![obj(me), Variable::Int(9)]
            ),
            Variable::Float(0.0)
        );
        assert_eq!(
            invoke(&mut h, "GetThreatValueByObjectID", vec![obj(me), obj(b)]),
            Variable::Float(5.0)
        );
        invoke(&mut h, "ClearEnemyThreat", vec![obj(me), obj(b)]);
        assert_eq!(
            invoke(&mut h, "GetThreatEnemy", vec![obj(me), Variable::Int(0)]),
            obj(a)
        );
        invoke(&mut h, "ClearThreatTable", vec![obj(me)]);
        assert_eq!(
            invoke(&mut h, "GetThreatTableSize", vec![obj(me)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(&mut h, "GetThreatEnemy", vec![obj(me), Variable::Int(0)]),
            obj(ObjectId::INVALID)
        );
    }

    /// GetTacticCommandItemTag returns the tag of the item an entry names (the handler's string field); an entry
    /// with no item, a missing object or an index past the list answers "".
    #[test]
    fn the_tactic_item_tag_is_the_tag_of_the_named_item() {
        use crate::world::{object_type, Object};
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let potion = world.insert(Object::new(object_type::ITEM, "gen_im_qck_health_101"));
        // Index 1 names the potion (command 15, the health potion); index 2 names none.
        let named = Tactic {
            enabled: true,
            target_type: 1,
            condition: 74,
            command: 15,
            command_param: 0,
            command_item: potion.0 as i32,
            ..Default::default()
        };
        world.ai.set_tactics(
            me,
            vec![
                named,
                Tactic {
                    command_item: 0,
                    ..named
                },
            ],
        );
        let mut h = DaHost::dao(&mut world);
        let tag = |h: &mut DaHost<'_>, index: i32| {
            invoke(
                h,
                "GetTacticCommandItemTag",
                vec![obj(me), Variable::Int(index)],
            )
        };
        assert_eq!(
            tag(&mut h, 1),
            Variable::String("gen_im_qck_health_101".into())
        );
        assert_eq!(tag(&mut h, 2), Variable::String(String::new()));
        assert_eq!(tag(&mut h, 3), Variable::String(String::new()));
        assert_eq!(
            invoke(
                &mut h,
                "GetTacticCommandItemTag",
                vec![obj(ObjectId::INVALID), Variable::Int(1)]
            ),
            Variable::String(String::new())
        );
    }

    /// `GetTacticTargetObject` and `GetTacticConditionObject` return the object the entry holds (handlers 0x66ae10 and
    /// 0x66af30 read the entry's field), the invalid object for an entry with none, a missing entry or object.
    #[test]
    fn the_tactic_target_and_condition_objects_are_the_entrys_own() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let foe = pc_at(&mut world, [5.0, 0.0, 0.0]);
        world.ai.set_tactics(
            me,
            vec![
                Tactic {
                    target_type: 6,
                    target_object: foe.0 as i32,
                    condition_object: me.0 as i32,
                    ..Default::default()
                },
                Tactic::default(),
            ],
        );
        let mut h = DaHost::dao(&mut world);
        let mut ask =
            |name: &str, index: i32| invoke(&mut h, name, vec![obj(me), Variable::Int(index)]);
        assert_eq!(ask("GetTacticTargetObject", 1), obj(foe));
        assert_eq!(ask("GetTacticConditionObject", 1), obj(me));
        for index in [2, 3, 0] {
            assert_eq!(ask("GetTacticTargetObject", index), obj(ObjectId::INVALID));
            assert_eq!(
                ask("GetTacticConditionObject", index),
                obj(ObjectId::INVALID)
            );
        }
    }

    fn setup_tactic_tables(world: &mut World) {
        let sheets = [
            ("m2da_", "ID Worksheet\n1 abi_base\n137 tacticsconditions\n139 tacticsbaseconditions\n140 tacticstargettypes\n141 commandtypes\n"),
            ("tacticsconditions", "ID ConditionBase FollowerAI\n5 1 1\n31 1 1\n102 1 1\n103 2 1\n"),
            ("tacticsbaseconditions", "ID FollowerAI\n1 1\n2 0\n"),
            ("tacticstargettypes", "ID FollowerAI Type\n1 1 1\n3 1 4\n4 1 8\n"),
            ("commandtypes", "ID FollowerAI ValidForTarget UseType UseItem\n2 1 4 0 0\n5 1 1 2 0\n6 1 8 2 0\n"),
            ("abi_base", "ID UseType ShowInTactics\n13 2 1\n"),
        ];
        for (name, body) in sheets {
            world
                .script
                .twodas
                .preset(name, crate::rules::tables::testing::table(body));
        }
    }

    #[test]
    fn tactics_are_recorded_within_the_count_and_read_back() {
        let mut world = crate::world::test_world();
        setup_tactic_tables(&mut world);
        let me = pc_at(&mut world, [0.0; 3]);
        world.grant_ability(me, 13);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetNumTactics", vec![obj(me)]),
            Variable::Int(0)
        );
        invoke(&mut h, "SetNumTactics", vec![obj(me), Variable::Int(2)]);
        let entry = |index: i32, enabled: i32| {
            vec![
                obj(me),
                Variable::Int(index),
                Variable::Int(enabled),
                Variable::Int(4),
                Variable::Int(5),
                Variable::Int(6),
                Variable::Int(7),
            ]
        };
        invoke(&mut h, "SetTacticEntry", entry(1, 1));
        invoke(&mut h, "SetTacticEntry", entry(5, 1));
        assert_eq!(
            invoke(&mut h, "GetNumTactics", vec![obj(me)]),
            Variable::Int(2)
        );
        assert_eq!(
            invoke(&mut h, "IsTacticEnabled", vec![obj(me), Variable::Int(1)]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut h, "IsTacticEnabled", vec![obj(me), Variable::Int(0)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetTacticTargetType",
                vec![obj(me), Variable::Int(1)]
            ),
            Variable::Int(4)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetTacticCondition",
                vec![obj(me), Variable::Int(1)]
            ),
            Variable::Int(5)
        );
        assert_eq!(
            invoke(&mut h, "GetTacticCommand", vec![obj(me), Variable::Int(1)]),
            Variable::Int(6)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetTacticCommandParam",
                vec![obj(me), Variable::Int(1)]
            ),
            Variable::Int(7)
        );
        assert_eq!(
            invoke(&mut h, "GetTacticCommand", vec![obj(me), Variable::Int(9)]),
            Variable::Int(0)
        );
    }

    /// The argument order of the shipped callers, not the table's names: `creature_core` calls
    /// `SetTacticEntry(oCreature, 1, 1, 3, 31, 2, 0)` (ACTION 319, 7 arguments) and an AI package
    /// entry is (enabled 1, target 1, condition 102, command 5, ability 13), as the save keeps it.
    #[test]
    fn set_tactic_entry_takes_enabled_before_the_target() {
        let mut world = crate::world::test_world();
        setup_tactic_tables(&mut world);
        let me = pc_at(&mut world, [0.0; 3]);
        world.grant_ability(me, 13);
        let mut h = DaHost::dao(&mut world);
        invoke(&mut h, "SetNumTactics", vec![obj(me), Variable::Int(2)]);
        let call = |index: i32, args: [i32; 5]| {
            let mut v = vec![obj(me), Variable::Int(index)];
            v.extend(args.map(Variable::Int));
            v
        };
        invoke(&mut h, "SetTacticEntry", call(1, [1, 3, 31, 2, 0]));
        invoke(&mut h, "SetTacticEntry", call(2, [1, 1, 102, 5, 13]));
        // Neither an attack on Self nor a condition whose base excludes follower AI can overwrite row 1.
        invoke(&mut h, "SetTacticEntry", call(1, [0, 1, 31, 2, 0]));
        invoke(&mut h, "SetTacticEntry", call(1, [0, 3, 103, 2, 0]));
        let get = |h: &mut DaHost<'_>, name: &str, index: i32| {
            invoke(h, name, vec![obj(me), Variable::Int(index)])
        };
        assert_eq!(
            invoke(&mut h, "IsTacticEnabled", vec![obj(me), Variable::Int(1)]),
            Variable::Int(1)
        );
        assert_eq!(get(&mut h, "GetTacticTargetType", 1), Variable::Int(3));
        assert_eq!(get(&mut h, "GetTacticCondition", 1), Variable::Int(31));
        assert_eq!(get(&mut h, "GetTacticCommand", 1), Variable::Int(2));
        assert_eq!(get(&mut h, "GetTacticCommandParam", 1), Variable::Int(0));
        assert_eq!(get(&mut h, "GetTacticTargetType", 2), Variable::Int(1));
        assert_eq!(get(&mut h, "GetTacticCondition", 2), Variable::Int(102));
        assert_eq!(get(&mut h, "GetTacticCommand", 2), Variable::Int(5));
        assert_eq!(get(&mut h, "GetTacticCommandParam", 2), Variable::Int(13));
    }

    #[test]
    fn ai_level_presets_and_packages_default_to_zero_and_round_trip() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        world.set_hero_for_tests(me);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetAILevel", vec![obj(me)]),
            Variable::Int(0)
        );
        invoke(&mut h, "SetAILevel", vec![obj(me), Variable::Int(3)]);
        assert_eq!(
            invoke(&mut h, "GetAILevel", vec![obj(me)]),
            Variable::Int(3)
        );

        assert_eq!(
            invoke(&mut h, "GetTacticPresetID", vec![obj(me)]),
            Variable::Int(0)
        );
        invoke(&mut h, "SetTacticPresetID", vec![obj(me), Variable::Int(8)]);
        assert_eq!(
            invoke(&mut h, "GetTacticPresetID", vec![obj(me)]),
            Variable::Int(0)
        );
        invoke(&mut h, "AddTacticPresetID", vec![obj(me), Variable::Int(8)]);
        invoke(&mut h, "AddTacticPresetID", vec![obj(me), Variable::Int(8)]);
        assert_eq!(
            invoke(&mut h, "GetTacticPresetID", vec![obj(me)]),
            Variable::Int(0)
        );
        invoke(&mut h, "SetTacticPresetID", vec![obj(me), Variable::Int(8)]);
        invoke(&mut h, "AddTacticPresetID", vec![obj(me), Variable::Int(9)]);
        assert_eq!(
            invoke(&mut h, "GetTacticPresetID", vec![obj(me)]),
            Variable::Int(8),
            "an added preset does not replace the one set"
        );

        assert_eq!(
            invoke(&mut h, "GetPackage", vec![obj(me)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(&mut h, "GetPackageAI", vec![obj(me)]),
            Variable::Int(0)
        );
        // No resources are loaded in a unit test, so no package is.
        assert_eq!(
            invoke(
                &mut h,
                "IsPackageLoaded",
                vec![Variable::String("Default Package".into())]
            ),
            Variable::Int(0)
        );
    }

    #[test]
    fn abilities_come_from_the_creature_and_cooldowns_expire_with_game_time() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        world.script.twodas.preset(
            "abi_",
            crate::rules::tables::testing::table("ID AbilityType GUIType\n12 1 7\n3 2 4\n"),
        );
        world.grant_ability(me, 12);
        world.grant_ability(me, 3);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(
                &mut h,
                "GetAbilityCount",
                vec![obj(me), Variable::Int(0), Variable::Int(0)]
            ),
            Variable::Int(2)
        );
        assert_eq!(
            ints(invoke(&mut h, "GetAbilityList", vec![obj(me)])),
            vec![12, 3]
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetAbilityCount",
                vec![obj(me), Variable::Int(0), Variable::Int(0)]
            ),
            Variable::Int(2)
        );
        assert_eq!(
            invoke(
                &mut h,
                "IsAbilityAvailable",
                vec![obj(me), Variable::Int(12)]
            ),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(
                &mut h,
                "IsAbilityAvailable",
                vec![obj(me), Variable::Int(99)]
            ),
            Variable::Int(0)
        );

        invoke(
            &mut h,
            "SetCooldown",
            vec![
                obj(me),
                Variable::Int(12),
                Variable::Float(4.0),
                Variable::String(String::new()),
            ],
        );
        assert_eq!(
            invoke(
                &mut h,
                "IsAbilityAvailable",
                vec![obj(me), Variable::Int(12)]
            ),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetRemainingCooldown",
                vec![obj(me), Variable::Int(12), Variable::String(String::new())]
            ),
            Variable::Float(4.0)
        );
        // Game time advances through the world, which the cooldown is measured against.
        drop(h);
        world.tick(4.0);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(
                &mut h,
                "IsAbilityAvailable",
                vec![obj(me), Variable::Int(12)]
            ),
            Variable::Int(1)
        );
    }

    #[test]
    fn native_ability_queries_use_saved_backpack_abilities_without_item_blueprints() {
        use crate::das::{self, label};
        use crate::save_session::restore_from_tree;
        use crate::save_snapshot::Clock;
        use aurora::gff4_write::Value;

        let setup = || {
            let mut world = crate::world::test_world();
            world.ensure_module();
            let hero = world.create_fake_pc();
            world.enter_module_from_save(hero);
            let abilities = "ID AbilityType GUIType\n12 1 9\n13 1 9\n17 2 11\n21 3 12\n200010 4 14\n200011 4 14\n";
            let table = crate::rules::tables::testing::table;
            world.script.twodas.preset("abi_", table(abilities));
            world.script.twodas.preset("abi_base", table(abilities));
            world
                .script
                .twodas
                .preset("m2da_", table("ID Worksheet\n1 abi_\n"));
            (world, hero)
        };
        let (mut world, hero) = setup();
        world.join_party(hero);
        for id in [13, 21, 12, 17] {
            world.grant_ability(hero, id);
        }
        for (template, ability) in [
            ("potion_a", 200010),
            ("potion_b", 200010),
            ("book", 200011),
            ("gift", 0),
        ] {
            let item = world.create_item(hero, template, "", 2).unwrap();
            world.game.set_int(item, "ItemAbility", ability);
            assert!(world.put_in_backpack(item));
        }
        let mut host = DaHost::dao(&mut world);
        invoke(&mut host, "SetCheatUsedFlag", vec![]);

        for _ in 0..2 {
            let tree = world.snapshot(Clock { seconds: 0 }).unwrap();
            let tree = das::parse(&das::write(&tree).unwrap()).unwrap();
            let Some(Value::Struct(version)) = tree.get(label::SAVEGAME_VERSION) else {
                panic!("missing save version");
            };
            assert_eq!(
                version.get(label::SAVEGAME_VERSION_FLAGS),
                Some(&Value::Uint8(1))
            );
            let restore = restore_from_tree(&tree).unwrap();
            let (mut loaded, hero) = setup();
            loaded.apply_restore(hero, &restore).unwrap();
            let mut host = DaHost::dao(&mut loaded);
            let filters =
                |kind, filter| vec![obj(hero), Variable::Int(kind), Variable::Int(filter)];
            for (kind, gui, expected) in [
                (0, 0, 6),
                (1, 9, 2),
                (4, 0, 2),
                (4, 14, 2),
                (3, 12, 1),
                (18, 0, 2),
                (0, -1, 0),
            ] {
                assert_eq!(
                    invoke(&mut host, "GetAbilityCount", filters(kind, gui)),
                    Variable::Int(expected)
                );
            }
            for ability in [200010, 200011] {
                assert_eq!(
                    invoke(
                        &mut host,
                        "HasAbility",
                        vec![obj(hero), Variable::Int(ability)]
                    ),
                    Variable::Int(1)
                );
            }
            assert_eq!(
                ints(invoke(&mut host, "GetAbilityList", filters(0, 0))),
                [13, 12, 17, 21]
            );
            for kind in [4, 18, -1] {
                assert!(ints(invoke(&mut host, "GetAbilityList", filters(kind, 0))).is_empty());
            }
            assert!(ints(invoke(&mut host, "GetAbilityList", filters(0, 1))).is_empty());
            for (ability, name) in [(13, ""), (12, "named")] {
                invoke(
                    &mut host,
                    "SetCooldown",
                    vec![
                        obj(hero),
                        Variable::Int(ability),
                        Variable::Float(120.0),
                        Variable::String(name.into()),
                    ],
                );
            }
            assert_eq!(
                ints(invoke(&mut host, "GetAbilityList", filters(0, 1))),
                [13]
            );
            world = loaded;
        }
    }

    #[test]
    fn modal_abilities_and_item_use_are_recorded() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        let item = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "CanUseItem", vec![obj(me), obj(item)]),
            Variable::Int(0),
            "a creature is not an item"
        );
        invoke(
            &mut h,
            "Engine_SetModalAbilityGUI",
            vec![obj(me), Variable::Int(7), Variable::Int(1)],
        );
        assert_eq!(
            invoke(
                &mut h,
                "IsModalAbilityActive",
                vec![obj(me), Variable::Int(7)]
            ),
            Variable::Int(1)
        );
        invoke(
            &mut h,
            "Engine_SetModalAbilityGUI",
            vec![obj(me), Variable::Int(7), Variable::Int(0)],
        );
        assert_eq!(
            invoke(
                &mut h,
                "IsModalAbilityActive",
                vec![obj(me), Variable::Int(7)]
            ),
            Variable::Int(0)
        );
        invoke(&mut h, "SetCanUseItem", vec![obj(me), Variable::Int(0)]);
        assert!(!world.ai.can_use_item(me));
    }

    #[test]
    fn angle_is_measured_from_the_way_the_object_faces() {
        let mut world = crate::world::test_world();
        let a = pc_at(&mut world, [0.0; 3]);
        let north = pc_at(&mut world, [0.0, 5.0, 0.0]);
        let south = pc_at(&mut world, [0.0, -5.0, 0.0]);
        let behind = pc_at(&mut world, [-5.0, 0.0, 0.0]);
        let ahead = pc_at(&mut world, [5.0, 0.0, 0.0]);
        // a faces +X. The exe answers 180 plus a signed angle (handler 0x655910): behind is 180, the side
        // to the left of a (+Y) is 90 and the side to its right (-Y) is 270. Ahead is on the boundary: the
        // exe's sign test gives +180, so 360 (the same direction as 0).
        world.face_direction(a, [1.0, 0.0, 0.0]);
        let mut h = DaHost::dao(&mut world);
        let angle = |h: &mut DaHost<'_>, b: ObjectId| match invoke(
            h,
            "GetAngleBetweenObjects",
            vec![obj(a), obj(b)],
        ) {
            Variable::Float(f) => f,
            other => panic!("not a float: {other:?}"),
        };
        assert!((angle(&mut h, north) - 90.0).abs() < 1e-3);
        assert!((angle(&mut h, south) - 270.0).abs() < 1e-3);
        assert!((angle(&mut h, behind) - 180.0).abs() < 1e-3);
        assert!((angle(&mut h, ahead) - 360.0).abs() < 1e-3);
        // The same spot: the zero offset is the unit X axis, which a (facing +X) has straight ahead.
        assert!((angle(&mut h, a) - 180.0).abs() < 1e-3);
    }

    /// The backstab window of `rules_core` (the function from 0x181F0, GetAngleBetweenObjects at 0x182A8): the script
    /// compares the angle with `180 -/+ a width` (0x183E1..0x184A8; the width comes from creature property 20, 60 when it
    /// is 10 or less, 180 at most) and 180 is `b` straight behind `a` (handler 0x655910, verified). Read from the
    /// disassembly, not run: the call site's argument order (target first) and which variable is the width were not traced.
    #[test]
    fn a_hit_from_behind_is_inside_the_backstab_window_and_one_from_the_front_is_not() {
        let mut world = crate::world::test_world();
        let target = pc_at(&mut world, [0.0; 3]);
        world.face_direction(target, [1.0, 0.0, 0.0]);
        let behind = pc_at(&mut world, [-1.5, 0.0, 0.0]);
        let behind_left = pc_at(&mut world, [-1.5, 0.5, 0.0]);
        let front = pc_at(&mut world, [1.5, 0.0, 0.0]);
        let side = pc_at(&mut world, [0.0, 1.5, 0.0]);
        let flanks = |attacker, arc: f32| {
            let angle = super::angle_between(&world, target, attacker).expect("both objects");
            (angle - 180.0).abs() <= arc
        };
        for arc in [20.0, 60.0] {
            assert!(flanks(behind, arc), "from behind, arc {arc}");
            assert!(!flanks(front, arc), "from the front, arc {arc}");
            assert!(!flanks(side, arc), "from the side, arc {arc}");
        }
        // 18.4 degrees off the back axis: inside the 20 and 60 degree arcs, one step more would not be.
        assert!(flanks(behind_left, 20.0));
        assert!(!flanks(behind_left, 15.0));
    }

    #[test]
    fn angle_between_runs_from_0_to_360_with_the_sign_of_the_side() {
        let mut world = crate::world::test_world();
        let a = pc_at(&mut world, [0.0; 3]);
        world.face_direction(a, [0.0, 1.0, 0.0]);
        // Facing +Y: the object on the left (-X) is 90 and the one on the right (+X) is 270, as the sign of
        // the cross product gives; straight behind (-Y) is 180.
        let left = pc_at(&mut world, [-5.0, 0.0, 0.0]);
        let right = pc_at(&mut world, [5.0, 0.0, 0.0]);
        let behind = pc_at(&mut world, [0.0, -5.0, 0.0]);
        for (b, want) in [(left, 90.0), (right, 270.0), (behind, 180.0)] {
            let got = super::angle_between(&world, a, b).expect("both objects");
            assert!((got - want).abs() < 1e-3, "{b:?}: {got} is not {want}");
            assert!((0.0..=360.0).contains(&got));
        }
    }

    #[test]
    fn heartbeat_routines_start_and_end_a_heartbeat() {
        let mut world = crate::world::test_world();
        let me = pc_at(&mut world, [0.0; 3]);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "InitHeartbeat", vec![obj(me), Variable::Float(0.0)]);
        }
        assert_eq!(world.tick(2.0), 0, "a zero interval starts nothing");
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "InitHeartbeat", vec![obj(me), Variable::Float(2.0)]);
        }
        // Started at 2 s with a 2 s interval, so the first beat is at 4 s.
        assert_eq!(world.tick(1.0), 0);
        assert_eq!(world.tick(1.0), 1);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "EndHeartbeat", vec![obj(me)]);
        }
        assert_eq!(world.tick(10.0), 0);
    }

    // --- GetClusterCenter (445, handler 0x671980; pass 478) ---

    /// A world with a caster (group 1) at the origin, the ability rows 100 (radius 4), 101 (AOE_Type 1: the radius
    /// doubles) and 102 (AOE_Idx 5: the radius is the `persistent` row 5, 6.0), and group 2 hostile to group 1.
    fn cluster_world() -> (World, ObjectId) {
        use aurora::gda::Table;
        let mut world = crate::world::test_world();
        let abilities = b"2DA V2.0\n\n   ID AOE_Type AOE_Idx AOE_Param1\n\
            0 100 0 0 4.0\n1 101 1 0 4.0\n2 102 0 5 9.0\n";
        let persistent = b"2DA V2.0\n\n   ID Radius\n0 5 6.0\n";
        world
            .script
            .twodas
            .preset("abi_base", Table::parse(abilities).expect("abi_base"));
        world
            .script
            .twodas
            .preset("persistent", Table::parse(persistent).expect("persistent"));
        let me = pc_at(&mut world, [0.0; 3]);
        world.script.state.cache_group(me, 1);
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "SetGroupHostility",
            vec![Variable::Int(1), Variable::Int(2), Variable::Int(1)],
        );
        (world, me)
    }

    fn creature_in(world: &mut World, group: i32, at: Vec3) -> ObjectId {
        let id = pc_at(world, at);
        world.script.state.cache_group(id, group);
        id
    }

    fn cluster_center(
        world: &mut World,
        me: ObjectId,
        ability: i32,
        minimum: i32,
        percent: i32,
    ) -> Option<[f32; 3]> {
        let mut h = DaHost::dao(world);
        let found = invoke(
            &mut h,
            "GetClusterCenter",
            vec![
                obj(me),
                Variable::Int(ability),
                Variable::Int(minimum),
                Variable::Int(percent),
                Variable::Int(0),
            ],
        );
        crate::script::funcs_query::location_of(&found).map(|l| l.position)
    }

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-4)
    }

    #[test]
    fn cluster_center_is_the_mean_of_a_cluster_of_enemies() {
        let (mut world, me) = cluster_world();
        creature_in(&mut world, 2, [10.0, 0.0, 0.0]);
        creature_in(&mut world, 2, [11.0, 0.0, 0.0]);
        creature_in(&mut world, 2, [10.0, 1.0, 0.0]);
        // Far from the group, outside the ability's radius of every member.
        creature_in(&mut world, 2, [20.0, 0.0, 0.0]);
        let center = cluster_center(&mut world, me, 100, 2, 0).expect("a cluster");
        assert!(near(center, [31.0 / 3.0, 1.0 / 3.0, 0.0]), "{center:?}");
    }

    #[test]
    fn cluster_center_counts_allies_against_the_roll() {
        let (mut world, me) = cluster_world();
        creature_in(&mut world, 2, [10.0, 0.0, 0.0]);
        creature_in(&mut world, 2, [11.0, 0.0, 0.0]);
        // An ally in the blast adds to the cluster's friend count.
        creature_in(&mut world, 1, [10.5, 0.0, 0.0]);
        // No percent: the friend costs nothing. The exe marks the friend in a flag array by CREATURE index (3) but
        // skips members by LIST position when it sums (0x672074), so here the sum takes all three positions
        // (10 + 11 + 10.5) and divides by the two enemies: 15.75. Ported as it is.
        let center = cluster_center(&mut world, me, 100, 2, 0).expect("a cluster");
        assert!(near(center, [15.75, 0.0, 0.0]), "{center:?}");
        // 100 percent per friend: the roll `friends * 100 <= random % 100` never passes.
        assert!(cluster_center(&mut world, me, 100, 2, 100).is_none());
    }

    #[test]
    fn cluster_center_needs_the_minimum_count_of_enemies() {
        let (mut world, me) = cluster_world();
        creature_in(&mut world, 2, [10.0, 0.0, 0.0]);
        creature_in(&mut world, 2, [11.0, 0.0, 0.0]);
        assert!(cluster_center(&mut world, me, 100, 3, 0).is_none());
        assert!(cluster_center(&mut world, me, 100, 2, 0).is_some());
        // Only friends of the caster: no cluster of enemies at all.
        let (mut calm, me) = cluster_world();
        creature_in(&mut calm, 1, [10.0, 0.0, 0.0]);
        creature_in(&mut calm, 1, [11.0, 0.0, 0.0]);
        assert!(cluster_center(&mut calm, me, 100, 1, 0).is_none());
    }

    #[test]
    fn cluster_radius_is_the_ability_rows_doubled_for_type_1_or_the_persistent_rows() {
        let (mut world, me) = cluster_world();
        creature_in(&mut world, 2, [10.0, 0.0, 0.0]);
        creature_in(&mut world, 2, [16.0, 0.0, 0.0]);
        // 6 m apart: more than 4 (row 100), within 8 (row 101, doubled) and within 6 (row 102 via `persistent`).
        assert!(cluster_center(&mut world, me, 100, 2, 0).is_none());
        let doubled = cluster_center(&mut world, me, 101, 2, 0).expect("doubled radius");
        assert!(near(doubled, [13.0, 0.0, 0.0]), "{doubled:?}");
        let persistent = cluster_center(&mut world, me, 102, 2, 0).expect("persistent radius");
        assert!(near(persistent, [13.0, 0.0, 0.0]), "{persistent:?}");
    }

    #[test]
    fn cluster_center_ignores_creatures_beyond_the_casters_perception() {
        let (mut world, me) = cluster_world();
        creature_in(&mut world, 2, [10.0, 0.0, 0.0]);
        creature_in(&mut world, 2, [11.0, 0.0, 0.0]);
        // Far out: outside the sphere query (the caster's perception range), though within the radius of each other.
        creature_in(&mut world, 2, [60.0, 0.0, 0.0]);
        creature_in(&mut world, 2, [61.0, 0.0, 0.0]);
        creature_in(&mut world, 2, [62.0, 0.0, 0.0]);
        let center = cluster_center(&mut world, me, 100, 2, 0).expect("the near pair");
        assert!(near(center, [10.5, 0.0, 0.0]), "{center:?}");
    }

    #[test]
    fn cluster_search_is_the_exes_greedy_pass() {
        use crate::ai::{cluster_search, ClusterCandidate};
        let at = |x: f32, hostile: bool| ClusterCandidate {
            position: [x, 0.0, 0.0],
            alive: true,
            hostile,
        };
        // Candidate 0 is never a result (0x672043 tests `index > 0`), even when its cluster is the largest.
        let lone = [at(0.0, true), at(1.0, true), at(2.0, true), at(50.0, true)];
        assert_eq!(
            cluster_search(&lone, 4.0, 1, 0, || 0).map(|(index, _)| index),
            Some(2)
        );
        let only_first = [at(0.0, true), at(0.5, false)];
        assert_eq!(
            cluster_search(&only_first, 4.0, 1, 0, || 0).map(|(index, _)| index),
            None
        );
        // A later candidate with the same net count replaces an earlier one (`net >= best`).
        let pair = [at(100.0, false), at(0.0, true), at(1.0, true)];
        assert_eq!(
            cluster_search(&pair, 4.0, 2, 0, || 0).map(|(index, _)| index),
            Some(2)
        );
        // The roll runs only for a cluster that passes the count and net tests, and a roll under friends * percent rejects.
        let mut rolls = 0;
        let mixed = [
            at(100.0, false),
            at(0.0, true),
            at(1.0, true),
            at(2.0, false),
        ];
        let found = cluster_search(&mixed, 4.0, 2, 50, || {
            rolls += 1;
            49
        })
        .map(|(index, _)| index);
        assert_eq!(found, None);
        assert!(rolls > 0);
    }
}

#[cfg(test)]
mod real_data {
    use std::path::PathBuf;
    use std::sync::Arc;

    use aurora::dao::index_dao_with_names;

    use super::*;
    use crate::area::load_area;
    use crate::campaigns::Campaigns;

    /// Real data: enter the Single Player entry area and check the AI state it produces. Prints
    /// the creature count and the perception pairs, and checks the package table and symmetry.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn entry_area_perception_and_packages_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node(&campaign.entry_area)
            .expect("entry area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("entry area");

        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.enter_area(&area).expect("enter area");
        world.tick(0.0);

        let creatures: Vec<ObjectId> = world
            .objects_in_order()
            .into_iter()
            .filter(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
            })
            .collect();
        let mut pairs = 0;
        for &a in &creatures {
            for b in world.ai.perceived_by(a) {
                pairs += 1;
                // The range is symmetric, so the other side perceives this creature too.
                assert!(world.ai.perceives(b, a));
            }
        }
        eprintln!("creatures {}, perceived pairs {pairs}", creatures.len());

        assert!(!world.package_loaded("Default Package"));
        assert!(!world.package_loaded("No Such Package"));
        let packages: Vec<i32> = creatures
            .iter()
            .map(|&c| world.blueprint_int(c, "Package"))
            .collect();
        eprintln!("package ids of the creatures: {packages:?}");
    }
}
